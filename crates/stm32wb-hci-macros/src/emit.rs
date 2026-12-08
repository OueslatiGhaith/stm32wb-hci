//! Code generation for encoded command structs, parameter structs, return
//! structs, and field read/write helpers.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::Ident;

use crate::parse::{Fields, Input, InputField};
use crate::plan::{
    ElementType, Slot, array_element, names_and_types, slice_lifetime_and_element,
};

/// bt-hci's name for the opcode group of `opcode`, which the catalog
/// validates.
pub(crate) fn opcode_group(opcode: u16) -> Ident {
    let group = match opcode >> 10 {
        0x01 => "LINK_CONTROL",
        0x02 => "LINK_POLICY",
        0x03 => "CONTROL_BASEBAND",
        0x04 => "INFO_PARAMS",
        0x05 => "STATUS_PARAMS",
        0x06 => "TESTING",
        0x08 => "LE",
        0x3F => "VENDOR_SPECIFIC",
        ogf => unreachable!("bt-hci names no opcode group 0x{ogf:02X}"),
    };
    Ident::new(group, Span::call_site())
}

/// The return parameters after the status, as a plain struct whose fields
/// can be borrowed. Decoding follows the catalog order, reads each count
/// before the field it counts, and leaves the count out of the struct.
pub(crate) fn return_struct(
    command: &Ident,
    returns: &Fields,
    slots: &[Slot<'_>],
    cfg: &Option<TokenStream>,
    has_status: bool,
    emit_read_hci: bool,
) -> TokenStream {
    let name = &returns.name;
    let (names, types) = names_and_types(returns);
    let count_of = |counted: &InputField| format_ident!("__{}_count", counted.name);

    let decodes = slots.iter().map(|slot| match slot {
        Slot::Fixed { field, .. } => fixed_decode(field, &quote!('de)),
        Slot::Count { counted, scalar } => {
            let (count, scalar) = (count_of(counted), format_ident!("{}", scalar.name()));
            quote!(let (#count, rest) = <#scalar as ::bt_hci::FromHciBytes<'de>>::from_hci_bytes(rest)?;)
        }
        Slot::Elements {
            field,
            element: ElementType::Byte,
            ..
        } => {
            let count = count_of(field);
            let field = &field.name;
            quote! {
                let len = usize::from(#count);
                let bytes = rest.get(..len).ok_or(::bt_hci::FromHciBytesError::InvalidSize)?;
                let rest = &rest[len..];
                let #field = ::stm32wb_hci::wire::BoundedArray::new(bytes)?;
            }
        }
        Slot::Elements {
            field,
            element: ElementType::Typed { ty, .. },
            ..
        } => {
            let count = count_of(field);
            let field = &field.name;
            quote! {
                let (#field, rest) = {
                    let mut rest = rest;
                    let mut elements = ::stm32wb_hci::wire::BoundedArray::default();
                    for _ in 0..usize::from(#count) {
                        let (element, next) =
                            <#ty as ::bt_hci::FromHciBytes<'de>>::from_hci_bytes(rest)?;
                        elements.push(element)?;
                        rest = next;
                    }
                    (elements, rest)
                };
            }
        }
        Slot::Optional { field, value, .. } => {
            let field = &field.name;
            quote! {
                let (#field, rest) = if rest.is_empty() {
                    (::core::option::Option::None, rest)
                } else {
                    let (value, rest) = <#value as ::bt_hci::FromHciBytes<'de>>::from_hci_bytes(rest)?;
                    (::core::option::Option::Some(value), rest)
                };
            }
        }
        Slot::Selector { .. } | Slot::Union { .. } => {
            unreachable!("plan rejects unions in return parameters")
        }
    });
    let read_hci = emit_read_hci.then(|| {
        let max_lens = slots.iter().map(|slot| {
            let len = match slot {
                Slot::Fixed { width, .. } => usize::from(*width),
                Slot::Count { scalar, .. } => usize::from(scalar.width()),
                Slot::Elements {
                    capacity, element, ..
                } => usize::from(*capacity) * usize::from(element.width()),
                Slot::Selector { .. } | Slot::Union { .. } | Slot::Optional { .. } => {
                    unreachable!("ReadHci is not emitted for unions or optional return members")
                }
            };
            quote!(#len)
        });
        let reads = |asynchronous: bool| {
            let wait = asynchronous.then(|| quote!(.await));
            let mut stmts = Vec::new();
            let mut fixed_len: usize = 0;
            let mut counts: Vec<(usize, usize, Ident, Ident)> = Vec::new();

            // Coalesce adjacent fixed-width slots (including counts, whose wire
            // widths are static) into a single `read_exact` call so async return
            // readers keep their state machines small.
            let flush_fixed = |stmts: &mut Vec<TokenStream>,
                               fixed_len: &mut usize,
                               counts: &mut Vec<(usize, usize, Ident, Ident)>| {
                let len = *fixed_len;
                if len == 0 {
                    return;
                }
                let decode_counts = counts.drain(..).map(|(offset, end, count, scalar)| {
                    let slice = if offset == 0 && end == len {
                        quote!(&buf[start..filled])
                    } else if offset == 0 {
                        quote!(&buf[start..start + #end])
                    } else {
                        quote!(&buf[start + #offset..start + #end])
                    };
                    quote! {
                        let (#count, _) =
                            <#scalar as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes(#slice)?;
                    }
                });
                stmts.push(quote! {
                    let start = filled;
                    filled = filled
                        .checked_add(#len)
                        .ok_or(::bt_hci::ReadHciError::BufferTooSmall)?;
                    reader
                        .read_exact(
                            buf.get_mut(start..filled)
                                .ok_or(::bt_hci::ReadHciError::BufferTooSmall)?,
                        )
                        #wait?;
                    #(#decode_counts)*
                });
                *fixed_len = 0;
            };

            for slot in slots {
                match slot {
                    Slot::Fixed { width, .. } => {
                        fixed_len += usize::from(*width);
                    }
                    Slot::Count { counted, scalar } => {
                        let offset = fixed_len;
                        fixed_len += usize::from(scalar.width());
                        counts.push((
                            offset,
                            fixed_len,
                            count_of(counted),
                            format_ident!("{}", scalar.name()),
                        ));
                    }
                    Slot::Elements {
                        field,
                        capacity,
                        element,
                    } => {
                        flush_fixed(&mut stmts, &mut fixed_len, &mut counts);
                        let count = count_of(field);
                        let capacity = usize::from(*capacity);
                        let width = usize::from(element.width());
                        stmts.push(quote! {
                            let __count = usize::from(#count);
                            if __count > #capacity {
                                return Err(::bt_hci::ReadHciError::InvalidValue);
                            }
                            let start = filled;
                            let __byte_len = __count
                                .checked_mul(#width)
                                .ok_or(::bt_hci::ReadHciError::InvalidValue)?;
                            filled = filled
                                .checked_add(__byte_len)
                                .ok_or(::bt_hci::ReadHciError::InvalidValue)?;
                            reader
                                .read_exact(
                                    buf.get_mut(start..filled)
                                        .ok_or(::bt_hci::ReadHciError::BufferTooSmall)?,
                                )
                                #wait?;
                        });
                    }
                    Slot::Selector { .. } | Slot::Union { .. } | Slot::Optional { .. } => {
                        unreachable!(
                            "ReadHci is not emitted for unions or optional return members"
                        )
                    }
                }
            }
            flush_fixed(&mut stmts, &mut fixed_len, &mut counts);
            stmts
        };
        let (sync_reads, async_reads) = (reads(false), reads(true));
        quote! {
            #cfg
            impl<'de> ::bt_hci::ReadHci<'de> for #name {
                const MAX_LEN: usize = 0 #(+ #max_lens)*;

                fn read_hci<R: ::embedded_io::Read>(
                    mut reader: R,
                    buf: &'de mut [u8],
                ) -> Result<Self, ::bt_hci::ReadHciError<R::Error>> {
                    let mut filled = 0usize;
                    #(#sync_reads)*
                    Ok(<Self as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(&buf[..filled])?)
                }

                async fn read_hci_async<R: ::embedded_io_async::Read>(
                    mut reader: R,
                    buf: &'de mut [u8],
                ) -> Result<Self, ::bt_hci::ReadHciError<R::Error>> {
                    let mut filled = 0usize;
                    #(#async_reads)*
                    Ok(<Self as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(&buf[..filled])?)
                }
            }
        }
    });
    let doc = if has_status {
        format!("Return parameters of [`{command}`] after the status.")
    } else {
        format!("Return parameters of [`{command}`].")
    };
    quote! {
        #cfg
        #[doc = #doc]
        #[allow(missing_docs)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[cfg_attr(feature = "defmt", derive(defmt::Format))]
        pub struct #name {
            #(pub #names: #types,)*
        }

        #cfg
        impl<'de> ::bt_hci::FromHciBytes<'de> for #name {
            fn from_hci_bytes(
                data: &'de [u8],
            ) -> Result<(Self, &'de [u8]), ::bt_hci::FromHciBytesError> {
                let rest = data;
                #(#decodes)*
                Ok((Self { #(#names),* }, rest))
            }
        }

        #read_hci
    }
}

/// A command with parameters. The parameters get their own encoding instead of
/// bt-hci's packed structs, which require every field to have a fixed memory
/// layout. The encoding follows the catalog order, writes array fields one
/// element at a time, writes each derived member (the count of a
/// variable-length field or the selector of a union) from the field it serves,
/// and validates capacities and optional parameter order in `TryFrom` (and
/// `try_new`) while keeping the parameter struct's fields public.
pub(crate) fn encoded_command(
    input: &Input,
    slots: &[Slot<'_>],
    cfg: &Option<TokenStream>,
    declares: Declares,
) -> syn::Result<TokenStream> {
    let name = &input.params.name;
    let params_name = format_ident!("{name}Params");
    let mut lifetime: Option<&syn::Lifetime> = None;
    for slot in slots {
        if let Slot::Elements { field, .. } = slot {
            let (this, _) = slice_lifetime_and_element(&field.ty)
                .expect("plan checks that variable-length parameters are slices");
            match lifetime {
                Some(first) if first != this => {
                    return Err(syn::Error::new(
                        this.span(),
                        "all variable-length fields must share one lifetime",
                    ));
                }
                _ => lifetime = Some(this),
            }
        }
    }
    let generics = lifetime.map(|lifetime| quote!(<#lifetime>));

    let (names, types) = names_and_types(&input.params);
    let sizes = slots.iter().map(|slot| match slot {
        Slot::Fixed { field, .. } | Slot::Union { field, .. } => field_size(field),
        Slot::Count { scalar, .. } | Slot::Selector { scalar, .. } => {
            let width = usize::from(scalar.width());
            quote!(#width)
        }
        Slot::Optional { field, value, .. } => {
            let field = &field.name;
            quote!(self.#field.as_ref().map_or(0, <#value as ::bt_hci::WriteHci>::size))
        }
        Slot::Elements {
            field,
            element: ElementType::Byte,
            ..
        } => {
            let field = &field.name;
            quote!(self.#field.len())
        }
        Slot::Elements {
            field,
            element: ElementType::Typed { ty, .. },
            ..
        } => {
            let field = &field.name;
            quote!(self.#field.iter().map(<#ty as ::bt_hci::WriteHci>::size).sum::<usize>())
        }
    });
    let writes = |asynchronous: bool| {
        let (write_hci, wait) = if asynchronous {
            (quote!(write_hci_async), quote!(.await))
        } else {
            (quote!(write_hci), quote!())
        };
        slots
            .iter()
            .map(move |slot| match slot {
                Slot::Fixed { field, .. } | Slot::Union { field, .. } => {
                    field_write(field, asynchronous)
                }
                Slot::Optional { field, value, .. } => {
                    let field = &field.name;
                    quote! {
                        if let Some(value) = &self.#field {
                            <#value as ::bt_hci::WriteHci>::#write_hci(value, &mut writer)#wait?;
                        }
                    }
                }
                Slot::Count { counted, scalar } => {
                    let (counted, scalar) = (&counted.name, format_ident!("{}", scalar.name()));
                    quote!(writer.write_all(&(self.#counted.len() as #scalar).to_le_bytes())#wait?;)
                }
                Slot::Selector { union, scalar } => {
                    let (union, ty) = (&union.name, &union.ty);
                    let scalar = format_ident!("{}", scalar.name());
                    quote! {
                        writer
                            .write_all(
                                &(<#ty as ::stm32wb_hci::wire::HciWireUnion>::selector(&self.#union)
                                    as #scalar)
                                    .to_le_bytes(),
                            )
                            #wait?;
                    }
                }
                Slot::Elements {
                    field,
                    element: ElementType::Byte,
                    ..
                } => {
                    let field = &field.name;
                    quote!(writer.write_all(self.#field)#wait?;)
                }
                Slot::Elements {
                    field,
                    element: ElementType::Typed { ty, .. },
                    ..
                } => {
                    let field = &field.name;
                    quote! {
                        for element in self.#field {
                            <#ty as ::bt_hci::WriteHci>::#write_hci(element, &mut writer)#wait?;
                        }
                    }
                }
            })
            .collect::<Vec<_>>()
    };
    let (sync_writes, async_writes) = (writes(false), writes(true));
    let checks = slots
        .iter()
        .filter_map(|slot| match slot {
            Slot::Elements {
                field, capacity, ..
            } => {
                let field = &field.name;
                let label = field.to_string();
                let capacity = usize::from(*capacity);
                Some(quote! {
                    if params.#field.len() > #capacity {
                        return Err(::stm32wb_hci::wire::TooLong {
                            field: #label,
                            len: params.#field.len(),
                            capacity: #capacity,
                        });
                    }
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let optional = slots
        .iter()
        .filter_map(|slot| match slot {
            Slot::Optional { field, .. } => Some(&field.name),
            _ => None,
        })
        .collect::<Vec<_>>();
    let gaps = optional
        .windows(2)
        .map(|pair| {
            let (omitted, field) = (pair[0], pair[1]);
            let (omitted_label, field_label) = (omitted.to_string(), field.to_string());
            quote! {
                if params.#field.is_some() && params.#omitted.is_none() {
                    return Err(::stm32wb_hci::wire::OmittedBefore {
                        field: #field_label,
                        omitted: #omitted_label,
                    });
                }
            }
        })
        .collect::<Vec<_>>();
    if !checks.is_empty() && !gaps.is_empty() {
        return Err(syn::Error::new(
            name.span(),
            "variable-length and several optional parameters in one command are not \
             supported yet",
        ));
    }
    let fallible = !checks.is_empty() || !gaps.is_empty();
    let wire_params = if fallible {
        format_ident!("__{name}EncodedParams")
    } else {
        params_name.clone()
    };
    // Each capacity leaves room for the fixed members, but several
    // variable-length members can still overflow the one-byte length together.
    let total_check = (checks.len() > 1).then(|| {
        quote! {
            let len = ::bt_hci::WriteHci::size(&encoded);
            if len > usize::from(u8::MAX) {
                return Err(::stm32wb_hci::wire::TooLong {
                    field: "parameters",
                    len,
                    capacity: usize::from(u8::MAX),
                });
            }
        }
    });
    let (conversion, constructor, params_doc) = if !gaps.is_empty() {
        (
            quote! {
                #cfg
                impl #generics ::core::convert::TryFrom<#params_name #generics> for #name #generics {
                    type Error = ::stm32wb_hci::wire::OmittedBefore;

                    fn try_from(params: #params_name #generics) -> Result<Self, Self::Error> {
                        #(#gaps)*
                        Ok(Self(#wire_params(params)))
                    }
                }
            },
            quote! {
                /// Build the command, rejecting an optional parameter supplied
                /// after an omitted one: the parameters stop at the first one
                /// omitted.
                #[allow(clippy::too_many_arguments)]
                pub fn try_new(
                    #(#names: #types),*
                ) -> Result<Self, ::stm32wb_hci::wire::OmittedBefore> {
                    <Self as ::core::convert::TryFrom<_>>::try_from(#params_name { #(#names),* })
                }
            },
            format!(
                "Parameters of [`{name}`], validated by [`{name}::try_new`] or [`TryFrom`] \
                 so no optional parameter follows an omitted one."
            ),
        )
    } else if checks.is_empty() {
        (
            quote! {
                #cfg
                impl #generics ::core::convert::From<#params_name #generics> for #name #generics {
                    fn from(params: #params_name #generics) -> Self {
                        Self(params)
                    }
                }
            },
            quote! {
                /// Create a new instance of the command.
                #[allow(clippy::too_many_arguments)]
                pub fn new(#(#names: #types),*) -> Self {
                    <Self as ::core::convert::From<_>>::from(#params_name { #(#names),* })
                }
            },
            format!("Parameters of [`{name}`], built by [`{name}::new`] or [`From`]."),
        )
    } else {
        (
            quote! {
                #cfg
                impl #generics ::core::convert::TryFrom<#params_name #generics> for #name #generics {
                    type Error = ::stm32wb_hci::wire::TooLong;

                    fn try_from(params: #params_name #generics) -> Result<Self, Self::Error> {
                        #(#checks)*
                        let encoded = #wire_params(params);
                        #total_check
                        Ok(Self(encoded))
                    }
                }
            },
            quote! {
                /// Build the command, rejecting variable-length fields longer than
                /// the capacity the catalog declares for them, or parameters
                /// longer than 255 bytes together.
                #[allow(clippy::too_many_arguments)]
                pub fn try_new(#(#names: #types),*) -> Result<Self, ::stm32wb_hci::wire::TooLong> {
                    <Self as ::core::convert::TryFrom<_>>::try_from(#params_name { #(#names),* })
                }
            },
            format!(
                "Parameters of [`{name}`], validated by [`{name}::try_new`] or [`TryFrom`] \
                 against the catalog's capacities."
            ),
        )
    };
    let attrs = &input.attrs;
    let command_traits = match declares {
        Declares::Cmd {
            group,
            ocf,
            return_type,
        } => {
            let completion = match return_type {
                Some(ret) => quote! {
                    #cfg
                    impl #generics ::bt_hci::cmd::SyncCmd for #name #generics {
                        type Return = #ret;
                        type Handle = ();
                        type ReturnBuf = [u8; <#ret as ::bt_hci::ReadHci>::MAX_LEN];

                        fn param_handle(&self) {}

                        fn return_handle(
                            _data: &[u8],
                        ) -> Result<Self::Handle, ::bt_hci::FromHciBytesError> {
                            Ok(())
                        }
                    }
                },
                None => quote! {
                    #cfg
                    impl #generics ::bt_hci::cmd::AsyncCmd for #name #generics {}
                },
            };
            quote! {
                #cfg
                impl #generics ::bt_hci::cmd::Cmd for #name #generics {
                    const OPCODE: ::bt_hci::cmd::Opcode =
                        ::bt_hci::cmd::Opcode::new(::bt_hci::cmd::OpcodeGroup::#group, #ocf);
                    type Params = #wire_params #generics;

                    fn params(&self) -> &Self::Params {
                        &self.0
                    }
                }

                #cfg
                impl #generics ::bt_hci_transport::PacketToController for #name #generics {
                    const KIND: ::bt_hci_transport::PacketKind =
                        ::bt_hci_transport::PacketKind::Cmd;

                    #[inline(always)]
                    fn size(&self) -> usize {
                        <Self as ::bt_hci::WriteHci>::size(self)
                    }

                    fn write_hci<W: ::embedded_io::Write>(
                        &self,
                        writer: W,
                    ) -> Result<(), W::Error> {
                        <Self as ::bt_hci::WriteHci>::write_hci(self, writer)
                    }

                    async fn write_hci_async<W: ::embedded_io_async::Write>(
                        &self,
                        writer: W,
                    ) -> Result<(), W::Error> {
                        <Self as ::bt_hci::WriteHci>::write_hci_async(self, writer).await
                    }
                }

                #cfg
                impl #generics ::bt_hci::WriteHci for #name #generics {
                    #[inline(always)]
                    fn size(&self) -> usize {
                        <#wire_params #generics as ::bt_hci::WriteHci>::size(&self.0) + 3
                    }

                    fn write_hci<W: ::embedded_io::Write>(
                        &self,
                        mut writer: W,
                    ) -> Result<(), W::Error> {
                        writer.write_all(&<Self as ::bt_hci::cmd::Cmd>::header(self))?;
                        <#wire_params #generics as ::bt_hci::WriteHci>::write_hci(&self.0, writer)
                    }

                    async fn write_hci_async<W: ::embedded_io_async::Write>(
                        &self,
                        mut writer: W,
                    ) -> Result<(), W::Error> {
                        writer.write_all(&<Self as ::bt_hci::cmd::Cmd>::header(self)).await?;
                        <#wire_params #generics as ::bt_hci::WriteHci>::write_hci_async(
                            &self.0, writer,
                        )
                        .await
                    }
                }

                #completion

                #cfg
                impl #generics ::stm32wb_hci::catalog::Supported for #name #generics {}
            }
        }
        Declares::System {
            opcode,
            return_type,
            has_status,
        } => {
            let (response_type, decode_body) = if has_status {
                (
                    quote!(::core::result::Result<#return_type, ::stm32wb_hci::wire::OrUnknown<::stm32wb_hci::shci::ShciStatus>>),
                    quote! {
                        let (status, rest) =
                            <::stm32wb_hci::wire::OrUnknown<::stm32wb_hci::shci::ShciStatus> as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes(payload)?;
                        match status {
                            ::stm32wb_hci::wire::OrUnknown::Known(
                                ::stm32wb_hci::shci::ShciStatus::Success,
                            ) => <#return_type as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(rest)
                                .map(::core::result::Result::Ok),
                            status => ::core::result::Result::Ok(::core::result::Result::Err(status)),
                        }
                    },
                )
            } else {
                (
                    quote!(#return_type),
                    quote! {
                        <#return_type as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(payload)
                    },
                )
            };
            quote! {
                #cfg
                impl #generics ::stm32wb_hci::wire::SystemCommand for #name #generics {
                    const OPCODE: u16 = #opcode;
                    type Params = #wire_params #generics;
                    type Response = #response_type;

                    fn params(&self) -> &Self::Params {
                        &self.0
                    }

                    fn decode_response(
                        payload: &[u8],
                    ) -> ::core::result::Result<Self::Response, ::bt_hci::FromHciBytesError> {
                        #decode_body
                    }
                }
            }
        }
    };
    let encoded_wrapper = fallible.then(|| {
        quote! {
            #cfg
            #[doc(hidden)]
            #[repr(transparent)]
            #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
            #[cfg_attr(feature = "defmt", derive(defmt::Format))]
            pub struct #wire_params #generics(#params_name #generics);

            #cfg
            impl #generics ::core::ops::Deref for #wire_params #generics {
                type Target = #params_name #generics;

                #[inline]
                fn deref(&self) -> &Self::Target {
                    &self.0
                }
            }
        }
    });
    Ok(quote! {
        #cfg
        #[doc = #params_doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[cfg_attr(feature = "defmt", derive(defmt::Format))]
        pub struct #params_name #generics {
            #(pub #names: #types,)*
        }

        #encoded_wrapper

        #cfg
        impl #generics ::bt_hci::WriteHci for #wire_params #generics {
            #[inline]
            fn size(&self) -> usize {
                0 #(+ #sizes)*
            }

            fn write_hci<W: ::embedded_io::Write>(&self, mut writer: W) -> Result<(), W::Error> {
                #(#sync_writes)*
                Ok(())
            }

            async fn write_hci_async<W: ::embedded_io_async::Write>(
                &self,
                mut writer: W,
            ) -> Result<(), W::Error> {
                #(#async_writes)*
                Ok(())
            }
        }

        #cfg
        #(#attrs)*
        #[repr(transparent)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[cfg_attr(feature = "defmt", derive(defmt::Format))]
        pub struct #name #generics(#wire_params #generics);

        #command_traits

        #conversion

        #cfg
        impl #generics #name #generics {
            #constructor
        }
    })
}

/// How `encoded_command` declares the command around its parameters.
pub(crate) enum Declares {
    /// A bt-hci command, with its opcode group, OCF, and return type (`None`
    /// for Command Status commands).
    Cmd {
        group: Ident,
        ocf: u16,
        return_type: Option<TokenStream>,
    },
    /// A system command, with its opcode, return type, and whether its
    /// Command Complete payload begins with `ShciStatus`.
    System {
        opcode: u16,
        return_type: TokenStream,
        has_status: bool,
    },
}

/// The encoded size of a field of `self`, summing array elements.
pub(crate) fn field_size(field: &InputField) -> TokenStream {
    let (field, ty) = (&field.name, &field.ty);
    match array_element(ty) {
        Some(element) => quote! {
            self.#field.iter().map(<#element as ::bt_hci::WriteHci>::size).sum::<usize>()
        },
        None => quote!(<#ty as ::bt_hci::WriteHci>::size(&self.#field)),
    }
}

/// Write a field of `self` to `writer`, one element at a time for arrays.
pub(crate) fn field_write(field: &InputField, asynchronous: bool) -> TokenStream {
    let (write_hci, wait) = if asynchronous {
        (quote!(write_hci_async), quote!(.await))
    } else {
        (quote!(write_hci), quote!())
    };
    let (field, ty) = (&field.name, &field.ty);
    match array_element(ty) {
        Some(element) => quote! {
            for element in &self.#field {
                <#element as ::bt_hci::WriteHci>::#write_hci(element, &mut writer)#wait?;
            }
        },
        None => quote! {
            <#ty as ::bt_hci::WriteHci>::#write_hci(&self.#field, &mut writer)#wait?;
        },
    }
}

/// Decode the fixed-width `field` from `rest`, an array one element at a
/// time: bt-hci decodes only arrays of values it can reinterpret in place,
/// which excludes an array of [`OrUnknown`](stm32wb_hci::wire::OrUnknown).
pub(crate) fn fixed_decode(field: &InputField, de: &TokenStream) -> TokenStream {
    let (name, ty) = (&field.name, &field.ty);
    match array_element(ty) {
        Some(_) => quote!(let (#name, rest): (#ty, _) = ::stm32wb_hci::wire::decode_array(rest)?;),
        None => {
            quote!(let (#name, rest) = <#ty as ::bt_hci::FromHciBytes<#de>>::from_hci_bytes(rest)?;)
        }
    }
}

