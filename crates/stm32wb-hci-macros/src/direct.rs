//! The `Direct` implementations calling a command's STM32WBA BLE stack
//! function, one per segment of the command's history.
//!
//! Each `unsafe extern "C"` declaration (symbol name and parameter types) comes
//! directly from the catalog's extracted [`DirectSignature`], read from
//! `ble_raw_api.h` (v1.4.0+, uppercase symbols) or `ble_*_aci.h` /
//! `ble_hci_le.h` (before v1.4.0, lowercase symbols) and cross-checked against
//! the command's resolved wire layouts.

use std::collections::BTreeMap;

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use stm32wb_catalog::layout::{element_width, struct_width};
use stm32wb_catalog::{
    Bundled, Completion, DirectPointee, DirectSignature, DirectType, Element, Field, FieldType,
    Layout, Platform, ReleaseRange, Scalar, Structs,
};

use crate::cfg;
use crate::parse::{Fields, InputField, Targets};
use crate::plan::{ElementType, Slot, array_element};

/// The lifetimes `types` mention, as generics.
pub(crate) fn lifetime_generics<'a>(
    types: impl Iterator<Item = &'a syn::Type>,
) -> Option<TokenStream> {
    let mut lifetimes: Vec<syn::Lifetime> = Vec::new();
    for ty in types {
        let tokens = quote!(#ty).into_iter().collect::<Vec<_>>();
        for pair in tokens.windows(2) {
            if let [
                proc_macro2::TokenTree::Punct(punct),
                proc_macro2::TokenTree::Ident(ident),
            ] = pair
                && punct.as_char() == '\''
            {
                let lifetime = syn::Lifetime::new(&format!("'{ident}"), ident.span());
                if !lifetimes.contains(&lifetime) {
                    lifetimes.push(lifetime);
                }
            }
        }
    }
    (!lifetimes.is_empty()).then(|| quote!(<#(#lifetimes),*>))
}

/// The `Direct` implementations of the command `c_name`, for every segment
/// of its history on STM32WBA whose layouts are resolved.
/// `ty` gives the command's type in a segment's releases, and the lifetimes
/// it is generic over.
pub(crate) fn expand(
    bundled: &Bundled,
    c_name: &str,
    ty: impl Fn(ReleaseRange) -> (TokenStream, Option<TokenStream>),
) -> syn::Result<TokenStream> {
    if bundled.catalog.platform != Platform::Stm32wba {
        return Ok(TokenStream::new());
    }
    let segments = bundled
        .command_segments(c_name)
        .map_err(|failure| syn::Error::new(Span::call_site(), failure.to_string()))?;
    let mut tokens = TokenStream::new();
    let mut implemented: BTreeMap<&str, Targets<'_>> = BTreeMap::new();
    for segment in &segments {
        let active = &segment.entry;
        if active.excluded.is_some() {
            continue;
        }
        let Ok(params) = active.params.fields else {
            continue;
        };
        let (returns, return_structs) = match &active.returns {
            Some(returns) => match returns.fields {
                Ok(fields) => (fields, returns.structs),
                Err(_) => continue,
            },
            None => (&[][..], active.params.structs),
        };
        let signature = active.direct.ok_or_else(|| {
            syn::Error::new(
                Span::call_site(),
                format!(
                    "{} has no extracted direct C signature in {}",
                    active.name, segment.releases
                ),
            )
        })?;
        let call = call(
            active.name,
            signature,
            active.definition.completion,
            params,
            active.params.structs,
            returns,
            return_structs,
        )?;
        let predicate = cfg::targets(&bundled.catalog, [(segment.releases, segment.profiles)]);
        let (ty, generics) = ty(segment.releases);
        let output = match active.definition.completion {
            Completion::CommandComplete => quote!(<Self as ::bt_hci::cmd::SyncCmd>::Return),
            Completion::CommandStatus => quote!(()),
        };
        tokens.extend(quote! {
            #[cfg(all(feature = "direct", #predicate))]
            impl #generics ::stm32wb_hci::direct::Direct for #ty {
                type Output = #output;

                #[inline]
                #[allow(unused_variables, unused_mut, clippy::all)]
                unsafe fn call(
                    &self,
                ) -> ::core::result::Result<Self::Output, ::stm32wb_hci::direct::Error> {
                    #call
                }
            }
        });
        implemented
            .entry(active.command.name())
            .or_default()
            .push((segment.releases, segment.profiles));
    }
    for (entry, targets) in implemented {
        let marker = format_ident!("{entry}");
        let predicate = cfg::targets(&bundled.catalog, targets);
        tokens.extend(quote! {
            #[cfg(all(feature = "direct", #predicate))]
            impl ::stm32wb_hci::catalog::DirectImplemented for ::stm32wb_hci::catalog::#marker {}
        });
    }
    Ok(tokens)
}

/// Whether two direct C signatures share the same symbol and parameter ABI
/// types, ignoring C parameter renames that do not affect the call.
pub(crate) fn same_abi(a: &DirectSignature, b: &DirectSignature) -> bool {
    a.symbol == b.symbol
        && a.params
            .iter()
            .map(|param| &param.ty)
            .eq(b.params.iter().map(|param| &param.ty))
}

/// Emit `unsafe extern "C"` declarations for the STM32WBA stack function
/// implementing `c_name`, using the exact symbol and C parameter types
/// recorded in the catalog for each release range.
pub(crate) fn expand_extern(c_name: &syn::Ident) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(c_name.span(), message);
    let name = c_name.to_string();
    let bundled = stm32wb_catalog::bundled(Platform::Stm32wba)
        .map_err(|failure| error(format!("the bundled catalog is invalid: {failure}")))?;
    let segments = bundled
        .command_segments(&name)
        .map_err(|failure| error(failure.to_string()))?;

    // Group targets sharing an identical extracted C signature so we emit at
    // most one `extern "C"` block per distinct symbol/prototype.
    let mut groups: Vec<(&DirectSignature, Targets<'_>)> = Vec::new();
    for segment in &segments {
        if segment.entry.excluded.is_some() {
            continue;
        }
        let signature = segment.entry.direct.ok_or_else(|| {
            error(format!(
                "{c_name} has no extracted direct C signature in {}",
                segment.releases
            ))
        })?;
        let target = (segment.releases, segment.profiles);
        match groups
            .iter_mut()
            .find(|(existing, _)| same_abi(existing, signature))
        {
            Some((_, targets)) => targets.push(target),
            None => groups.push((signature, vec![target])),
        }
    }
    if groups.is_empty() {
        return Err(error(format!("{c_name} exists in no STM32CubeWBA release")));
    }

    let mut tokens = TokenStream::new();
    let single = groups.len() == 1;
    for (signature, targets) in groups {
        let decl = extern_fn(signature, c_name);
        if single {
            tokens.extend(decl);
        } else {
            let predicate = cfg::targets(&bundled.catalog, targets);
            tokens.extend(quote! {
                #[cfg(#predicate)]
                #decl
            });
        }
    }
    Ok(tokens)
}

/// Mark the STM32WBA catalog command `c_name` as having a `Direct`
/// implementation, satisfying `catalog_complete!`'s direct check.
pub(crate) fn expand_implemented(c_name: &syn::Ident) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(c_name.span(), message);
    let name = c_name.to_string();
    let bundled = stm32wb_catalog::bundled(Platform::Stm32wba)
        .map_err(|failure| error(format!("the bundled catalog is invalid: {failure}")))?;
    expand_implemented_in(bundled, &name, c_name.span())
}

pub(crate) fn expand_implemented_in(
    bundled: &Bundled,
    c_name: &str,
    span: Span,
) -> syn::Result<TokenStream> {
    if bundled.catalog.platform != Platform::Stm32wba {
        return Ok(TokenStream::new());
    }
    let entries = crate::complete::entries(bundled, crate::complete::Kind::Command, c_name)
        .map_err(|failure| syn::Error::new(span, failure.to_string()))?;
    Ok(entries
        .into_iter()
        .map(|(entry, targets)| {
            let marker = format_ident!("{entry}");
            let predicate = cfg::targets(&bundled.catalog, targets);
            quote! {
                #[cfg(all(feature = "direct", #predicate))]
                impl ::stm32wb_hci::catalog::DirectImplemented for ::stm32wb_hci::catalog::#marker {}
            }
        })
        .collect())
}

/// The zero-copy `Direct` implementation for a `vendor_command!` or
/// `standard_command!` variant on STM32WBA.
///
/// Unlike [`expand`] (which bridges opaque `bt-hci` command types through a
/// `Reader`/`Writer` byte buffer), this passes declared parameter struct
/// fields straight into the C stack function and writes return parameters
/// directly into the return struct and `BoundedArray` storage.
#[allow(clippy::too_many_arguments)]
pub(crate) fn expand_declared(
    c_name: &syn::Ident,
    name: &syn::Ident,
    params_fields: &Fields,
    params_slots: &[Slot<'_>],
    params_members: &[Field],
    returns: Option<(&Fields, &[Slot<'_>])>,
    returns_members: &[Field],
    completion: Completion,
    variant_cfg: &Option<TokenStream>,
    signatures: &[(&DirectSignature, TokenStream)],
) -> syn::Result<TokenStream> {
    if signatures.is_empty() {
        return Ok(TokenStream::new());
    }
    let error = |message: String| syn::Error::new(c_name.span(), format!("{c_name}: {message}"));
    let function = format_ident!("{c_name}");
    let expected_arity = signatures[0].0.params.len();
    for (signature, _) in &signatures[1..] {
        if signature.params.len() != expected_arity {
            return Err(error(format!(
                "direct signature {} takes {} parameters, expected {expected_arity}",
                signature.symbol,
                signature.params.len()
            )));
        }
    }

    let extern_decls = if signatures.len() == 1 {
        extern_fn(signatures[0].0, &function)
    } else {
        signatures
            .iter()
            .map(|(signature, predicate)| {
                let decl = extern_fn(signature, &function);
                quote! {
                    #[cfg(#predicate)]
                    #decl
                }
            })
            .collect()
    };

    let mut setup = Vec::new();
    let mut c_args = Vec::new();
    let mut echo_bytes: BTreeMap<&str, TokenStream> = BTreeMap::new();
    if !params_slots.is_empty() {
        setup.push(quote!(let p = ::bt_hci::cmd::Cmd::params(self);));
    }

    for (index, (slot, member)) in params_slots.iter().zip(params_members).enumerate() {
        match slot {
            Slot::Count { counted, scalar } => {
                let counted_name = &counted.name;
                let scalar_ty = rust_scalar(*scalar);
                let arg = format_ident!("p{index}");
                setup.push(quote!(let #arg = p.#counted_name.len() as #scalar_ty;));
                c_args.push(quote!(#arg));
                echo_bytes.insert(member.name.as_str(), quote!(&#arg.to_le_bytes()));
            }
            Slot::Selector { union, scalar } => {
                let union_name = &union.name;
                let union_ty = &union.ty;
                let scalar_ty = rust_scalar(*scalar);
                let arg = format_ident!("p{index}");
                setup.push(quote! {
                    let #arg = <#union_ty as ::stm32wb_hci::wire::HciWireUnion>::selector(
                        &p.#union_name,
                    ) as #scalar_ty;
                });
                c_args.push(quote!(#arg));
                echo_bytes.insert(member.name.as_str(), quote!(&#arg.to_le_bytes()));
            }
            Slot::Union {
                field, variants, ..
            } => {
                let field_name = &field.name;
                let max_width = variants
                    .iter()
                    .map(|variant| usize::from(variant.width))
                    .max()
                    .unwrap_or(0);
                let buf = format_ident!("u{index}");
                let arg = format_ident!("p{index}");
                setup.push(quote! {
                    let mut #buf = [0u8; #max_width];
                    let #arg = d::encode_union(&p.#field_name, &mut #buf)?;
                });
                c_args.push(quote!(#arg));
            }
            Slot::Elements {
                field,
                element: ElementType::Byte,
                ..
            } => {
                let field_name = &field.name;
                c_args.push(quote!(p.#field_name.as_ptr()));
            }
            Slot::Elements {
                field,
                capacity,
                element: ElementType::Typed { ty, width, .. },
            } => {
                let field_name = &field.name;
                let capacity = usize::from(*capacity);
                let elem_width = usize::from(*width);
                match &member.ty {
                    FieldType::Counted {
                        element: Element::Scalar(scalar),
                        ..
                    } => {
                        if is_ident(ty, scalar.name()) {
                            c_args.push(quote!(p.#field_name.as_ptr()));
                        } else {
                            let scalar_ty = rust_scalar(*scalar);
                            let buf = format_ident!("s{index}");
                            setup.push(quote! {
                                if p.#field_name.len() > #capacity {
                                    return Err(d::Error::Invalid);
                                }
                                let mut #buf = [const { ::core::mem::MaybeUninit::<#scalar_ty>::uninit() }; #capacity];
                                for (dst, src) in #buf.iter_mut().zip(p.#field_name.iter()) {
                                    dst.write(#scalar_ty::from_le_bytes(
                                        d::to_fixed_bytes::<#elem_width, _>(src)?,
                                    ));
                                }
                            });
                            c_args.push(quote!(#buf.as_ptr().cast::<#scalar_ty>()));
                        }
                    }
                    FieldType::Counted {
                        element: Element::Struct(_),
                        ..
                    } => {
                        let total = capacity * elem_width;
                        let buf = format_ident!("s{index}");
                        let arg = format_ident!("p{index}");
                        setup.push(quote! {
                            let mut #buf = [const { ::core::mem::MaybeUninit::<u8>::uninit() }; #total];
                            let #arg = d::encode_slice(p.#field_name, #elem_width, &mut #buf)?;
                        });
                        c_args.push(quote!(#arg));
                    }
                    _ => {
                        return Err(error(format!(
                            "unexpected counted input layout `{member}`"
                        )));
                    }
                }
            }
            Slot::Fixed { field, width, .. } => {
                let field_name = &field.name;
                let byte_width = usize::from(*width);
                match &member.ty {
                    FieldType::Scalar(scalar) => {
                        let scalar_ty = rust_scalar(*scalar);
                        let arg = format_ident!("p{index}");
                        if is_ident(&field.ty, scalar.name()) {
                            setup.push(quote!(let #arg: #scalar_ty = p.#field_name;));
                        } else {
                            setup.push(quote! {
                                let #arg = #scalar_ty::from_le_bytes(
                                    d::to_fixed_bytes::<#byte_width, _>(&p.#field_name)?,
                                );
                            });
                        }
                        c_args.push(quote!(#arg));
                        echo_bytes.insert(member.name.as_str(), quote!(&#arg.to_le_bytes()));
                    }
                    FieldType::Struct(_) => {
                        let buf = format_ident!("f{index}");
                        setup.push(quote! {
                            let #buf = d::to_fixed_bytes::<#byte_width, _>(&p.#field_name)?;
                        });
                        c_args.push(quote!(#buf.as_ptr()));
                        echo_bytes.insert(member.name.as_str(), quote!(&#buf[..]));
                    }
                    FieldType::Array {
                        element: Element::Scalar(Scalar::U8),
                        len,
                    } => {
                        let len = usize::from(*len);
                        if is_primitive_array(&field.ty, "u8") {
                            c_args.push(quote!(p.#field_name.as_ptr()));
                            echo_bytes.insert(member.name.as_str(), quote!(&p.#field_name[..]));
                        } else if array_element(&field.ty).is_some() {
                            let buf = format_ident!("f{index}");
                            let arg = format_ident!("p{index}");
                            setup.push(quote! {
                                let mut #buf = [const { ::core::mem::MaybeUninit::<u8>::uninit() }; #len];
                                let #arg = d::encode_slice(&p.#field_name, 1, &mut #buf)?;
                            });
                            c_args.push(quote!(#arg));
                            echo_bytes.insert(
                                member.name.as_str(),
                                quote!(unsafe { ::core::slice::from_raw_parts(#arg, #len) }),
                            );
                        } else {
                            let buf = format_ident!("f{index}");
                            setup.push(quote! {
                                let #buf = d::to_fixed_bytes::<#len, _>(&p.#field_name)?;
                            });
                            c_args.push(quote!(#buf.as_ptr()));
                            echo_bytes.insert(member.name.as_str(), quote!(&#buf[..]));
                        }
                    }
                    FieldType::Array {
                        element: Element::Scalar(scalar),
                        len,
                    } => {
                        let len = usize::from(*len);
                        let scalar_ty = rust_scalar(*scalar);
                        let elem_width = usize::from(scalar.width());
                        if is_primitive_array(&field.ty, scalar.name()) {
                            c_args.push(quote!(p.#field_name.as_ptr()));
                        } else if array_element(&field.ty).is_some() {
                            let buf = format_ident!("f{index}");
                            setup.push(quote! {
                                let mut #buf = [const { ::core::mem::MaybeUninit::<#scalar_ty>::uninit() }; #len];
                                for (dst, src) in #buf.iter_mut().zip(p.#field_name.iter()) {
                                    dst.write(#scalar_ty::from_le_bytes(
                                        d::to_fixed_bytes::<#elem_width, _>(src)?,
                                    ));
                                }
                            });
                            c_args.push(quote!(#buf.as_ptr().cast::<#scalar_ty>()));
                        } else {
                            let bytes = format_ident!("fb{index}");
                            let buf = format_ident!("f{index}");
                            setup.push(quote! {
                                let #bytes = d::to_fixed_bytes::<#byte_width, _>(&p.#field_name)?;
                                let mut #buf = [0 as #scalar_ty; #len];
                                for (i, dst) in #buf.iter_mut().enumerate() {
                                    *dst = #scalar_ty::from_le_bytes(d::element::<#elem_width>(&#bytes, i));
                                }
                            });
                            c_args.push(quote!(#buf.as_ptr()));
                        }
                    }
                    FieldType::Array {
                        element: Element::Struct(_),
                        len,
                    } => {
                        let len = usize::from(*len);
                        let elem_width = byte_width / len;
                        let buf = format_ident!("f{index}");
                        let arg = format_ident!("p{index}");
                        setup.push(quote! {
                            let mut #buf = [const { ::core::mem::MaybeUninit::<u8>::uninit() }; #byte_width];
                            let #arg = d::encode_slice(&p.#field_name, #elem_width, &mut #buf)?;
                        });
                        c_args.push(quote!(#arg));
                    }
                    _ => {
                        return Err(error(format!(
                            "unexpected fixed input layout `{member}`"
                        )));
                    }
                }
            }
            Slot::Optional { field, .. } => {
                return Err(error(format!(
                    "optional parameter `{}` has no direct C ABI representation",
                    field.name
                )));
            }
        }
    }

    let mut outputs = Vec::new();
    let mut decodes = Vec::new();
    let (output_ty, finish) = match (completion, returns) {
        (Completion::CommandStatus, _) | (Completion::CommandComplete, None) => {
            (quote!(()), quote!(Ok(())))
        }
        (Completion::CommandComplete, Some((ret_fields, ret_slots))) => {
            let ret_name = &ret_fields.name;
            let after_status = returns_members.get(1..).ok_or_else(|| {
                error("return parameters do not start with Status: u8".into())
            })?;
            let count_of = |counted: &InputField| format_ident!("__{}_count", counted.name);
            let mut ret_field_inits = Vec::new();

            for (index, (slot, member)) in ret_slots.iter().zip(after_status).enumerate() {
                if let Some(echo_expr) = echo_bytes.get(member.name.as_str()) {
                    let Slot::Fixed { field, .. } = slot else {
                        return Err(error(format!(
                            "echoed return parameter `{}` must be fixed-width",
                            member.name
                        )));
                    };
                    let field_name = &field.name;
                    let field_ty = &field.ty;
                    decodes.push(quote! {
                        let #field_name = <#field_ty as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(
                            #echo_expr,
                        )
                        .map_err(|_| d::Error::Invalid)?;
                    });
                    ret_field_inits.push(field_name);
                    continue;
                }

                match slot {
                    Slot::Count { counted, scalar } => {
                        let count_var = count_of(counted);
                        let scalar_ty = rust_scalar(*scalar);
                        outputs.push(quote!(let mut #count_var: #scalar_ty = 0;));
                        c_args.push(quote!(&mut #count_var));
                    }
                    Slot::Elements {
                        field,
                        capacity,
                        element: ElementType::Byte,
                    } => {
                        let field_name = &field.name;
                        let count_var = count_of(field);
                        let cap = usize::from(*capacity);
                        let out = format_ident!("o{index}");
                        let len_var = format_ident!("__{}_len", field_name);
                        outputs.push(quote! {
                            let mut #out = [const { ::core::mem::MaybeUninit::<u8>::uninit() }; #cap];
                        });
                        c_args.push(quote!(#out.as_mut_ptr().cast::<u8>()));
                        decodes.push(quote! {
                            let #len_var = d::count(#count_var, #cap)?;
                            // SAFETY: The stack function returned success and wrote `#len_var <= #cap` bytes.
                            let #field_name = unsafe {
                                ::stm32wb_hci::wire::BoundedArray::<u8, #cap>::from_uninit(#out, #len_var)
                            };
                        });
                        ret_field_inits.push(field_name);
                    }
                    Slot::Elements {
                        field,
                        capacity,
                        element: ElementType::Typed { ty, width, .. },
                    } => {
                        let field_name = &field.name;
                        let count_var = count_of(field);
                        let cap = usize::from(*capacity);
                        let elem_width = usize::from(*width);
                        let len_var = format_ident!("__{}_len", field_name);
                        let out = format_ident!("o{index}");
                        match &member.ty {
                            FieldType::Counted {
                                element: Element::Scalar(scalar),
                                ..
                            } => {
                                let scalar_ty = rust_scalar(*scalar);
                                if is_ident(ty, scalar.name()) {
                                    outputs.push(quote! {
                                        let mut #out = [const { ::core::mem::MaybeUninit::<#scalar_ty>::uninit() }; #cap];
                                    });
                                    c_args.push(quote!(#out.as_mut_ptr().cast::<#scalar_ty>()));
                                    decodes.push(quote! {
                                        let #len_var = d::count(#count_var, #cap)?;
                                        let #field_name = unsafe {
                                            ::stm32wb_hci::wire::BoundedArray::<#scalar_ty, #cap>::from_uninit(#out, #len_var)
                                        };
                                    });
                                } else {
                                    let decoded = format_ident!("d{index}");
                                    outputs.push(quote! {
                                        let mut #out = [const { ::core::mem::MaybeUninit::<#scalar_ty>::uninit() }; #cap];
                                    });
                                    c_args.push(quote!(#out.as_mut_ptr().cast::<#scalar_ty>()));
                                    decodes.push(quote! {
                                        let #len_var = d::count(#count_var, #cap)?;
                                        let mut #decoded = [const { ::core::mem::MaybeUninit::<#ty>::uninit() }; #cap];
                                        unsafe {
                                            d::decode_bounded_scalars_into::<#scalar_ty, #ty, #elem_width, #cap>(
                                                &mut #decoded,
                                                &#out,
                                                #len_var,
                                                #scalar_ty::to_le_bytes,
                                            )?;
                                        }
                                        let #field_name = unsafe {
                                            ::stm32wb_hci::wire::BoundedArray::<#ty, #cap>::from_uninit(#decoded, #len_var)
                                        };
                                    });
                                }
                            }
                            FieldType::Counted {
                                element: Element::Struct(_),
                                ..
                            } => {
                                let total = cap * elem_width;
                                let decoded = format_ident!("d{index}");
                                outputs.push(quote! {
                                    let mut #out = [const { ::core::mem::MaybeUninit::<u8>::uninit() }; #total];
                                });
                                c_args.push(quote!(#out.as_mut_ptr().cast::<u8>()));
                                decodes.push(quote! {
                                    let #len_var = d::count(#count_var, #cap)?;
                                    let mut #decoded = [const { ::core::mem::MaybeUninit::<#ty>::uninit() }; #cap];
                                    unsafe {
                                        d::decode_bounded_into::<#ty, #cap>(
                                            &mut #decoded,
                                            &#out,
                                            #len_var,
                                            #elem_width,
                                        )?;
                                    }
                                    let #field_name = unsafe {
                                        ::stm32wb_hci::wire::BoundedArray::<#ty, #cap>::from_uninit(#decoded, #len_var)
                                    };
                                });
                            }
                            _ => {
                                return Err(error(format!(
                                    "unexpected counted return layout `{member}`"
                                )));
                            }
                        }
                        ret_field_inits.push(field_name);
                    }
                    Slot::Fixed { field, width, .. } => {
                        let field_name = &field.name;
                        let field_ty = &field.ty;
                        let byte_width = usize::from(*width);
                        let out = format_ident!("o{index}");
                        match &member.ty {
                            FieldType::Scalar(scalar) => {
                                let scalar_ty = rust_scalar(*scalar);
                                outputs.push(quote!(let mut #out: #scalar_ty = 0;));
                                c_args.push(quote!(&mut #out));
                                if is_ident(field_ty, scalar.name()) {
                                    decodes.push(quote!(let #field_name = #out;));
                                } else {
                                    decodes.push(quote! {
                                        let #field_name = <#field_ty as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(
                                            &#out.to_le_bytes(),
                                        )
                                        .map_err(|_| d::Error::Invalid)?;
                                    });
                                }
                            }
                            FieldType::Struct(_) => {
                                outputs.push(quote!(let mut #out = [0u8; #byte_width];));
                                c_args.push(quote!(#out.as_mut_ptr()));
                                decodes.push(quote! {
                                    let #field_name = <#field_ty as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(
                                        &#out,
                                    )
                                    .map_err(|_| d::Error::Invalid)?;
                                });
                            }
                            FieldType::Array {
                                element: Element::Scalar(Scalar::U8),
                                len,
                            } => {
                                let len = usize::from(*len);
                                outputs.push(quote!(let mut #out = [0u8; #len];));
                                c_args.push(quote!(#out.as_mut_ptr()));
                                if is_primitive_array(field_ty, "u8") {
                                    decodes.push(quote!(let #field_name = #out;));
                                } else if array_element(field_ty).is_some() {
                                    decodes.push(quote! {
                                        let (#field_name, __rest): (#field_ty, _) =
                                            ::stm32wb_hci::wire::decode_array(&#out)
                                                .map_err(|_| d::Error::Invalid)?;
                                        if !__rest.is_empty() {
                                            return Err(d::Error::Invalid);
                                        }
                                    });
                                } else {
                                    decodes.push(quote! {
                                        let #field_name = <#field_ty as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(
                                            &#out,
                                        )
                                        .map_err(|_| d::Error::Invalid)?;
                                    });
                                }
                            }
                            FieldType::Array {
                                element: Element::Scalar(scalar),
                                len,
                            } => {
                                let len = usize::from(*len);
                                let scalar_ty = rust_scalar(*scalar);
                                let elem_width = usize::from(scalar.width());
                                outputs.push(quote!(let mut #out = [0 as #scalar_ty; #len];));
                                c_args.push(quote!(#out.as_mut_ptr()));
                                if is_primitive_array(field_ty, scalar.name()) {
                                    decodes.push(quote!(let #field_name = #out;));
                                } else if let Some(elem_ty) = array_element(field_ty) {
                                    decodes.push(quote! {
                                        let #field_name = d::decode_scalar_array::<#scalar_ty, #elem_ty, #elem_width, #len>(
                                            &#out,
                                            #scalar_ty::to_le_bytes,
                                        )?;
                                    });
                                } else {
                                    return Err(error(format!(
                                        "unsupported scalar array return field `{field_name}`"
                                    )));
                                }
                            }
                            FieldType::Array {
                                element: Element::Struct(_),
                                ..
                            } => {
                                outputs.push(quote!(let mut #out = [0u8; #byte_width];));
                                c_args.push(quote!(#out.as_mut_ptr()));
                                decodes.push(quote! {
                                    let (#field_name, __rest): (#field_ty, _) =
                                        ::stm32wb_hci::wire::decode_array(&#out)
                                            .map_err(|_| d::Error::Invalid)?;
                                    if !__rest.is_empty() {
                                        return Err(d::Error::Invalid);
                                    }
                                });
                            }
                            _ => {
                                return Err(error(format!(
                                    "unexpected fixed return layout `{member}`"
                                )));
                            }
                        }
                        ret_field_inits.push(field_name);
                    }
                    Slot::Selector { .. } | Slot::Union { .. } | Slot::Optional { .. } => {
                        return Err(error(format!(
                            "unsupported return slot for `{}` in direct call",
                            member.name
                        )));
                    }
                }
            }

            (
                quote!(#ret_name),
                quote! {
                    #(#decodes)*
                    Ok(#ret_name { #(#ret_field_inits),* })
                },
            )
        }
    };

    if c_args.len() != expected_arity {
        return Err(error(format!(
            "direct call produced {} arguments, but {} expects {expected_arity}",
            c_args.len(),
            signatures[0].0.symbol
        )));
    }

    let generics = lifetime_generics(params_fields.fields.iter().map(|field| &field.ty));
    let impl_cfg = match variant_cfg {
        Some(predicate) => quote!(#[cfg(all(feature = "direct", #predicate))]),
        None => quote!(#[cfg(feature = "direct")]),
    };

    Ok(quote! {
        #impl_cfg
        impl #generics ::stm32wb_hci::direct::Direct for #name #generics {
            type Output = #output_ty;

            #[inline]
            #[allow(unused_variables, unused_mut, clippy::all)]
            unsafe fn call(
                &self,
            ) -> ::core::result::Result<Self::Output, ::stm32wb_hci::direct::Error> {
                use ::stm32wb_hci::direct::__private as d;
                #extern_decls
                #(#setup)*
                #(#outputs)*
                d::status(unsafe { #function(#(#c_args),*) })?;
                #finish
            }
        }
    })
}

fn is_ident(ty: &syn::Type, name: &str) -> bool {
    matches!(ty, syn::Type::Path(path) if path.qself.is_none() && path.path.is_ident(name))
}

fn is_primitive_array(ty: &syn::Type, name: &str) -> bool {
    matches!(ty, syn::Type::Array(array) if is_ident(&array.elem, name))
}

fn rust_scalar(scalar: Scalar) -> TokenStream {
    let ident = format_ident!("{}", scalar.name());
    quote!(#ident)
}

fn c_param_type(ty: &DirectType) -> TokenStream {
    match ty {
        DirectType::Scalar(scalar) => rust_scalar(*scalar),
        DirectType::ConstPtr(pointee) => c_pointer(pointee, quote!(*const)),
        DirectType::MutPtr(pointee) => c_pointer(pointee, quote!(*mut)),
    }
}

/// The Rust FFI pointer type for a C pointer parameter: integers by their
/// exact scalar type, packed structures and unions as pointers to wire bytes.
fn c_pointer(pointee: &DirectPointee, kind: TokenStream) -> TokenStream {
    match pointee {
        DirectPointee::Scalar(scalar) => {
            let ty = rust_scalar(*scalar);
            quote!(#kind #ty)
        }
        DirectPointee::Record(_) => quote!(#kind u8),
    }
}

/// The `unsafe extern "C"` block declaring `function` with the exact symbol
/// and parameter types from `signature`.
fn extern_fn(signature: &DirectSignature, function: &syn::Ident) -> TokenStream {
    let link_name = &signature.symbol;
    let call_params = signature.params.iter().enumerate().map(|(index, param)| {
        let arg = format_ident!("a{index}");
        let ty = c_param_type(&param.ty);
        quote!(#arg: #ty)
    });
    quote! {
        unsafe extern "C" {
            #[link_name = #link_name]
            fn #function(#(#call_params),*) -> u8;
        }
    }
}

/// The width of one element in bytes.
fn width(element: &Element, structs: &Structs) -> syn::Result<usize> {
    element_width(element, structs)
        .map(usize::from)
        .map_err(|failure| syn::Error::new(Span::call_site(), failure.to_string()))
}

/// The body of `Direct::call`, driven by the extracted `signature`.
fn call(
    c_name: &str,
    signature: &DirectSignature,
    completion: Completion,
    params: &[Field],
    structs: &Structs,
    returns: &[Field],
    return_structs: &Structs,
) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(Span::call_site(), format!("{c_name}: {message}"));
    let function = format_ident!("{c_name}");
    let params_max = Layout::Fields(params.to_vec())
        .envelope(structs)
        .map_err(|failure| error(failure.to_string()))?
        .ok_or_else(|| error("params layout has no envelope".into()))?
        .max;

    let mut c_args = Vec::new();
    let mut reads = Vec::new();
    // Each parameter's encoded bytes, for echoes, and value, for counts and
    // selectors.
    let mut param_bytes = BTreeMap::new();
    let mut values = BTreeMap::new();

    for (index, field) in params.iter().enumerate() {
        let bytes = format_ident!("b{index}");
        let arg = format_ident!("p{index}");
        match &field.ty {
            FieldType::Scalar(scalar) => {
                let ty = rust_scalar(*scalar);
                let width = usize::from(scalar.width());
                reads.push(quote! {
                    let #bytes: &[u8] = r.array::<#width>()?;
                    let #arg = #ty::from_le_bytes(d::element::<#width>(#bytes, 0));
                });
                values.insert(field.name.as_str(), quote!(#arg));
            }
            FieldType::Struct(name) => {
                let width = usize::from(
                    struct_width(name, structs).map_err(|failure| error(failure.to_string()))?,
                );
                reads.push(quote!(let #bytes: &[u8] = r.take(#width)?;));
                c_args.push(quote!(#bytes.as_ptr()));
                param_bytes.insert(field.name.as_str(), bytes);
                continue;
            }
            FieldType::Array { element, len } => {
                let len = usize::from(*len);
                reads.push(elements(&bytes, &arg, element, structs, quote!(#len), len)?);
                c_args.push(quote!(#arg));
                param_bytes.insert(field.name.as_str(), bytes);
                continue;
            }
            FieldType::Counted {
                element,
                count,
                capacity,
            } => {
                let count = values
                    .get(count.as_str())
                    .ok_or_else(|| error(format!("missing count parameter `{count}`")))?
                    .clone();
                let capacity = usize::from(*capacity);
                let len = format_ident!("n{index}");
                reads.push(quote!(let #len = d::count(#count, #capacity)?;));
                reads.push(elements(
                    &bytes,
                    &arg,
                    element,
                    structs,
                    quote!(#len),
                    capacity,
                )?);
                c_args.push(quote!(#arg));
                param_bytes.insert(field.name.as_str(), bytes);
                continue;
            }
            FieldType::Union { selector, variants } => {
                let selector = values
                    .get(selector.as_str())
                    .ok_or_else(|| error(format!("missing union selector `{selector}`")))?
                    .clone();
                let max_width = variants
                    .iter()
                    .map(|variant| usize::from(variant.width))
                    .max()
                    .unwrap_or(0);
                let mut arms = Vec::new();
                let mut default = quote!(return Err(d::Error::Invalid));
                for variant in variants {
                    let width = usize::from(variant.width);
                    match variant.tag {
                        Some(tag) => arms.push(quote!(#tag => #width,)),
                        None => default = quote!(#width),
                    }
                }
                let union_buf = format_ident!("u{index}");
                reads.push(quote! {
                    let #bytes: &[u8] = r.take(match #selector as u64 {
                        #(#arms)*
                        _ => #default,
                    })?;
                    let mut #union_buf = [0u8; #max_width];
                    #union_buf[..#bytes.len()].copy_from_slice(#bytes);
                });
                c_args.push(quote!(#union_buf.as_ptr()));
                param_bytes.insert(field.name.as_str(), bytes);
                continue;
            }
            FieldType::Optional(_) | FieldType::Trailing { .. } => {
                return Err(error(format!(
                    "parameter `{}` has no direct C ABI representation",
                    field.name
                )));
            }
        }
        c_args.push(quote!(#arg));
        param_bytes.insert(field.name.as_str(), bytes);
    }

    let mut outputs = Vec::new();
    let mut puts = Vec::new();
    let mut return_values = BTreeMap::new();
    let after_status = match completion {
        Completion::CommandStatus => &[][..],
        Completion::CommandComplete => match returns {
            [status, rest @ ..]
                if status.name == "Status" && status.ty == FieldType::Scalar(Scalar::U8) =>
            {
                rest
            }
            [] => &[][..],
            _ => {
                return Err(error(
                    "return parameters do not start with Status: u8".into(),
                ));
            }
        },
    };
    for (index, field) in after_status.iter().enumerate() {
        if let Some(bytes) = param_bytes.get(field.name.as_str()) {
            puts.push(quote!(w.put(#bytes)?;));
            continue;
        }
        let out = format_ident!("o{index}");
        match &field.ty {
            FieldType::Scalar(scalar) => {
                let ty = rust_scalar(*scalar);
                outputs.push(quote!(let mut #out: #ty = 0;));
                c_args.push(quote!(&mut #out));
                puts.push(quote!(w.put(&#out.to_le_bytes())?;));
                return_values.insert(field.name.as_str(), quote!(#out));
            }
            FieldType::Struct(name) => {
                let width = usize::from(
                    struct_width(name, return_structs)
                        .map_err(|failure| error(failure.to_string()))?,
                );
                outputs.push(quote!(let mut #out = [0u8; #width];));
                c_args.push(quote!(#out.as_mut_ptr()));
                puts.push(quote!(w.put(&#out)?;));
            }
            FieldType::Array { element, len } => {
                let len = usize::from(*len);
                outputs.push(output_buffer(&out, element, return_structs, len)?);
                c_args.push(quote!(#out.as_mut_ptr()));
                puts.push(put_elements(&out, element, return_structs, quote!(#len))?);
            }
            FieldType::Counted {
                element,
                count,
                capacity,
            } => {
                let count = return_values
                    .get(count.as_str())
                    .ok_or_else(|| error(format!("missing return count `{count}`")))?
                    .clone();
                let capacity = usize::from(*capacity);
                outputs.push(output_buffer(&out, element, return_structs, capacity)?);
                c_args.push(quote!(#out.as_mut_ptr()));
                let len = format_ident!("m{index}");
                puts.push(quote!(let #len = d::count(#count, #capacity)?;));
                puts.push(put_elements(&out, element, return_structs, quote!(#len))?);
            }
            FieldType::Union { .. } | FieldType::Optional(_) | FieldType::Trailing { .. } => {
                return Err(error(format!(
                    "unsupported return parameter `{}` in direct call",
                    field.name
                )));
            }
        }
    }

    if c_args.len() != signature.params.len() {
        return Err(error(format!(
            "direct call produced {} arguments, but {} expects {}",
            c_args.len(),
            signature.symbol,
            signature.params.len()
        )));
    }

    let extern_decl = extern_fn(signature, &function);
    let finish = match completion {
        Completion::CommandStatus => quote!(Ok(())),
        Completion::CommandComplete => {
            let returns_max = Layout::Fields(after_status.to_vec())
                .envelope(return_structs)
                .map_err(|failure| error(failure.to_string()))?
                .ok_or_else(|| error("returns layout has no envelope".into()))?
                .max;
            quote! {
                let mut wbuf = [0u8; #returns_max];
                let mut w = d::Writer::new(&mut wbuf);
                #(#puts)*
                w.finish()
            }
        }
    };
    Ok(quote! {
        use ::stm32wb_hci::direct::__private as d;
        #extern_decl
        let mut buf = [0u8; #params_max];
        let mut r = d::Reader::new(&mut buf, ::bt_hci::cmd::Cmd::params(self))?;
        #(#reads)*
        r.finish()?;
        #(#outputs)*
        d::status(unsafe { #function(#(#c_args),*) })?;
        #finish
    })
}

/// Read `len` elements into `bytes`, and in `arg` the pointer to pass: to
/// the encoded bytes, or for integers wider than a byte to an aligned copy
/// with room for `room` elements.
fn elements(
    bytes: &proc_macro2::Ident,
    arg: &proc_macro2::Ident,
    element: &Element,
    structs: &Structs,
    len: TokenStream,
    room: usize,
) -> syn::Result<TokenStream> {
    let width = width(element, structs)?;
    Ok(match element {
        Element::Scalar(scalar) if width > 1 => {
            let ty = rust_scalar(*scalar);
            let copy = format_ident!("{arg}_copy");
            quote! {
                let #bytes: &[u8] = r.take(#len * #width)?;
                let mut #copy = [0 as #ty; #room];
                for (index, value) in #copy.iter_mut().take(#len).enumerate() {
                    *value = #ty::from_le_bytes(d::element::<#width>(#bytes, index));
                }
                let #arg = #copy.as_ptr();
            }
        }
        Element::Scalar(Scalar::I8) => quote! {
            let #bytes: &[u8] = r.take(#len * #width)?;
            let #arg = #bytes.as_ptr().cast::<i8>();
        },
        Element::Scalar(_) | Element::Struct(_) => quote! {
            let #bytes: &[u8] = r.take(#len * #width)?;
            let #arg = #bytes.as_ptr();
        },
    })
}

/// An output buffer for `len` elements.
fn output_buffer(
    out: &proc_macro2::Ident,
    element: &Element,
    structs: &Structs,
    len: usize,
) -> syn::Result<TokenStream> {
    let width = width(element, structs)?;
    Ok(match element {
        Element::Scalar(scalar) => {
            let ty = rust_scalar(*scalar);
            quote!(let mut #out = [0 as #ty; #len];)
        }
        Element::Struct(_) => {
            let bytes = len * width;
            quote!(let mut #out = [0u8; #bytes];)
        }
    })
}

/// Put the first `len` elements of `out`.
fn put_elements(
    out: &proc_macro2::Ident,
    element: &Element,
    structs: &Structs,
    len: TokenStream,
) -> syn::Result<TokenStream> {
    Ok(match element {
        Element::Scalar(Scalar::U8) => quote!(w.put(&#out[..#len])?;),
        Element::Scalar(_) => quote! {
            for value in &#out[..#len] {
                w.put(&value.to_le_bytes())?;
            }
        },
        Element::Struct(_) => {
            let width = width(element, structs)?;
            quote!(w.put(&#out[..#len * #width])?;)
        }
    })
}

#[cfg(test)]
mod tests {
    use stm32wb_catalog::{Platform, bundled};

    use super::*;

    #[test]
    fn direct_uses_extracted_lowercase_and_uppercase_symbols() {
        let wba = bundled(Platform::Stm32wba).unwrap();
        let tokens = expand(wba, "hci_reset", |_| (quote!(Reset), None))
            .unwrap()
            .to_string();
        assert!(tokens.contains("link_name = \"hci_reset\""), "{tokens}");
        assert!(tokens.contains("link_name = \"HCI_RESET\""), "{tokens}");
        assert!(
            tokens.contains("DirectImplemented for :: stm32wb_hci :: catalog :: hci_reset"),
            "{tokens}"
        );
    }

    #[test]
    fn direct_extern_emits_extracted_signatures_per_release() {
        let ident = format_ident!("hci_le_set_extended_scan_parameters");
        let tokens = expand_extern(&ident).unwrap().to_string();
        assert!(
            tokens.contains("link_name = \"hci_le_set_extended_scan_parameters\""),
            "{tokens}"
        );
        assert!(
            tokens.contains("link_name = \"HCI_LE_SET_EXTENDED_SCAN_PARAMETERS\""),
            "{tokens}"
        );
        assert!(tokens.contains("a3 : * const u8"), "{tokens}");

        // Commands added in 1.7.0+ have one uppercase signature and need no cfg.
        let v2 = format_ident!("hci_le_set_periodic_advertising_subevent_data");
        let tokens = expand_extern(&v2).unwrap().to_string();
        assert!(
            tokens.contains("link_name = \"HCI_LE_SET_PERIODIC_ADVERTISING_SUBEVENT_DATA\""),
            "{tokens}"
        );
        assert!(!tokens.contains("# [cfg"), "{tokens}");
    }

    #[test]
    fn vendor_commands_generate_zero_copy_direct_calls() {
        let wba = bundled(Platform::Stm32wba).unwrap();
        let input: crate::parse::Input = syn::parse_str(
            "aci_hal_ead_encrypt_decrypt => HalEadEncryptDecrypt {
                mode: EadMode,
                key: [u8; 16],
                iv: [u8; 8],
                in_data: &'a [u8],
            } -> HalEadData {
                out_data: BoundedBytes<249>,
            }",
        )
        .unwrap();
        let tokens = crate::command::expand_in(&[wba], input, crate::parse::Channel::Vendor)
            .unwrap()
            .to_string();
        assert!(tokens.contains("Direct for HalEadEncryptDecrypt"), "{tokens}");
        assert!(tokens.contains("p . key . as_ptr ()"), "{tokens}");
        assert!(tokens.contains("p . in_data . as_ptr ()"), "{tokens}");
        assert!(tokens.contains("MaybeUninit :: < u8 > :: uninit ()"), "{tokens}");
        assert!(tokens.contains("from_uninit"), "{tokens}");
        assert!(!tokens.contains("d :: Reader"), "{tokens}");
        assert!(!tokens.contains("d :: Writer"), "{tokens}");
    }

    #[test]
    fn no_direct_omits_direct_impl_and_marker() {
        let wba = bundled(Platform::Stm32wba).unwrap();
        let input: crate::parse::Input = syn::parse_str(
            "#[wire(no_direct)]
            hci_le_set_extended_scan_parameters => LeSetExtScanParams {
                own_address_type: HciOwnAddressType,
                scanning_filter_policy: ScanningFilterPolicy,
                scanning_phys: ScanningPhys,
                scan_param_phy: [ScanParamPhy; 2],
            }",
        )
        .unwrap();
        let tokens = crate::command::expand_in(&[wba], input, crate::parse::Channel::Standard)
            .unwrap()
            .to_string();
        assert!(!tokens.contains("Direct for LeSetExtScanParams"), "{tokens}");
        assert!(!tokens.contains("DirectImplemented"), "{tokens}");
    }
}
