//! `vendor_command!`: an ST vendor command whose identity, availability, and
//! wire layout come from the catalog.

use std::{ptr, slice};

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use stm32wb_catalog::layout::{element_width, struct_width};
use stm32wb_catalog::{
    Bearer, Bundled, Catalog, CommandScope, Completion, Domain, DomainKind, Element, EventScope,
    Field, FieldType, Platform, Profile, ReleaseRange, Scalar, Structs, UnionVariant, Version,
};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Ident, LitInt, LitStr, Token, Type, braced, parenthesized};

use crate::{cfg, complete};

/// ```text
/// /// Documentation for the command.
/// aci_hal_read_config_data => HalReadConfigData { offset: u8 } -> HalConfigData {
///     data: BoundedBytes<250>,
/// }
/// ```
#[derive(Clone)]
pub struct Input {
    attrs: Vec<Attribute>,
    c_name: Ident,
    params: Fields,
    /// Return parameters after the status, which bt-hci consumes itself.
    returns: Option<Fields>,
}

/// A named list of fields matched against a catalog layout.
#[derive(Clone)]
pub(crate) struct Fields {
    pub(crate) name: Ident,
    pub(crate) fields: Vec<InputField>,
}

#[derive(Clone)]
pub(crate) struct InputField {
    /// The catalog member this field encodes, when it is not the Rust name.
    wire_name: Option<LitStr>,
    /// The releases of each platform with the field, in `Platform::ALL`
    /// order.
    bounds: [Bounds; 2],
    /// The only platform with the field, if it is not on both.
    platform: Option<(Platform, Span)>,
    /// The documented values the field's type deliberately does not stand
    /// for, each with the reason.
    omitted: Vec<Omission>,
    pub(crate) name: Ident,
    pub(crate) ty: Type,
}

/// A documented value a field's type deliberately does not stand for.
#[derive(Clone)]
struct Omission {
    value: i64,
    span: Span,
}

/// The releases of one platform a field exists in.
#[derive(Clone, Copy, Default)]
pub(crate) struct Bounds {
    /// The first release with the field; it is declared in no earlier one.
    pub(crate) since: Option<(Version, Span)>,
    /// The first release without the field; it is declared in no later one.
    pub(crate) before: Option<(Version, Span)>,
}

/// The `#[wire]` keys bounding a field's releases of `platform`.
pub(crate) fn bound_keys(platform: Platform) -> (&'static str, &'static str) {
    match platform {
        Platform::Stm32wb => ("since", "before"),
        Platform::Stm32wba => ("wba_since", "wba_before"),
    }
}

/// The index of `platform` in `Platform::ALL`.
fn platform_index(platform: Platform) -> usize {
    match platform {
        Platform::Stm32wb => 0,
        Platform::Stm32wba => 1,
    }
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let c_name = input.parse()?;
        input.parse::<Token![=>]>()?;
        let params = input.parse()?;
        let returns = if input.parse::<Option<Token![->]>>()?.is_some() {
            Some(input.parse()?)
        } else {
            None
        };
        Ok(Self {
            attrs,
            c_name,
            params,
            returns,
        })
    }
}

impl Parse for Fields {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let name = input.parse()?;
        let body;
        braced!(body in input);
        let fields = Punctuated::<syn::Field, Token![,]>::parse_terminated_with(
            &body,
            syn::Field::parse_named,
        )?
        .into_iter()
        .map(InputField::new)
        .collect::<syn::Result<_>>()?;
        Ok(Self { name, fields })
    }
}

impl InputField {
    fn new(field: syn::Field) -> syn::Result<Self> {
        if !matches!(field.vis, syn::Visibility::Inherited) {
            return Err(syn::Error::new(
                field.vis.span(),
                "fields are always public; remove the visibility",
            ));
        }
        let mut wire_name = None;
        let mut bounds = [Bounds::default(); 2];
        let mut platform = None;
        let mut omitted: Vec<Omission> = Vec::new();
        let mut given = Vec::new();
        for attr in &field.attrs {
            if !attr.path().is_ident("wire") {
                return Err(syn::Error::new(
                    attr.span(),
                    "only #[wire(name = \"...\", since = \"...\", before = \"...\", \
                     wba_since = \"...\", wba_before = \"...\", platform = \"...\", \
                     omit(<value>, \"<reason>\"))] is supported on fields",
                ));
            }
            attr.parse_nested_meta(|meta| {
                // A repeated key would silently replace the earlier value;
                // each omission adds a value instead.
                if let Some(key) = meta.path.get_ident()
                    && key != "omit"
                {
                    if given.contains(key) {
                        return Err(meta.error(format!("`{key}` is given twice")));
                    }
                    given.push(key.clone());
                }
                let bound = [
                    ("since", Platform::Stm32wb, true),
                    ("before", Platform::Stm32wb, false),
                    ("wba_since", Platform::Stm32wba, true),
                    ("wba_before", Platform::Stm32wba, false),
                ]
                .into_iter()
                .find(|(key, ..)| meta.path.is_ident(key));
                if meta.path.is_ident("name") {
                    wire_name = Some(meta.value()?.parse()?);
                    Ok(())
                } else if let Some((_, on, since)) = bound {
                    let release: LitStr = meta.value()?.parse()?;
                    let version = release
                        .value()
                        .parse::<Version>()
                        .map_err(|error| syn::Error::new(release.span(), error.to_string()))?;
                    let bound = Some((version, release.span()));
                    let bounds = &mut bounds[platform_index(on)];
                    if since {
                        bounds.since = bound;
                    } else {
                        bounds.before = bound;
                    }
                    Ok(())
                } else if meta.path.is_ident("platform") {
                    let name: LitStr = meta.value()?.parse()?;
                    let only = Platform::ALL
                        .into_iter()
                        .find(|platform| platform.feature().trim_start_matches('_') == name.value())
                        .ok_or_else(|| {
                            syn::Error::new(name.span(), "expected \"stm32wb\" or \"stm32wba\"")
                        })?;
                    platform = Some((only, name.span()));
                    Ok(())
                } else if meta.path.is_ident("omit") {
                    let content;
                    parenthesized!(content in meta.input);
                    let value: LitInt = content.parse()?;
                    content.parse::<Token![,]>()?;
                    let reason: LitStr = content.parse()?;
                    if !content.is_empty() {
                        return Err(content.error("expected `omit(<value>, \"<reason>\")`"));
                    }
                    if reason.value().trim().is_empty() {
                        return Err(syn::Error::new(
                            reason.span(),
                            "say why the type leaves the value out",
                        ));
                    }
                    let parsed = value.base10_parse::<i64>()?;
                    if omitted.iter().any(|omission| omission.value == parsed) {
                        return Err(syn::Error::new(value.span(), "the value is omitted twice"));
                    }
                    omitted.push(Omission {
                        value: parsed,
                        span: value.span(),
                    });
                    Ok(())
                } else {
                    Err(meta.error(
                        "expected `name = \"<catalog member>\"`, `since`, `before`, \
                         `wba_since`, or `wba_before` = \"<release>\", \
                         `platform = \"<platform>\"`, or `omit(<value>, \"<reason>\")`",
                    ))
                }
            })?;
        }
        if let Some((only, span)) = platform
            && Platform::ALL.into_iter().any(|other| {
                let bounds = bounds[platform_index(other)];
                other != only && (bounds.since.is_some() || bounds.before.is_some())
            })
        {
            return Err(syn::Error::new(
                span,
                "a field on one platform has no releases of the other",
            ));
        }
        Ok(Self {
            wire_name,
            bounds,
            platform,
            omitted,
            name: field.ident.expect("parse_named yields named fields"),
            ty: field.ty,
        })
    }

    /// The releases of `platform` with the field.
    pub(crate) fn bounds(&self, platform: Platform) -> Bounds {
        self.bounds[platform_index(platform)]
    }

    /// Whether the field is declared on `platform`.
    pub(crate) fn is_on(&self, platform: Platform) -> bool {
        self.platform.is_none_or(|(only, _)| only == platform)
    }

    /// Whether the field is declared on some releases or platforms only.
    pub(crate) fn is_specific(&self) -> bool {
        self.platform.is_some()
            || self
                .bounds
                .iter()
                .any(|bounds| bounds.since.is_some() || bounds.before.is_some())
    }

    /// Whether the field exists throughout `releases` of `platform`.
    pub(crate) fn exists_in(&self, platform: Platform, releases: ReleaseRange) -> bool {
        let Bounds { since, before } = self.bounds(platform);
        self.is_on(platform)
            && since.is_none_or(|(since, _)| since <= releases.first)
            && before.is_none_or(|(before, _)| releases.last < before)
    }

    fn matches(&self, member: &str) -> bool {
        match &self.wire_name {
            Some(wire_name) => wire_name.value() == member,
            None => self.name == snake_case(member),
        }
    }
}

/// Which channel a command is sent on or an event arrives on, which decides
/// how it is declared.
#[derive(Clone, Copy, PartialEq)]
pub enum Channel {
    /// The BLE channel: an ACI command is a bt-hci command, and an ACI event
    /// a `VendorEvent`.
    Vendor,
    /// The system channel: an SHCI command is a `SystemCommand`, and an SHCI
    /// event a `SystemEvent`.
    System,
    /// The BLE channel's Bluetooth Core commands bt-hci declares differently
    /// from the catalog, or lacks: bt-hci commands. Core events are
    /// bt-hci's own.
    Standard,
}

impl Channel {
    fn scope(self) -> CommandScope {
        match self {
            Channel::Vendor => CommandScope::Vendor,
            Channel::System => CommandScope::System,
            Channel::Standard => CommandScope::Standard,
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Channel::Vendor => "an ST vendor command",
            Channel::System => "an ST system command",
            Channel::Standard => "a Bluetooth Core command",
        }
    }

    /// The ST event scope the channel carries; Bluetooth Core events have
    /// two, which `carries_event` accepts.
    pub(crate) fn event_scope(self) -> EventScope {
        match self {
            Channel::Vendor => EventScope::Vendor,
            Channel::System => EventScope::System,
            Channel::Standard => unreachable!("Core events have two scopes"),
        }
    }

    /// Whether the channel carries events of `scope`.
    pub(crate) fn carries_event(self, scope: EventScope) -> bool {
        match self {
            Channel::Standard => matches!(scope, EventScope::Standard | EventScope::LeMeta),
            channel => scope == channel.event_scope(),
        }
    }

    /// The kind of event the channel carries: `vendor`, `system`, or
    /// `Bluetooth Core`.
    pub(crate) fn event_kind(self) -> &'static str {
        match self {
            Channel::Vendor => "vendor",
            Channel::System => "system",
            Channel::Standard => "Bluetooth Core",
        }
    }

    /// Who defines the channel's events, for messages.
    pub(crate) fn event_owner(self) -> &'static str {
        match self {
            Channel::Vendor | Channel::System => "an ST",
            Channel::Standard => "a",
        }
    }
}

pub fn expand(input: Input, channel: Channel) -> syn::Result<TokenStream> {
    expand_in(&crate::catalogs()?, input, channel)
}

/// The declaration for each of `catalogs` having the command.
pub(crate) fn expand_in(
    catalogs: &[&'static Bundled],
    input: Input,
    channel: Channel,
) -> syn::Result<TokenStream> {
    let c_name = input.c_name.to_string();
    crate::per_platform(
        catalogs,
        |catalog| catalog.command_named(&c_name).is_some(),
        |bundled| expand_on(bundled, &input, channel),
    )
}

/// The declaration for one platform's catalog.
fn expand_on(
    bundled: &'static Bundled,
    input: &Input,
    channel: Channel,
) -> syn::Result<TokenStream> {
    let variants = Command::resolve(bundled, input, channel)?;
    let several = variants.len() > 1;
    let mut tokens = TokenStream::new();
    for variant in &variants {
        let expanded = expand_variant(variant, channel).map_err(|error| {
            if several {
                syn::Error::new(
                    error.span(),
                    format!("in releases {}: {error}", variant.releases),
                )
            } else {
                error
            }
        })?;
        tokens.extend(expanded);
    }
    let c_name = input.c_name.to_string();
    if channel != Channel::System {
        let name = &input.params.name;
        let platform = bundled.catalog.platform;
        tokens.extend(crate::direct::expand(bundled, &c_name, |releases| {
            let fields = fields_in(&input.params, platform, releases);
            let generics =
                crate::direct::lifetime_generics(fields.fields.iter().map(|field| &field.ty));
            (quote!(#name #generics), generics)
        })?);
    }
    tokens.extend(
        complete::declared(bundled, complete::Kind::Command, &c_name)
            .map_err(|error| syn::Error::new(input.c_name.span(), error.to_string()))?,
    );
    Ok(tokens)
}

/// The declaration for the releases sharing one set of declared fields.
fn expand_variant(command: &Command<'_>, channel: Channel) -> syn::Result<TokenStream> {
    let input = &command.input;
    let facts = &command.facts;
    let c_name = &input.c_name;
    let name = &input.params.name;

    let returned = match (facts.completion, &input.returns) {
        (Completion::CommandStatus, Some(returns)) => {
            return Err(syn::Error::new(
                returns.name.span(),
                format!("{c_name} completes with Command Status, which has no return parameters"),
            ));
        }
        (Completion::CommandStatus, None) => None,
        (Completion::CommandComplete, returns) => {
            let after_status = match facts.returns {
                [status, rest @ ..]
                    if status.name == "Status" && status.ty == FieldType::Scalar(Scalar::U8) =>
                {
                    rest
                }
                _ => {
                    return Err(syn::Error::new(
                        c_name.span(),
                        format!("{c_name}'s return parameters do not start with a status"),
                    ));
                }
            };
            match (after_status, returns) {
                ([], None) => None,
                ([], Some(returns)) => {
                    return Err(syn::Error::new(
                        returns.name.span(),
                        format!(
                            "{c_name} returns only a status; remove `-> {}`",
                            returns.name
                        ),
                    ));
                }
                (_, None) => {
                    return Err(syn::Error::new(
                        name.span(),
                        format!(
                            "{c_name} returns {}; declare them with `-> {name}Return {{ ... }}`",
                            after_status
                                .iter()
                                .map(|member| snake_case(&member.name))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                }
                (members, Some(returns)) => Some((
                    returns,
                    plan(
                        c_name,
                        returns,
                        members,
                        &command.return_names[1..],
                        facts.return_structs,
                        Side::Returns,
                    )?,
                )),
            }
        }
    };
    let params = plan(
        c_name,
        &input.params,
        facts.params,
        &command.param_names,
        facts.structs,
        Side::Params,
    )?;

    let cfg = command
        .cfg
        .as_ref()
        .map(|predicate| quote!(#[cfg(#predicate)]));
    let return_type = match (&returned, facts.completion) {
        (Some((returns, _)), _) => {
            let returns_name = &returns.name;
            Some(quote!(#returns_name))
        }
        (None, Completion::CommandComplete) => Some(quote!(())),
        (None, Completion::CommandStatus) => None,
    };
    let returns_tokens = return_type
        .as_ref()
        .map(|ty| quote!(Return = #ty;))
        .unwrap_or_default();
    // No return parameter addresses a bearer.
    let no_bearers = [BearerGroup {
        positions: Vec::new(),
        cfg: command.cfg.clone(),
        releases: command.releases.to_string(),
    }];
    let widths = width_assertions(&cfg, &input.params.name, &params)
        .chain(bearer_assertions(
            &input.params.name,
            &params,
            facts.params,
            &command.bearers,
        ))
        .chain(value_assertions(
            &input.params.name,
            &params,
            facts.params,
            &command.documented,
            Side::Params,
            false,
        ))
        .chain(returned.iter().flat_map(|(returns, slots)| {
            width_assertions(&cfg, &returns.name, slots)
                .chain(bearer_assertions(
                    &returns.name,
                    slots,
                    facts.returns,
                    &no_bearers,
                ))
                .chain(value_assertions(
                    &returns.name,
                    slots,
                    &facts.returns[1..],
                    &command.return_documented,
                    Side::Returns,
                    true,
                ))
        }));
    let return_struct = returned
        .iter()
        .map(|(returns, slots)| return_struct(name, returns, slots, &cfg));
    let attrs = &input.attrs;
    let declaration = if channel == Channel::System {
        let return_type = match &returned {
            Some((returns, _)) => {
                let returns_name = &returns.name;
                quote!(#returns_name)
            }
            None => quote!(()),
        };
        encoded_command(
            input,
            &params,
            &cfg,
            Declares::System {
                opcode: facts.opcode,
                return_type,
            },
        )?
    } else if input.params.fields.is_empty() {
        let group = opcode_group(facts.opcode);
        let ocf = facts.opcode & 0x03FF;
        quote! {
            #cfg
            ::bt_hci::cmd::cmd! {
                #(#attrs)*
                #name(#group, #ocf) {
                    Params = ();
                    #returns_tokens
                }
            }

            #cfg
            impl ::stm32wb_hci::catalog::Supported for #name {}
        }
    } else {
        encoded_command(
            input,
            &params,
            &cfg,
            Declares::Cmd {
                group: opcode_group(facts.opcode),
                ocf: facts.opcode & 0x03FF,
                return_type,
            },
        )?
    };
    Ok(quote! {
        #declaration
        #(#return_struct)*
        #(#widths)*
    })
}

/// bt-hci's name for the opcode group of `opcode`, which the catalog
/// validates.
fn opcode_group(opcode: u16) -> Ident {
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
fn return_struct(
    command: &Ident,
    returns: &Fields,
    slots: &[Slot<'_>],
    cfg: &Option<TokenStream>,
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
        Slot::Selector { .. } | Slot::Union { .. } | Slot::Optional { .. } => {
            unreachable!("plan rejects unions and optional members in return parameters")
        },
    });
    let max_lens = slots.iter().map(|slot| {
        let len = match slot {
            Slot::Fixed { width, .. } => usize::from(*width),
            Slot::Count { scalar, .. } => usize::from(scalar.width()),
            Slot::Elements {
                capacity, element, ..
            } => usize::from(*capacity) * usize::from(element.width()),
            Slot::Selector { .. } | Slot::Union { .. } | Slot::Optional { .. } => {
                unreachable!("plan rejects unions and optional members in return parameters")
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
                filled += #len;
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
                Slot::Elements { field, element, .. } => {
                    flush_fixed(&mut stmts, &mut fixed_len, &mut counts);
                    let count = count_of(field);
                    let width = usize::from(element.width());
                    stmts.push(quote! {
                        let start = filled;
                        filled += usize::from(#count) * #width;
                        reader
                            .read_exact(
                                buf.get_mut(start..filled)
                                    .ok_or(::bt_hci::ReadHciError::BufferTooSmall)?,
                            )
                            #wait?;
                    });
                }
                Slot::Selector { .. } | Slot::Union { .. } | Slot::Optional { .. } => {
                    unreachable!("plan rejects unions and optional members in return parameters")
                }
            }
        }
        flush_fixed(&mut stmts, &mut fixed_len, &mut counts);
        stmts
    };
    let (sync_reads, async_reads) = (reads(false), reads(true));
    let doc = format!("Return parameters of [`{command}`] after the status.");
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

        #cfg
        impl<'de> ::bt_hci::ReadHci<'de> for #name {
            const MAX_LEN: usize = 0 #(+ #max_lens)*;

            fn read_hci<R: ::embedded_io::Read>(
                mut reader: R,
                buf: &'de mut [u8],
            ) -> Result<Self, ::bt_hci::ReadHciError<R::Error>> {
                let mut filled = 0;
                #(#sync_reads)*
                Ok(<Self as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(&buf[..filled])?)
            }

            async fn read_hci_async<R: ::embedded_io_async::Read>(
                mut reader: R,
                buf: &'de mut [u8],
            ) -> Result<Self, ::bt_hci::ReadHciError<R::Error>> {
                let mut filled = 0;
                #(#async_reads)*
                Ok(<Self as ::bt_hci::FromHciBytes<'_>>::from_hci_bytes_complete(&buf[..filled])?)
            }
        }
    }
}

/// A command with parameters. The parameters get their own encoding instead of
/// bt-hci's packed structs, which require every field to have a fixed memory
/// layout. The encoding follows the catalog order, writes array fields one
/// element at a time, writes each derived member (the count of a
/// variable-length field or the selector of a union) from the field it serves,
/// and validates capacities and optional parameter order in `TryFrom` (and
/// `try_new`) while keeping the parameter struct's fields public.
fn encoded_command(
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
    // Each capacity leaves room for the fixed members, but several
    // variable-length members can still overflow the one-byte length together.
    let total_check = (checks.len() > 1).then(|| {
        quote! {
            let len = ::bt_hci::WriteHci::size(&params);
            if len > usize::from(u8::MAX) {
                return Err(::stm32wb_hci::wire::TooLong {
                    field: "parameters",
                    len,
                    capacity: usize::from(u8::MAX),
                });
            }
        }
    });
    // Optional members are sent in order up to the first one omitted, so a
    // later one supplied without an earlier one cannot be sent.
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
    let (conversion, constructor, params_doc) = if !gaps.is_empty() {
        (
            quote! {
                #cfg
                impl #generics ::core::convert::TryFrom<#params_name #generics> for #name #generics {
                    type Error = ::stm32wb_hci::wire::OmittedBefore;

                    fn try_from(params: #params_name #generics) -> Result<Self, Self::Error> {
                        #(#gaps)*
                        Ok(Self(params))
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
                        #total_check
                        Ok(Self(params))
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
                    type Params = #params_name #generics;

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
                        <#params_name #generics as ::bt_hci::WriteHci>::size(&self.0) + 3
                    }

                    fn write_hci<W: ::embedded_io::Write>(
                        &self,
                        mut writer: W,
                    ) -> Result<(), W::Error> {
                        writer.write_all(&<Self as ::bt_hci::cmd::Cmd>::header(self))?;
                        <#params_name #generics as ::bt_hci::WriteHci>::write_hci(&self.0, writer)
                    }

                    async fn write_hci_async<W: ::embedded_io_async::Write>(
                        &self,
                        mut writer: W,
                    ) -> Result<(), W::Error> {
                        writer.write_all(&<Self as ::bt_hci::cmd::Cmd>::header(self)).await?;
                        <#params_name #generics as ::bt_hci::WriteHci>::write_hci_async(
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
        } => quote! {
            #cfg
            impl #generics ::stm32wb_hci::wire::SystemCommand for #name #generics {
                const OPCODE: u16 = #opcode;
                type Params = #params_name #generics;
                type Return = #return_type;

                fn params(&self) -> &Self::Params {
                    &self.0
                }
            }
        },
    };
    Ok(quote! {
        #cfg
        #[doc = #params_doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[cfg_attr(feature = "defmt", derive(defmt::Format))]
        pub struct #params_name #generics {
            #(pub #names: #types,)*
        }

        #cfg
        impl #generics ::bt_hci::WriteHci for #params_name #generics {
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
        pub struct #name #generics(#params_name #generics);

        #command_traits

        #conversion

        #cfg
        impl #generics #name #generics {
            #constructor
        }
    })
}

/// How `encoded_command` declares the command around its parameters.
enum Declares {
    /// A bt-hci command, with its opcode group, OCF, and return type (`None`
    /// for Command Status commands).
    Cmd {
        group: Ident,
        ocf: u16,
        return_type: Option<TokenStream>,
    },
    /// A system command, with its opcode and return type.
    System {
        opcode: u16,
        return_type: TokenStream,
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

/// The element type of an array type `[T; N]`.
fn array_element(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Array(array) => Some(&array.elem),
        _ => None,
    }
}

/// The value type of an `Option<T>` type.
fn option_value(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    match (segment.ident == "Option", arguments.args.first()) {
        (true, Some(syn::GenericArgument::Type(value))) if arguments.args.len() == 1 => Some(value),
        _ => None,
    }
}

/// The element type (`None` for bytes) and literal capacity of a
/// `BoundedBytes<N>` or `BoundedArray<T, N>` type.
fn bounded_array(ty: &Type) -> Option<(Option<&Type>, u64)> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    let arguments = arguments.args.iter().collect::<Vec<_>>();
    let (element, capacity) = match (segment.ident.to_string().as_str(), &arguments[..]) {
        ("BoundedBytes", [capacity]) => (None, capacity),
        ("BoundedArray", [syn::GenericArgument::Type(element), capacity]) => {
            (Some(element), capacity)
        }
        _ => return None,
    };
    let syn::GenericArgument::Const(syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Int(capacity),
        ..
    })) = capacity
    else {
        return None;
    };
    if path.qself.is_some() {
        return None;
    }
    Some((element, capacity.base10_parse().ok()?))
}

/// The element type of a `&'a [T]` type, as `Some` to match
/// [`bounded_array`].
fn slice_element(ty: &Type) -> Option<Option<&Type>> {
    slice_lifetime_and_element(ty).map(|(_, element)| Some(element))
}

/// The lifetime and element type of a `&'a [T]` type.
/// The lifetime and element type of `Elements<'a, T>`.
pub(crate) fn elements_lifetime_and_element(ty: &Type) -> Option<(&syn::Lifetime, &Type)> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    let arguments = arguments.args.iter().collect::<Vec<_>>();
    match (segment.ident.to_string().as_str(), &arguments[..]) {
        (
            "Elements",
            [
                syn::GenericArgument::Lifetime(lifetime),
                syn::GenericArgument::Type(element),
            ],
        ) if path.qself.is_none() => Some((lifetime, element)),
        _ => None,
    }
}

pub(crate) fn slice_lifetime_and_element(ty: &Type) -> Option<(&syn::Lifetime, &Type)> {
    let Type::Reference(reference) = ty else {
        return None;
    };
    let Type::Slice(slice) = &*reference.elem else {
        return None;
    };
    if reference.mutability.is_some() {
        return None;
    }
    Some((reference.lifetime.as_ref()?, &slice.elem))
}

fn is_u8(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.qself.is_none() && path.path.is_ident("u8"))
}

fn names_and_types(fields: &Fields) -> (Vec<&Ident>, Vec<&Type>) {
    fields
        .fields
        .iter()
        .map(|field| (&field.name, &field.ty))
        .unzip()
}

/// Assert at compile time that each fixed-width field's type has the
/// catalog's width, and each union's type the catalog's alternatives.
pub(crate) fn width_assertions<'a>(
    cfg: &'a Option<TokenStream>,
    owner: &'a Ident,
    slots: &'a [Slot<'a>],
) -> impl Iterator<Item = TokenStream> + 'a {
    slots.iter().filter_map(move |slot| match slot {
        Slot::Fixed {
            field,
            member,
            width,
            structure,
        } => {
            let ty = &field.ty;
            let width = usize::from(*width);
            let message = format!(
                "{owner}.{}: the catalog encodes {} in {width} bytes",
                field.name, member.name
            );
            let identity =
                structure.map(|(ty, c_name)| struct_identity(cfg, owner, field, ty, c_name));
            Some(quote_spanned! {ty.span()=>
                #cfg
                const _: () = ::core::assert!(
                    <#ty as ::stm32wb_hci::wire::HciWireType>::WIDTH == #width,
                    #message
                );
                #identity
            })
        }
        Slot::Optional {
            field,
            member,
            value,
            width,
        } => {
            let width = usize::from(*width);
            let message = format!(
                "{owner}.{}: the catalog encodes {} in {width} bytes",
                field.name, member.name
            );
            Some(quote_spanned! {value.span()=>
                #cfg
                const _: () = ::core::assert!(
                    <#value as ::stm32wb_hci::wire::HciWireType>::WIDTH == #width,
                    #message
                );
            })
        }
        Slot::Elements {
            field,
            element: ElementType::Typed { ty, c_name, width },
            ..
        } => {
            let width = usize::from(*width);
            let message = format!(
                "{owner}.{}: the catalog encodes each {} in {width} bytes",
                field.name,
                c_name.unwrap_or("element"),
            );
            let identity = c_name.map(|c_name| struct_identity(cfg, owner, field, ty, c_name));
            Some(quote_spanned! {ty.span()=>
                #cfg
                const _: () = ::core::assert!(
                    <#ty as ::stm32wb_hci::wire::HciWireType>::WIDTH == #width,
                    #message
                );
                #identity
            })
        }
        Slot::Union {
            field,
            member,
            variants,
            selector,
        } => {
            let ty = &field.ty;
            let explicit = variants
                .iter()
                .filter_map(|variant| {
                    let width = usize::from(variant.width);
                    variant.tag.map(|tag| quote!((#tag, #width)))
                })
                .collect::<Vec<_>>();
            let default = match variants.iter().find(|variant| variant.tag.is_none()) {
                Some(variant) => {
                    let width = usize::from(variant.width);
                    quote!(::core::option::Option::Some(#width))
                }
                None => quote!(::core::option::Option::None),
            };
            let FieldType::Scalar(scalar) = selector.ty else {
                unreachable!("the catalog validates that selectors are integers")
            };
            let selector_width = usize::from(scalar.width());
            let message = format!(
                "{owner}.{}: the catalog encodes `{member}`, and the type's \
                 HciWireUnion::VARIANTS must list exactly those alternatives",
                field.name
            )
            .replace('{', "{{")
            .replace('}', "}}");
            Some(quote_spanned! {ty.span()=>
                #cfg
                const _: () = ::core::assert!(
                    ::stm32wb_hci::wire::union_matches::<#ty>(
                        &[#(#explicit),*],
                        #default,
                        #selector_width,
                    ),
                    #message
                );
            })
        }
        _ => None,
    })
}

/// Assert at compile time that `ty` stands for the C structure `c_name`.
fn struct_identity(
    cfg: &Option<TokenStream>,
    owner: &Ident,
    field: &InputField,
    ty: &Type,
    c_name: &str,
) -> TokenStream {
    let message = format!(
        "{owner}.{}: the catalog member is a {c_name}; declare it with the type standing for \
         {c_name}",
        field.name
    );
    quote_spanned! {ty.span()=>
        #cfg
        const _: () = ::core::assert!(
            ::stm32wb_hci::wire::stands_for::<#ty>(#c_name),
            #message
        );
    }
}

/// The catalog's ATT bearer members, by position with the last enhanced
/// bearer each takes, for the releases and profiles listing exactly those.
pub(crate) struct BearerGroup {
    positions: Vec<(usize, u16)>,
    cfg: Option<TokenStream>,
    /// The releases, for messages.
    releases: String,
}

/// The bearer positions of one release's members.
pub(crate) fn bearer_positions(members: &[Field], bearers: &[Bearer]) -> Vec<(usize, u16)> {
    bearers
        .iter()
        .map(|bearer| {
            let position = members
                .iter()
                .position(|member| member.name == bearer.member)
                .expect("the catalog validates that bearers are members");
            (position, bearer.last)
        })
        .collect()
}

/// Add a segment's bearer positions to the groups of a declaration.
pub(crate) fn add_bearers<'a>(
    groups: &mut Vec<(Vec<(usize, u16)>, Targets<'a>)>,
    positions: Vec<(usize, u16)>,
    target: (ReleaseRange, &'a [Profile]),
) {
    match groups.iter_mut().find(|(other, _)| *other == positions) {
        Some((_, targets)) => targets.push(target),
        None => groups.push((positions, vec![target])),
    }
}

pub(crate) fn bearer_groups(
    catalog: &Catalog,
    groups: Vec<(Vec<(usize, u16)>, Targets<'_>)>,
) -> Vec<BearerGroup> {
    groups
        .into_iter()
        .map(|(positions, targets)| {
            let mut releases = targets
                .iter()
                .map(|(releases, _)| releases.to_string())
                .collect::<Vec<_>>();
            releases.dedup();
            BearerGroup {
                positions,
                cfg: Some(cfg::targets(catalog, targets)),
                releases: releases.join(", "),
            }
        })
        .collect()
}

/// Assert at compile time that each `u16` member is an [`AttBearer`] with the
/// catalog's range exactly where the catalog lists it as a bearer, in each
/// group of releases.
pub(crate) fn bearer_assertions(
    owner: &Ident,
    slots: &[Slot<'_>],
    members: &[Field],
    groups: &[BearerGroup],
) -> Vec<TokenStream> {
    let mut assertions = Vec::new();
    for group in groups {
        let cfg = group
            .cfg
            .as_ref()
            .map(|predicate| quote!(#[cfg(#predicate)]));
        for slot in slots {
            let Slot::Fixed { field, member, .. } = slot else {
                continue;
            };
            if member.ty != FieldType::Scalar(Scalar::U16) {
                continue;
            }
            let position = members
                .iter()
                .position(|other| ptr::eq(other, *member))
                .expect("the member is one of the members");
            let last = group
                .positions
                .iter()
                .find(|(bearer, _)| *bearer == position)
                .map_or(0, |(_, last)| *last);
            let message = if last == 0 {
                format!(
                    "{owner}.{}: the catalog does not document {} as an ATT bearer in {}; \
                     declare it with another type, such as ConnHandle",
                    field.name, member.name, group.releases
                )
            } else {
                format!(
                    "{owner}.{}: the catalog documents {} as an ATT bearer, enhanced up to \
                     0x{last:04X}, in {}; declare it AttBearer",
                    field.name, member.name, group.releases
                )
            };
            let ty = &field.ty;
            assertions.push(quote_spanned! {ty.span()=>
                #cfg
                const _: () = ::core::assert!(
                    <#ty as ::stm32wb_hci::wire::HciWireType>::LAST_ENHANCED_BEARER == #last,
                    #message
                );
            });
        }
    }
    assertions
}

/// What the catalog documents for one member in one release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Documented {
    /// No values.
    Nothing,
    /// The inclusive ranges of values an STM32WB binary accepts, the
    /// duration of one unit in microseconds for a time member, and the
    /// length of the data at each value documenting one.
    Values(Vec<(i64, i64)>, Option<u32>, Vec<(i64, u16)>),
    /// The union of the flags an STM32WB binary accepts.
    Flags(u64),
    /// Values or flags that cannot be checked, and why.
    Unreadable(String),
}

/// What the catalog documents for each member of one release, by position.
pub(crate) type Documents = Vec<Documented>;

/// What the catalog documents for each of `members`, `domain` giving the
/// documented values of a member by name.
pub(crate) fn documents<'a>(
    members: &[Field],
    profile: Profile,
    domain: impl Fn(&str) -> Option<&'a Domain>,
) -> Documents {
    members
        .iter()
        .map(|member| {
            let Some(domain) = domain(&member.name) else {
                return Documented::Nothing;
            };
            let documented = match domain.kind {
                DomainKind::Values => domain.ranges(profile).and_then(|ranges| {
                    let lengths = domain.lengths(profile)?;
                    Ok(Documented::Values(ranges, domain.unit_us, lengths))
                }),
                DomainKind::Flags => domain.bits(profile).map(Documented::Flags),
            };
            documented.unwrap_or_else(Documented::Unreadable)
        })
        .collect()
}

/// What `documents` gives for each of `profiles` in `release`, with the
/// target giving it: one target for all of them when they agree, which is
/// usual, or one per profile otherwise.
pub(crate) fn profile_documents<T: PartialEq>(
    release: Version,
    profiles: &[Profile],
    documents: impl Fn(Profile) -> T,
) -> Vec<(T, (ReleaseRange, &[Profile]))> {
    let releases = ReleaseRange::single(release);
    let each = profiles
        .iter()
        .map(|profile| documents(*profile))
        .collect::<Vec<_>>();
    if each.windows(2).all(|pair| pair[0] == pair[1]) {
        each.into_iter()
            .take(1)
            .map(|documents| (documents, (releases, profiles)))
            .collect()
    } else {
        each.into_iter()
            .zip(profiles)
            .map(|(documents, profile)| (documents, (releases, slice::from_ref(profile))))
            .collect()
    }
}

/// Add one release's documents to the groups of a declaration.
pub(crate) fn add_documents<'a>(
    groups: &mut Vec<(Documents, Targets<'a>)>,
    documents: Documents,
    target: (ReleaseRange, &'a [Profile]),
) {
    match groups.iter_mut().find(|(other, _)| *other == documents) {
        Some((_, targets)) => targets.push(target),
        None => groups.push((documents, vec![target])),
    }
}

/// Releases documenting the same values, with the predicate selecting them.
pub(crate) struct DocumentedGroup {
    documents: Documents,
    cfg: Option<TokenStream>,
    /// The platform and releases, for messages: `STM32WB in 1.15.0..=1.24.0`.
    releases: String,
}

pub(crate) fn documented_groups(
    catalog: &Catalog,
    groups: Vec<(Documents, Targets<'_>)>,
) -> Vec<DocumentedGroup> {
    let all_profiles = profile_set(groups.iter().flat_map(|(_, targets)| targets));
    groups
        .into_iter()
        .map(|(documents, targets)| {
            let releases = format!(
                "{} in {}",
                catalog.platform.package().replace("Cube", ""),
                profile_runs(catalog, &targets, &all_profiles)
            );
            DocumentedGroup {
                documents,
                cfg: Some(cfg::targets(catalog, targets)),
                releases,
            }
        })
        .collect()
}

/// The profiles `targets` cover, in the catalog's order.
fn profile_set<'t, 'a: 't>(
    targets: impl IntoIterator<Item = &'t (ReleaseRange, &'a [Profile])>,
) -> Vec<Profile> {
    let mut profiles = targets
        .into_iter()
        .flat_map(|(_, profiles)| profiles.iter().copied())
        .collect::<Vec<_>>();
    profiles.sort();
    profiles.dedup();
    profiles
}

/// The releases `targets` cover, as for [`release_runs`], naming the
/// profiles of each run unless it covers every one of `all_profiles`, as in
/// `1.21.0..=1.24.0 on full-extended, full`.
fn profile_runs(catalog: &Catalog, targets: &Targets<'_>, all_profiles: &[Profile]) -> String {
    let mut runs: Vec<(Vec<Profile>, Vec<ReleaseRange>)> = Vec::new();
    for release in catalog.versions() {
        let profiles = profile_set(
            targets
                .iter()
                .filter(|(releases, _)| releases.contains(release)),
        );
        if profiles.is_empty() {
            continue;
        }
        match runs.iter_mut().find(|(other, _)| *other == profiles) {
            Some((_, releases)) => releases.push(ReleaseRange::single(release)),
            None => runs.push((profiles, vec![ReleaseRange::single(release)])),
        }
    }
    runs.into_iter()
        .map(|(profiles, releases)| {
            let releases = release_runs(catalog, releases.into_iter());
            if profiles == all_profiles {
                releases
            } else {
                let names = profiles.iter().map(|profile| profile.name());
                format!("{releases} on {}", names.collect::<Vec<_>>().join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The releases `ranges` cover, as consecutive runs such as
/// `1.15.0..=1.16.0, 1.18.0`.
pub(crate) fn release_runs(
    catalog: &Catalog,
    ranges: impl Iterator<Item = ReleaseRange>,
) -> String {
    let ranges = ranges.collect::<Vec<_>>();
    let mut runs: Vec<ReleaseRange> = Vec::new();
    let mut previous: Option<Version> = None;
    for release in catalog.versions() {
        if !ranges.iter().any(|range| range.contains(release)) {
            previous = None;
            continue;
        }
        match (runs.last_mut(), previous) {
            (Some(run), Some(previous)) if run.last == previous => run.last = release,
            _ => runs.push(ReleaseRange::single(release)),
        }
        previous = Some(release);
    }
    runs.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether `ty` is a primitive integer, or an array of them such as the
/// bytes of a 24-bit member, which stands for no fixed values.
fn is_integer(ty: &Type) -> bool {
    match ty {
        Type::Array(array) => is_integer(&array.elem),
        Type::Path(path) => {
            path.qself.is_none()
                && path.path.get_ident().is_some_and(|ident| {
                    ["u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64"]
                        .iter()
                        .any(|integer| ident == integer)
                })
        }
        _ => false,
    }
}

/// Assert at compile time that each value or flag a declared type stands for
/// is one the catalog documents for its member, in each group of releases,
/// and, if the members are `decoded`, that the type keeps the values it does
/// not stand for.
pub(crate) fn value_assertions(
    owner: &Ident,
    slots: &[Slot<'_>],
    members: &[Field],
    groups: &[DocumentedGroup],
    side: Side,
    decoded: bool,
) -> Vec<TokenStream> {
    let mut assertions = Vec::new();
    for slot in slots {
        let (field, member, ty) = match slot {
            Slot::Fixed { field, member, .. } => (*field, *member, &field.ty),
            Slot::Optional {
                field,
                member,
                value,
                ..
            } => (*field, *member, *value),
            _ => continue,
        };
        if let Some(omission) = field.omitted.first()
            && (decoded || is_integer(ty))
        {
            let message = if decoded {
                "only encoded parameters omit values; a decoded one keeps them in `OrUnknown<T>`"
            } else {
                "an integer stands for every value; there is nothing to omit"
            };
            assertions.push(quote_spanned! {omission.span=> ::core::compile_error!(#message);});
            continue;
        }
        if is_integer(ty) {
            continue;
        }
        let position = members
            .iter()
            .position(|other| ptr::eq(other, member))
            .expect("the member is one of the members");
        for omission in &field.omitted {
            let documented = groups.iter().any(|group| match &group.documents[position] {
                Documented::Values(ranges, _, _) => ranges
                    .iter()
                    .any(|(first, last)| (*first..=*last).contains(&omission.value)),
                Documented::Flags(bits) => {
                    omission.value > 0 && *bits & omission.value as u64 == omission.value as u64
                }
                _ => false,
            });
            if !documented {
                let message = format!(
                    "{owner}.{}: the catalog documents {:#x} for {} in no release; remove the omission",
                    field.name, omission.value, member.name
                );
                assertions.push(quote_spanned! {omission.span=> ::core::compile_error!(#message);});
            }
        }
        for group in groups {
            let cfg = group
                .cfg
                .as_ref()
                .map(|predicate| quote!(#[cfg(#predicate)]));
            if decoded {
                let message = format!(
                    "{owner}.{}: {} may hold values the catalog does not document for {} on {}; declare it as `OrUnknown<T>`, which keeps them, or as an integer",
                    field.name,
                    side.a_what(),
                    member.name,
                    group.releases
                );
                assertions.push(quote_spanned! {ty.span()=>
                    #cfg
                    const _: () = ::core::assert!(
                        ::stm32wb_hci::wire::decodes_any::<#ty>(),
                        #message
                    );
                });
            }
            if let Documented::Values(_, _, lengths) = &group.documents[position] {
                let pairs = lengths
                    .iter()
                    .map(|(value, length)| quote!((#value, #length)));
                let listed = match lengths.as_slice() {
                    [] => "no lengths".to_owned(),
                    lengths => {
                        let lengths = lengths
                            .iter()
                            .map(|(value, length)| {
                                let unit = if *length == 1 { "byte" } else { "bytes" };
                                format!("{length} {unit} at {value}")
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("the lengths {lengths}")
                    }
                };
                let message = format!(
                    "{owner}.{}: the catalog documents {listed} for {} on {}; each length the declared type gives must be one of them",
                    field.name, member.name, group.releases
                );
                assertions.push(quote_spanned! {ty.span()=>
                    #cfg
                    const _: () = ::core::assert!(
                        ::stm32wb_hci::wire::lengths_documented::<#ty>(&[#(#pairs),*]),
                        #message
                    );
                });
            }
            if let Documented::Values(_, unit, _) = &group.documents[position] {
                let (documented, message) = match unit {
                    Some(unit) => (
                        quote!(::core::option::Option::Some(#unit)),
                        format!(
                            "{owner}.{}: the catalog documents {} in units of {unit} µs on {}; the declared type must count in them",
                            field.name, member.name, group.releases
                        ),
                    ),
                    None => (
                        quote!(::core::option::Option::None),
                        format!(
                            "{owner}.{}: the catalog documents {} in no unit of time on {}; the declared type must not count time",
                            field.name, member.name, group.releases
                        ),
                    ),
                };
                assertions.push(quote_spanned! {ty.span()=>
                    #cfg
                    const _: () = ::core::assert!(
                        ::stm32wb_hci::wire::unit_documented::<#ty>(#documented),
                        #message
                    );
                });
            }
            if !decoded {
                assertions.extend(reverse_assertion(owner, field, member, ty, group, position));
            }
            let (check, message) = match &group.documents[position] {
                Documented::Values(ranges, _, _) => {
                    let pairs = ranges.iter().map(|(first, last)| quote!((#first, #last)));
                    let listed = ranges
                        .iter()
                        .map(|(first, last)| {
                            if first == last {
                                first.to_string()
                            } else {
                                format!("{first}..={last}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    (
                        quote!(::stm32wb_hci::wire::values_documented::<#ty>(&[#(#pairs),*])),
                        format!(
                            "{owner}.{}: the catalog documents {} as one of {listed} on {}; every value of the declared type must be one of them",
                            field.name, member.name, group.releases
                        ),
                    )
                }
                Documented::Flags(bits) => {
                    let listed = (0..u64::BITS)
                        .map(|bit| 1u64 << bit)
                        .filter(|flag| bits & flag != 0)
                        .map(|flag| format!("{flag:#x}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    (
                        quote!(::stm32wb_hci::wire::flags_documented::<#ty>(#bits)),
                        format!(
                            "{owner}.{}: the catalog documents {} as the flags {listed} on {}; every flag of the declared type must be one of them",
                            field.name, member.name, group.releases
                        ),
                    )
                }
                Documented::Nothing => (
                    quote!(::stm32wb_hci::wire::is_opaque::<#ty>()),
                    format!(
                        "{owner}.{}: the catalog documents no values for {} on {}; declare it as an integer",
                        field.name, member.name, group.releases
                    ),
                ),
                Documented::Unreadable(reason) => (
                    quote!(::stm32wb_hci::wire::is_opaque::<#ty>()),
                    format!(
                        "{owner}.{}: the catalog's values for {} on {} cannot be checked: {reason}; declare it as an integer",
                        field.name, member.name, group.releases
                    ),
                ),
            };
            let message = message.replace('{', "{{").replace('}', "}}");
            assertions.push(quote_spanned! {ty.span()=>
                #cfg
                const _: () = ::core::assert!(
                    #check,
                    #message
                );
            });
        }
    }
    assertions
}

/// Assert at compile time that the type of an encoded `field` stands for
/// each value or flag the catalog documents for its member in `group`, other
/// than those the field omits, so that no documented value is impossible to
/// send.
fn reverse_assertion(
    owner: &Ident,
    field: &InputField,
    member: &Field,
    ty: &Type,
    group: &DocumentedGroup,
    position: usize,
) -> Option<TokenStream> {
    let cfg = group
        .cfg
        .as_ref()
        .map(|predicate| quote!(#[cfg(#predicate)]));
    let omitted = field.omitted.iter().map(|omission| omission.value);
    let (check, listed) = match &group.documents[position] {
        Documented::Values(ranges, _, _) => {
            let ranges = omitted.fold(ranges.clone(), |ranges, value| without(&ranges, value));
            let pairs = ranges.iter().map(|(first, last)| quote!((#first, #last)));
            let listed = ranges
                .iter()
                .map(|(first, last)| {
                    if first == last {
                        first.to_string()
                    } else {
                        format!("{first}..={last}")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            (
                quote!(::stm32wb_hci::wire::documented_values_declared::<#ty>(&[#(#pairs),*])),
                format!("one of {listed}"),
            )
        }
        Documented::Flags(bits) => {
            let bits = omitted.fold(*bits, |bits, value| bits & !(value as u64));
            let listed = (0..u64::BITS)
                .map(|bit| 1u64 << bit)
                .filter(|flag| bits & flag != 0)
                .map(|flag| format!("{flag:#x}"))
                .collect::<Vec<_>>()
                .join(", ");
            (
                quote!(::stm32wb_hci::wire::documented_flags_declared::<#ty>(#bits)),
                format!("the flags {listed}"),
            )
        }
        Documented::Nothing | Documented::Unreadable(_) => return None,
    };
    let message = format!(
        "{owner}.{}: the catalog documents {} as {listed} on {}; the declared type must stand for each of them, or the field must omit one with #[wire(omit(<value>, \"<reason>\"))]",
        field.name, member.name, group.releases
    )
    .replace('{', "{{")
    .replace('}', "}}");
    Some(quote_spanned! {ty.span()=>
        #cfg
        const _: () = ::core::assert!(#check, #message);
    })
}

/// `ranges` without `value`, splitting the range holding it.
fn without(ranges: &[(i64, i64)], value: i64) -> Vec<(i64, i64)> {
    ranges
        .iter()
        .flat_map(|&(first, last)| {
            if (first..=last).contains(&value) {
                [(first, value - 1), (value + 1, last)]
                    .into_iter()
                    .filter(|(first, last)| first <= last)
                    .collect::<Vec<_>>()
            } else {
                vec![(first, last)]
            }
        })
        .collect()
}

/// The facts a declaration is generated from, identical on the wire in every
/// release and profile the command exists on. Member names are the latest
/// release's.
struct Facts<'a> {
    opcode: u16,
    completion: Completion,
    params: &'a [Field],
    structs: &'a Structs,
    /// Every return parameter, including the leading status.
    returns: &'a [Field],
    return_structs: &'a Structs,
}

impl Facts<'_> {
    /// Whether both encode the same bytes, whatever their members are named.
    fn same_wire(&self, other: &Facts<'_>) -> bool {
        self.opcode == other.opcode
            && self.completion == other.completion
            && self.structs == other.structs
            && self.return_structs == other.return_structs
            && same_layout(self.params, other.params)
            && same_layout(self.returns, other.returns)
    }
}

/// Whether two member lists have the same types in the same order, with
/// counts and selectors referring to the same positions.
pub(crate) fn same_layout(left: &[Field], right: &[Field]) -> bool {
    /// A member's type with the members it refers to replaced by their positions.
    fn shape(members: &[Field], member: &Field) -> FieldType {
        let position = |name: &str| {
            members
                .iter()
                .position(|other| other.name == name)
                .expect("the catalog validates that referenced members exist")
                .to_string()
        };
        match &member.ty {
            FieldType::Counted {
                element,
                count,
                capacity,
            } => FieldType::Counted {
                element: element.clone(),
                count: position(count),
                capacity: *capacity,
            },
            FieldType::Union { selector, variants } => FieldType::Union {
                selector: position(selector),
                variants: variants.clone(),
            },
            ty => ty.clone(),
        }
    }
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(l, r)| shape(left, l) == shape(right, r))
}

/// The declaration for the releases in which the same fields exist.
struct Command<'a> {
    /// The declaration without the fields its releases lack.
    input: Input,
    facts: Facts<'a>,
    /// Every name each parameter had, by position, latest first.
    param_names: Vec<Vec<&'a str>>,
    /// Every name each return parameter had, by position, latest first.
    return_names: Vec<Vec<&'a str>>,
    /// The span of the releases, for messages.
    releases: ReleaseRange,
    cfg: Option<TokenStream>,
    /// The parameters addressing ATT bearers.
    bearers: Vec<BearerGroup>,
    /// What the catalog documents for each parameter, by group of releases.
    documented: Vec<DocumentedGroup>,
    /// What the catalog documents for each return parameter after the
    /// status, by group of releases.
    return_documented: Vec<DocumentedGroup>,
}

/// Releases and the profiles supporting a command in them.
pub(crate) type Targets<'a> = Vec<(ReleaseRange, &'a [Profile])>;

/// Add the names of `members` to the names each position had so far.
pub(crate) fn record_names<'a>(names: &mut Vec<Vec<&'a str>>, members: &'a [Field]) {
    names.resize_with(members.len(), Vec::new);
    for (names, member) in names.iter_mut().zip(members) {
        if !names.contains(&member.name.as_str()) {
            names.insert(0, &member.name);
        }
    }
}

/// Add the names the members of `other`, another release's layout, had at
/// the positions where every member up to them has the same layout as in
/// `members`: a member renamed in a release with other changes is still
/// recognized, but one an insertion moved is not mistaken for another.
pub(crate) fn record_history_names<'a>(
    names: &mut [Vec<&'a str>],
    members: &[Field],
    other: &'a [Field],
) {
    for position in 0..names.len().min(members.len()).min(other.len()) {
        if !same_layout(&members[..=position], &other[..=position]) {
            break;
        }
        let name = other[position].name.as_str();
        if !names[position].contains(&name) {
            names[position].push(name);
        }
    }
}

/// The declared fields existing throughout `releases` of `platform`.
pub(crate) fn fields_in(fields: &Fields, platform: Platform, releases: ReleaseRange) -> Fields {
    Fields {
        name: fields.name.clone(),
        fields: fields
            .fields
            .iter()
            .filter(|field| field.exists_in(platform, releases))
            .cloned()
            .collect(),
    }
}

impl<'a> Command<'a> {
    /// One declaration per set of fields that exist together, each for the
    /// releases and profiles having exactly those fields.
    fn resolve(bundled: &'a Bundled, input: &Input, channel: Channel) -> syn::Result<Vec<Self>> {
        let c_name = input.c_name.to_string();
        let platform = bundled.catalog.platform;
        let error = |message: String| syn::Error::new(input.c_name.span(), message);
        let segments = bundled
            .command_segments(&c_name)
            .map_err(|failure| error(failure.to_string()))?;

        let fields = || {
            input
                .params
                .fields
                .iter()
                .chain(input.returns.iter().flat_map(|returns| &returns.fields))
        };
        let ranges = segments
            .iter()
            .map(|segment| segment.releases)
            .collect::<Vec<_>>();
        check_bounds(bundled, &c_name, fields(), &ranges)?;

        // Every release's layouts, for the names renamed members had.
        let mut history: Vec<(&'a [Field], &'a [Field])> = Vec::new();
        // Each variant with the fields it declares, the targets it covers,
        // and its bearer members.
        #[allow(clippy::type_complexity)]
        let mut variants: Vec<(
            Vec<bool>,
            Self,
            Targets<'a>,
            Vec<(Vec<(usize, u16)>, Targets<'a>)>,
            Vec<(Documents, Targets<'a>)>,
            Vec<(Documents, Targets<'a>)>,
        )> = Vec::new();
        for segment in &segments {
            let active = &segment.entry;
            let releases = segment.releases;
            if active.command.scope != channel.scope() {
                return Err(error(format!("{c_name} is not {}", channel.describe())));
            }
            if let Some(exclusion) = active.excluded {
                return Err(error(format!(
                    "{c_name} is excluded in {releases}: {}",
                    exclusion.reason
                )));
            }
            let params = active.params.fields.map_err(|reason| {
                error(format!(
                    "{c_name} has no derivable parameter layout in {releases}: {reason}"
                ))
            })?;
            let (returns, return_structs) = match &active.returns {
                Some(returns) => (
                    returns.fields.map_err(|reason| {
                        error(format!(
                            "{c_name} has no derivable return layout in {releases}: {reason}"
                        ))
                    })?,
                    returns.structs,
                ),
                None => (&[][..], active.params.structs),
            };
            history.push((params, returns));
            let current = Facts {
                opcode: active.command.opcode,
                completion: active.definition.completion,
                params,
                structs: active.params.structs,
                returns,
                return_structs,
            };

            let key = fields()
                .map(|field| field.exists_in(platform, releases))
                .collect::<Vec<_>>();
            let bearers = bearer_positions(params, &active.definition.bearers);
            let after_status = returns.get(1..).unwrap_or_default();
            let documents = bundled
                .catalog
                .versions()
                .filter(|release| releases.contains(*release))
                .flat_map(|release| {
                    profile_documents(release, segment.profiles, |profile| {
                        (
                            documents(params, profile, |member| {
                                active.command.domain(member, false, release)
                            }),
                            documents(after_status, profile, |member| {
                                active.command.domain(member, true, release)
                            }),
                        )
                    })
                })
                .collect::<Vec<_>>();
            let Some((_, variant, targets, groups, documented, return_documented)) =
                variants.iter_mut().find(|(other, ..)| *other == key)
            else {
                // A release without any of the declared return fields, which
                // are all added later, returns only a status.
                let declared_returns = input
                    .returns
                    .as_ref()
                    .map(|returns| fields_in(returns, platform, releases))
                    .filter(|returns| {
                        !returns.fields.is_empty()
                            || input
                                .returns
                                .as_ref()
                                .is_some_and(|declared| declared.fields.is_empty())
                    });
                let mut variant = Self {
                    input: Input {
                        attrs: input.attrs.clone(),
                        c_name: input.c_name.clone(),
                        params: fields_in(&input.params, platform, releases),
                        returns: declared_returns,
                    },
                    facts: current,
                    param_names: Vec::new(),
                    return_names: Vec::new(),
                    releases,
                    cfg: None,
                    bearers: Vec::new(),
                    documented: Vec::new(),
                    return_documented: Vec::new(),
                };
                record_names(&mut variant.param_names, params);
                record_names(&mut variant.return_names, returns);
                let target = (releases, segment.profiles);
                let mut documented = Vec::new();
                let mut return_documented = Vec::new();
                for ((documents, return_documents), target) in documents {
                    add_documents(&mut documented, documents, target);
                    add_documents(&mut return_documented, return_documents, target);
                }
                variants.push((
                    key,
                    variant,
                    vec![target],
                    vec![(bearers, vec![target])],
                    documented,
                    return_documented,
                ));
                continue;
            };
            if !variant.facts.same_wire(&current) {
                let (since, before) = bound_keys(platform);
                return Err(error(format!(
                    "{c_name} changes its opcode, completion, or layout in {releases}; if it \
                     adds or removes members there, declare them with \
                     #[wire({since} = \"{0}\")] or #[wire({before} = \"{0}\")]",
                    releases.first
                )));
            }
            record_names(&mut variant.param_names, current.params);
            record_names(&mut variant.return_names, current.returns);
            variant.facts = current;
            variant.releases.first = variant.releases.first.min(releases.first);
            variant.releases.last = variant.releases.last.max(releases.last);
            targets.push((releases, segment.profiles));
            add_bearers(groups, bearers, (releases, segment.profiles));
            for ((documents, return_documents), target) in documents {
                add_documents(documented, documents, target);
                add_documents(return_documented, return_documents, target);
            }
        }

        Ok(variants
            .into_iter()
            .map(
                |(_, mut variant, targets, groups, documented, return_documented)| {
                    for (params, returns) in &history {
                        record_history_names(
                            &mut variant.param_names,
                            variant.facts.params,
                            params,
                        );
                        record_history_names(
                            &mut variant.return_names,
                            variant.facts.returns,
                            returns,
                        );
                    }
                    variant.cfg = Some(cfg::targets(&bundled.catalog, targets));
                    variant.bearers = bearer_groups(&bundled.catalog, groups);
                    variant.documented = documented_groups(&bundled.catalog, documented);
                    variant.return_documented =
                        documented_groups(&bundled.catalog, return_documented);
                    variant
                },
            )
            .collect())
    }
}

/// Check the `since` and `before` bounds of `fields` against the releases
/// an entry exists in, one range per segment of its history.
pub(crate) fn check_bounds<'f>(
    bundled: &Bundled,
    c_name: &str,
    fields: impl Iterator<Item = &'f InputField>,
    ranges: &[ReleaseRange],
) -> syn::Result<()> {
    let platform = bundled.catalog.platform;
    let (since_key, before_key) = bound_keys(platform);
    for field in fields {
        let Bounds { since, before } = field.bounds(platform);
        if let (Some((since, _)), Some((before, span))) = (since, before)
            && before <= since
        {
            return Err(syn::Error::new(
                span,
                format!("`{}` must start before it ends", field.name),
            ));
        }
        if !field.is_on(platform) {
            continue;
        }
        let bounds = [(since, "start in"), (before, "end before")];
        for (release, span, verb) in bounds
            .into_iter()
            .filter_map(|(bound, verb)| bound.map(|(release, span)| (release, span, verb)))
        {
            if !bundled.catalog.versions().any(|known| known == release) {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "{release} is not a release the {} catalog describes",
                        platform.package()
                    ),
                ));
            }
            if let Some(range) = ranges
                .iter()
                .find(|range| range.first < release && release <= range.last)
            {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "{c_name} has one layout throughout {range}; `{}` cannot {verb} {release}",
                        field.name
                    ),
                ));
            }
        }
        let Some((_, span)) = since.or(before) else {
            continue;
        };
        match ranges
            .iter()
            .filter(|range| field.exists_in(platform, **range))
            .count()
        {
            0 => {
                return Err(syn::Error::new(
                    span,
                    format!("`{}` exists in no release of {c_name}", field.name),
                ));
            }
            count if count == ranges.len() => {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "`{}` exists in every release of {c_name}; remove `{since_key}` and \
                         `{before_key}`",
                        field.name
                    ),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Which side of the command a layout describes.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Side {
    Params,
    Returns,
    /// The fields of a C structure.
    Struct,
    /// The parameters of an event, decoded in place.
    Event,
}

impl Side {
    fn what(self) -> &'static str {
        match self {
            Side::Params => "parameter",
            Side::Returns => "return parameter",
            Side::Struct => "field",
            Side::Event => "event parameter",
        }
    }

    /// What a member of the layout is, with its indefinite article.
    fn a_what(self) -> &'static str {
        match self {
            Side::Params => "a parameter",
            Side::Returns => "a return parameter",
            Side::Struct => "a field",
            Side::Event => "an event parameter",
        }
    }
}

/// How one catalog member is encoded, in catalog order.
pub(crate) enum Slot<'a> {
    /// A declared fixed-width field.
    Fixed {
        field: &'a InputField,
        member: &'a Field,
        width: u16,
        /// The declared type standing for the C structure the member is, or
        /// is an array of.
        structure: Option<(&'a Type, &'a str)>,
    },
    /// The element count of a variable-length field, derived from its length
    /// rather than declared.
    Count {
        counted: &'a InputField,
        scalar: Scalar,
    },
    /// A declared variable-length field.
    Elements {
        field: &'a InputField,
        capacity: u16,
        element: ElementType<'a>,
    },
    /// The selector of a union, derived from the alternative of the union's
    /// value rather than declared.
    Selector {
        union: &'a InputField,
        scalar: Scalar,
    },
    /// A declared union, whose type's alternatives must be the catalog's.
    Union {
        field: &'a InputField,
        member: &'a Field,
        variants: &'a [UnionVariant],
        selector: &'a Field,
    },
    /// A declared `Option<T>` of an optional member, written only if `Some`.
    Optional {
        field: &'a InputField,
        member: &'a Field,
        value: &'a Type,
        width: u16,
    },
}

/// The elements of a variable-length field.
#[derive(Clone, Copy)]
pub(crate) enum ElementType<'a> {
    Byte,
    /// A C structure, named `c_name`, or an integer wider than a byte, with
    /// the declared type standing for it.
    Typed {
        ty: &'a Type,
        c_name: Option<&'a str>,
        width: u16,
    },
}

impl ElementType<'_> {
    fn width(self) -> u16 {
        match self {
            ElementType::Byte => 1,
            ElementType::Typed { width, .. } => width,
        }
    }
}

/// The member another member is derived from: the variable-length field a
/// count counts, or the union a selector selects.
fn dependent<'a>(members: &'a [Field], name: &str) -> Option<&'a Field> {
    members.iter().find(|other| match &other.ty {
        FieldType::Counted { count, .. } => count == name,
        FieldType::Union { selector, .. } => selector == name,
        _ => false,
    })
}

/// Match declared fields to catalog members in order and decide how each
/// member is encoded. Members counting a variable-length field or selecting
/// a union's alternative are derived from that field and not declared.
pub(crate) fn plan<'a>(
    c_name: &Ident,
    declared: &'a Fields,
    members: &'a [Field],
    names: &[Vec<&str>],
    structs: &Structs,
    side: Side,
) -> syn::Result<Vec<Slot<'a>>> {
    let what = side.what();
    // Whether `field` declares `member` under any name it had.
    let declares = |field: &InputField, member: &Field| {
        let position = members
            .iter()
            .position(|other| ptr::eq(other, member))
            .expect("the member is one of the members");
        names[position].iter().any(|name| field.matches(name))
    };
    let visible = members
        .iter()
        .filter(|member| dependent(members, &member.name).is_none())
        .collect::<Vec<_>>();

    for field in &declared.fields {
        let Some((derived, dependent)) = members.iter().find_map(|member| {
            dependent(members, &member.name)
                .filter(|_| declares(field, member))
                .map(|dependent| (member, dependent))
        }) else {
            continue;
        };
        let source = match dependent.ty {
            FieldType::Union { .. } => "alternative",
            _ => "length",
        };
        return Err(syn::Error::new(
            field.name.span(),
            format!(
                "{c_name} writes {} from the {source} of {}; remove `{}`",
                derived.name, dependent.name, field.name
            ),
        ));
    }
    for (index, member) in visible.iter().enumerate() {
        let Some(field) = declared.fields.get(index) else {
            let missing = visible[index..]
                .iter()
                .map(|member| snake_case(&member.name))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(syn::Error::new(
                declared.name.span(),
                format!(
                    "{} is missing {what}s of {c_name}: {missing}",
                    declared.name
                ),
            ));
        };
        if !declares(field, member) {
            let expected = snake_case(&member.name);
            return Err(syn::Error::new(
                field.name.span(),
                format!(
                    "{what} {} of {c_name} is `{}` in the catalog; name this field \
                     `{expected}` or add #[wire(name = \"{}\")]",
                    index + 1,
                    member.name,
                    member.name
                ),
            ));
        }
    }
    if let Some(extra) = declared.fields.get(visible.len()) {
        return Err(syn::Error::new(
            extra.name.span(),
            format!(
                "{c_name} has {} {what}s to declare; `{}` is not one of them",
                visible.len(),
                extra.name
            ),
        ));
    }

    let field_of = |member: &Field| {
        visible
            .iter()
            .position(|visible| visible.name == member.name)
            .map(|index| &declared.fields[index])
    };
    members
        .iter()
        .map(|member| {
            let Some(field) = field_of(member) else {
                let dependent =
                    dependent(members, &member.name).expect("hidden members are derived");
                let field = field_of(dependent).expect("derived members serve declared fields");
                let FieldType::Scalar(scalar) = member.ty else {
                    unreachable!("the catalog validates that counts and selectors are integers")
                };
                return Ok(match dependent.ty {
                    FieldType::Union { .. } => Slot::Selector {
                        union: field,
                        scalar,
                    },
                    _ => Slot::Count {
                        counted: field,
                        scalar,
                    },
                });
            };
            let unsupported = |kind: &str| {
                Err(syn::Error::new(
                    field.name.span(),
                    format!("`{member}` is {kind}; such {what}s are not supported yet"),
                ))
            };
            let width = match &member.ty {
                FieldType::Scalar(scalar) => Ok(scalar.width()),
                FieldType::Struct(name) => struct_width(name, structs),
                FieldType::Array { element, len } => {
                    element_width(element, structs).map(|width| width * len)
                }
                FieldType::Counted { .. } if side == Side::Struct => {
                    return unsupported("a variable-length array");
                }
                FieldType::Counted {
                    element,
                    count,
                    capacity,
                } => {
                    let (count_index, count_width) = members
                        .iter()
                        .enumerate()
                        .find(|(_, other)| other.name == *count)
                        .map(|(index, other)| match other.ty {
                            FieldType::Scalar(scalar) => (index, scalar.width()),
                            _ => unreachable!("the catalog validates that counts are integers"),
                        })
                        .expect("the catalog validates that counts exist");
                    if u64::from(*capacity) >= 1 << (8 * u32::from(count_width)) {
                        return Err(syn::Error::new(
                            field.name.span(),
                            format!("`{member}` has a capacity its {count} cannot express"),
                        ));
                    }
                    // The type standing for each element that is not a byte.
                    let standing_for = match element {
                        Element::Struct(c_name) => Some(format!("the type standing for {c_name}")),
                        Element::Scalar(Scalar::U8) => None,
                        Element::Scalar(scalar) => Some(format!("a {}-byte type", scalar.width())),
                    };
                    let what_holds = match element {
                        Element::Struct(c_name) => format!("{capacity} {c_name}"),
                        Element::Scalar(Scalar::U8) => format!("{capacity} bytes"),
                        Element::Scalar(scalar) => format!("{capacity} {}", scalar.name()),
                    };
                    let member_index = members
                        .iter()
                        .position(|other| ptr::eq(other, member))
                        .expect("the member is one of the members");
                    if side != Side::Params && count_index > member_index {
                        return unsupported("counted by a later member");
                    }
                    let (declared_element, expected) = match (side, &standing_for) {
                        (Side::Params, Some(standing_for)) => (
                            slice_element(&field.ty),
                            format!("&'a [T]` with T {standing_for}"),
                        ),
                        (Side::Params, None) => (slice_element(&field.ty), "&'a [u8]`".to_owned()),
                        (Side::Event, Some(standing_for)) => (
                            elements_lifetime_and_element(&field.ty)
                                .map(|(_, element)| Some(element)),
                            format!("Elements<'a, T>` with T {standing_for}"),
                        ),
                        (Side::Event, None) => (slice_element(&field.ty), "&'a [u8]`".to_owned()),
                        (Side::Returns | Side::Struct, standing_for) => (
                            bounded_array(&field.ty)
                                .filter(|(_, declared)| *declared == u64::from(*capacity))
                                .map(|(element, _)| element),
                            match standing_for {
                                Some(standing_for) => {
                                    format!("BoundedArray<T, {capacity}>` with T {standing_for}")
                                }
                                None => format!("BoundedBytes<{capacity}>`"),
                            },
                        ),
                    };
                    let element = match (element, declared_element) {
                        (Element::Scalar(Scalar::U8), Some(None)) => Some(ElementType::Byte),
                        (Element::Scalar(Scalar::U8), Some(Some(ty))) if is_u8(ty) => {
                            Some(ElementType::Byte)
                        }
                        (Element::Scalar(scalar), Some(Some(ty))) if *scalar != Scalar::U8 => {
                            Some(ElementType::Typed {
                                ty,
                                c_name: None,
                                width: scalar.width(),
                            })
                        }
                        (Element::Struct(c_name), Some(Some(ty))) => Some(ElementType::Typed {
                            ty,
                            c_name: Some(c_name),
                            width: struct_width(c_name, structs).map_err(|error| {
                                syn::Error::new(field.name.span(), error.to_string())
                            })?,
                        }),
                        _ => None,
                    };
                    let Some(element) = element else {
                        return Err(syn::Error::new(
                            field.ty.span(),
                            format!(
                                "`{member}` holds up to {what_holds}; declare it as `{expected}"
                            ),
                        ));
                    };
                    return Ok(Slot::Elements {
                        field,
                        capacity: *capacity,
                        element,
                    });
                }
                FieldType::Union { .. } if side != Side::Params => {
                    return unsupported("a union");
                }
                FieldType::Optional(_) if side != Side::Params => {
                    return unsupported("optional");
                }
                FieldType::Optional(scalar) => {
                    let Some(value) = option_value(&field.ty) else {
                        return Err(syn::Error::new(
                            field.ty.span(),
                            format!("`{member}` may be omitted; declare it as `Option<T>`"),
                        ));
                    };
                    return Ok(Slot::Optional {
                        field,
                        member,
                        value,
                        width: scalar.width(),
                    });
                }
                FieldType::Union { selector, variants } => {
                    return Ok(Slot::Union {
                        field,
                        member,
                        variants,
                        selector: members
                            .iter()
                            .find(|other| other.name == *selector)
                            .expect("the catalog validates that selectors exist"),
                    });
                }
            };
            width
                .map_err(|error| syn::Error::new(field.name.span(), error.to_string()))
                .and_then(|width| {
                    let structure = match &member.ty {
                        FieldType::Struct(c_name) => Some((&field.ty, c_name.as_str())),
                        FieldType::Array {
                            element: Element::Struct(c_name),
                            ..
                        } => Some((
                            array_element(&field.ty).ok_or_else(|| {
                                syn::Error::new(
                                    field.ty.span(),
                                    format!(
                                        "`{member}` is an array of {c_name}; declare it as `[T; N]`"
                                    ),
                                )
                            })?,
                            c_name.as_str(),
                        )),
                        _ => None,
                    };
                    Ok(Slot::Fixed {
                        field,
                        member,
                        width,
                        structure,
                    })
                })
        })
        .collect()
}

/// The Rust spelling of a catalog member: `Radio_Activity_Mask` and
/// `RadioActivityMask` both become `radio_activity_mask`.
pub(crate) fn snake_case(member: &str) -> String {
    let mut name = String::with_capacity(member.len() + 4);
    let mut previous: Option<char> = None;
    for character in member.chars() {
        if character.is_ascii_uppercase()
            && previous
                .is_some_and(|previous| previous.is_ascii_lowercase() || previous.is_ascii_digit())
        {
            name.push('_');
        }
        name.push(character.to_ascii_lowercase());
        previous = Some(character);
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The STM32WB catalog alone, which these tests exercise.
    fn wb() -> [&'static Bundled; 1] {
        [stm32wb_catalog::bundled(stm32wb_catalog::Platform::Stm32wb).unwrap()]
    }

    fn expand_str(source: &str) -> Result<String, String> {
        let input = syn::parse_str::<Input>(source).map_err(|error| error.to_string())?;
        expand_in(&wb(), input, Channel::Vendor)
            .map(|tokens| tokens.to_string())
            .map_err(|error| error.to_string())
    }

    fn expand_err(source: &str) -> String {
        expand_str(source).expect_err(source)
    }

    #[test]
    fn member_names_become_snake_case() {
        assert_eq!(snake_case("Radio_Activity_Mask"), "radio_activity_mask");
        assert_eq!(snake_case("Freq_offset"), "freq_offset");
        assert_eq!(snake_case("PA_Level"), "pa_level");
        assert_eq!(snake_case("StartAddress"), "start_address");
        assert_eq!(snake_case("RSSI"), "rssi");
        assert_eq!(snake_case("reg_val"), "reg_val");
    }

    #[test]
    fn commands_expand_to_bt_hci_declarations() {
        let tokens = expand_str(
            "/// Set the mask.
             aci_hal_set_radio_activity_mask => HalSetRadioActivityMask {
                 radio_activity_mask: u16,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("Opcode :: new (:: bt_hci :: cmd :: OpcodeGroup :: VENDOR_SPECIFIC , 24u16)"),
            "{tokens}"
        );
        assert!(tokens.contains("HalSetRadioActivityMaskParams"), "{tokens}");
        assert!(tokens.contains("type Return = () ;"), "{tokens}");
        assert!(tokens.contains("WIDTH == 2usize"), "{tokens}");
        assert!(
            tokens.matches("# [cfg (").count()
                == tokens.matches("# [cfg (feature = \"_stm32wb\")]").count(),
            "available on every STM32WB target: {tokens}"
        );
        assert!(tokens.contains("pub radio_activity_mask : u16"), "{tokens}");
        assert!(
            tokens.contains("From < HalSetRadioActivityMaskParams > for HalSetRadioActivityMask"),
            "{tokens}"
        );
        assert!(
            tokens.contains("pub fn new (radio_activity_mask : u16)"),
            "{tokens}"
        );

        let tokens = expand_str("aci_hal_tone_stop => HalToneStop {}").unwrap();
        assert!(tokens.contains("Params = ()"), "{tokens}");
    }

    #[test]
    fn availability_becomes_cfg() {
        let tokens = expand_str("aci_hal_stack_reset => HalStackReset {}").unwrap();
        assert!(tokens.contains("feature = \"fw_1_22_1\""), "{tokens}");
        assert!(!tokens.contains("fw_1_23_0"), "{tokens}");

        let tokens =
            expand_str("aci_hal_set_event_mask => HalSetEventMask { event_mask: u32 }").unwrap();
        assert!(
            tokens.contains("feature = \"stack-full-extended\""),
            "{tokens}"
        );
        assert!(tokens.contains("feature = \"stack-light\""), "{tokens}");
    }

    #[test]
    fn wire_names_override_the_spelling() {
        expand_str(
            "aci_hal_tone_start => HalToneStart {
                 #[wire(name = \"RF_Channel\")]
                 channel: u8,
                 freq_offset: u8,
             }",
        )
        .unwrap();
    }

    #[test]
    fn declarations_must_match_the_catalog() {
        let error = expand_err("aci_hal_missing => Missing {}");
        assert!(error.contains("aci_hal_missing"), "{error}");

        let error =
            expand_err("aci_hal_tone_start => HalToneStart { freq_offset: u8, rf_channel: u8 }");
        assert!(error.contains("`RF_Channel`"), "{error}");

        let error = expand_err("aci_hal_tone_start => HalToneStart { rf_channel: u8 }");
        assert!(
            error.contains("missing parameters of aci_hal_tone_start: freq_offset"),
            "{error}"
        );

        let error = expand_err(
            "aci_hal_set_radio_activity_mask => HalSetRadioActivityMask {
                 radio_activity_mask: u16,
                 extra: u8,
             }",
        );
        assert!(
            error.contains("1 parameters to declare; `extra`"),
            "{error}"
        );

        let error = expand_err("aci_hal_get_fw_build_number => HalGetFwBuildNumber {}");
        assert!(
            error.contains("returns build_number; declare them with `-> HalGetFwBuildNumberReturn"),
            "{error}"
        );

        let error = expand_err("hci_reset => Reset {}");
        assert!(error.contains("not an ST vendor command"), "{error}");

        let error = expand_err(
            "aci_hal_tone_start => HalToneStart { #[doc = \"x\"] rf_channel: u8, freq_offset: u8 }",
        );
        assert!(error.contains("#[wire"), "{error}");
    }

    #[test]
    fn return_parameters_follow_the_status() {
        let tokens = expand_str(
            "aci_hal_get_anchor_period => HalGetAnchorPeriod {} -> HalAnchorPeriod {
                 anchor_period: u32,
                 max_free_slot: u32,
             }",
        )
        .unwrap();
        assert!(tokens.contains("Params = ()"), "{tokens}");
        assert!(tokens.contains("Return = HalAnchorPeriod ;"), "{tokens}");
        assert!(
            tokens.contains(
                "pub struct HalAnchorPeriod { pub anchor_period : u32 , pub max_free_slot : u32 , }"
            ),
            "{tokens}"
        );
        assert!(!tokens.contains("packed"), "{tokens}");
        assert!(tokens.contains("WIDTH == 4usize"), "{tokens}");

        let tokens = expand_str(
            "aci_hal_get_link_status => HalGetLinkStatus {} -> HalLinkStatus {
                 link_status: [u8; 8],
                 link_connection_handle: [u16; 8],
             }",
        )
        .unwrap();
        assert!(tokens.contains("WIDTH == 16usize"), "{tokens}");

        let error = expand_err(
            "aci_hal_get_anchor_period => HalGetAnchorPeriod {} -> HalAnchorPeriod {
                 max_free_slot: u32,
                 anchor_period: u32,
             }",
        );
        assert!(error.contains("return parameter 1"), "{error}");

        let error = expand_err("aci_hal_tone_stop => HalToneStop {} -> Nothing {}");
        assert!(error.contains("returns only a status"), "{error}");
    }

    #[test]
    fn return_reads_coalesce_fixed_width_runs() {
        let fixed_only = expand_str(
            "aci_hal_get_anchor_period => HalGetAnchorPeriod {} -> HalAnchorPeriod {
                 anchor_period: u32,
                 max_free_slot: u32,
             }",
        )
        .unwrap();
        // One read_exact in `read_hci` and one in `read_hci_async`.
        assert_eq!(fixed_only.matches("read_exact").count(), 2, "{fixed_only}");
        assert!(fixed_only.contains("filled += 8usize"), "{fixed_only}");

        let fixed_then_counted = expand_str(
            "aci_gatt_read_handle_value => GattReadHandleValue {
                 attr_handle: u16,
                 offset: u16,
                 value_length_requested: u16,
             } -> GattHandleValue {
                 length: u16,
                 value: BoundedBytes<247>,
             }",
        )
        .unwrap();
        // Fixed `length` (2 bytes) + hidden `Value_Length` count (2 bytes)
        // coalesce into one 4-byte read before reading the variable `value`.
        assert_eq!(
            fixed_then_counted.matches("read_exact").count(),
            4,
            "{fixed_then_counted}"
        );
        assert!(
            fixed_then_counted.contains("filled += 4usize"),
            "{fixed_then_counted}"
        );
        assert!(
            fixed_then_counted.contains("& buf [start + 2usize .. start + 4usize]"),
            "{fixed_then_counted}"
        );
    }

    #[test]
    fn command_status_commands_have_no_returns() {
        let tokens = expand_str(
            "aci_gap_peripheral_security_req => GapPeripheralSecurityReq { connection_handle: u16 }",
        )
        .unwrap();
        assert!(!tokens.contains("Return"), "{tokens}");

        let error = expand_err(
            "aci_gap_peripheral_security_req => GapPeripheralSecurityReq {
                 connection_handle: u16,
             } -> Nothing {}",
        );
        assert!(error.contains("Command Status"), "{error}");
    }

    #[test]
    fn renamed_members_keep_every_name() {
        let tokens = expand_str(
            "aci_l2cap_connection_parameter_update_req => L2capConnectionParameterUpdateReq {
                 connection_handle: u16,
                 conn_interval_min: u16,
                 conn_interval_max: u16,
                 latency: u16,
                 timeout_multiplier: u16,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("feature = \"fw_1_15_0\""),
            "declared on releases using the older name too: {tokens}"
        );

        expand_str(
            "aci_l2cap_connection_parameter_update_req => L2capConnectionParameterUpdateReq {
                 connection_handle: u16,
                 conn_interval_min: u16,
                 conn_interval_max: u16,
                 slave_latency: u16,
                 timeout_multiplier: u16,
             }",
        )
        .unwrap();

        let error = expand_err(
            "aci_l2cap_connection_parameter_update_req => L2capConnectionParameterUpdateReq {
                 connection_handle: u16,
                 conn_interval_min: u16,
                 conn_interval_max: u16,
                 peripheral_latency: u16,
                 timeout_multiplier: u16,
             }",
        );
        assert!(error.contains("name this field `latency`"), "{error}");

        let error = expand_err(
            "aci_l2cap_coc_connect_confirm => L2capCocConnectConfirm {
                 connection_handle: u16,
                 mtu: u16,
                 mps: u16,
                 initial_credits: u16,
                 result: u16,
             } -> L2capCocChannels { channel_index_list: BoundedBytes<250> }",
        );
        assert!(
            error.contains("changes its opcode, completion, or layout in 1.23.0"),
            "{error}"
        );
    }

    const CONNECT_CONFIRM: &str = "aci_l2cap_coc_connect_confirm => L2capCocConnectConfirm {
        connection_handle: u16,
        mtu: u16,
        mps: u16,
        initial_credits: u16,
        result: u16,
        #[wire(since = \"SINCE\")]
        max_channel_number: u8,
    } -> L2capCocChannels { channel_index_list: BoundedBytes<250> }";

    #[test]
    fn added_members_start_in_their_release() {
        let tokens = expand_str(&CONNECT_CONFIRM.replace("SINCE", "1.23.0")).unwrap();
        assert_eq!(
            tokens.matches(":: bt_hci :: cmd :: Cmd for L2capCocConnectConfirm").count(),
            2,
            "{tokens}"
        );
        assert_eq!(
            tokens.matches("pub max_channel_number : u8").count(),
            1,
            "only the later variant has the field: {tokens}"
        );
        let later = tokens.find("feature = \"fw_1_23_0\"").unwrap();
        let earlier = tokens.find("feature = \"fw_1_22_1\"").unwrap();
        let field = tokens.find("pub max_channel_number : u8").unwrap();
        assert!(earlier < later && later < field, "{tokens}");

        let error = expand_err(&CONNECT_CONFIRM.replace("SINCE", "1.22.1"));
        assert!(
            error.contains(
                "one layout throughout 1.15.0..=1.22.1; `max_channel_number` cannot start in 1.22.1"
            ),
            "{error}"
        );
        let error = expand_err(&CONNECT_CONFIRM.replace("SINCE", "1.24.0"));
        assert!(error.contains("cannot start in 1.24.0"), "{error}");
        let error = expand_err(&CONNECT_CONFIRM.replace("SINCE", "1.30.0"));
        assert!(error.contains("1.30.0 is not a release"), "{error}");
        let error = expand_err(&CONNECT_CONFIRM.replace("SINCE", "one"));
        assert!(error.contains("invalid Cube release"), "{error}");
        let error = expand_err(&CONNECT_CONFIRM.replace("SINCE", "1.15.0"));
        assert!(
            error.contains("`max_channel_number` exists in every release"),
            "{error}"
        );

        let error = expand_err(
            "aci_l2cap_coc_connect_confirm => L2capCocConnectConfirm {
                 connection_handle: u16,
                 mtu: u16,
                 mps: u16,
                 #[wire(since = \"1.23.0\")]
                 initial_credits: u16,
                 result: u16,
             } -> L2capCocChannels { channel_index_list: BoundedBytes<250> }",
        );
        assert!(
            error.starts_with("in releases 1.15.0..=1.22.1: "),
            "{error}"
        );
    }

    #[test]
    fn added_return_members_start_in_their_release() {
        let tokens = expand_str(
            "aci_gap_check_bonded_device => GapCheckBondedDevice {
                 peer_address_type: u8,
                 peer_address: [u8; 6],
             } -> GapBondedDevice {
                 #[wire(since = \"1.22.0\")]
                 id_address_type: u8,
                 #[wire(since = \"1.22.0\")]
                 id_address: [u8; 6],
             }",
        )
        .unwrap();
        assert!(tokens.contains("Return = () ;"), "{tokens}");
        assert!(tokens.contains("Return = GapBondedDevice ;"), "{tokens}");
    }

    #[test]
    fn arrays_encode_element_by_element() {
        let tokens = expand_str(
            "aci_hal_ead_encrypt_decrypt => HalEadEncryptDecrypt {
                 mode: u8,
                 key: [u8; 16],
                 iv: [u8; 8],
                 in_data: &'a [u8],
             } -> HalEadData { out_data: BoundedBytes<249> }",
        )
        .unwrap();
        assert!(
            tokens.contains(
                "for element in & self . key { < u8 as :: bt_hci :: WriteHci > :: write_hci (element , & mut writer) ? ; }"
            ),
            "{tokens}"
        );
        assert!(
            tokens.contains("self . iv . iter () . map (< u8 as :: bt_hci :: WriteHci > :: size) . sum :: < usize > ()"),
            "{tokens}"
        );
    }

    const SELECTIVE: &str = "aci_gap_start_selective_connection_establish_proc => GapSelective {
        le_scan_type: u8,
        le_scan_interval: u16,
        le_scan_window: u16,
        own_address_type: u8,
        scanning_filter_policy: u8,
        filter_duplicates: bool,
        #[wire(before = \"BEFORE\")]
        whitelist_entry: WHITELIST,
        #[wire(since = \"1.17.0\")]
        peer_entry: &'a [PeerEntry],
    }";

    #[test]
    fn renamed_structures_end_where_their_successor_starts() {
        let selective = |before: &str, whitelist: &str| {
            SELECTIVE
                .replace("BEFORE", before)
                .replace("WHITELIST", whitelist)
        };
        let tokens = expand_str(&selective("1.17.0", "&'a [WhitelistEntry]")).unwrap();
        assert_eq!(
            tokens.matches(":: bt_hci :: cmd :: Cmd for GapSelective").count(),
            2,
            "{tokens}"
        );
        assert!(
            tokens.contains("stands_for :: < WhitelistEntry > (\"Whitelist_Entry_t\")"),
            "{tokens}"
        );
        assert!(
            tokens.contains("stands_for :: < PeerEntry > (\"Peer_Entry_t\")"),
            "{tokens}"
        );
        assert!(
            tokens.contains(
                "for element in self . peer_entry { < PeerEntry as :: bt_hci :: WriteHci >"
            ),
            "{tokens}"
        );

        let error = expand_err(&selective("1.18.0", "&'a [WhitelistEntry]"));
        assert!(
            error.contains(
                "one layout throughout 1.17.0..=1.24.0; `whitelist_entry` cannot end before 1.18.0"
            ),
            "{error}"
        );
        let error = expand_err(&selective("1.17.0", "[WhitelistEntry; 35]"));
        assert!(
            error.contains(
                "holds up to 35 Whitelist_Entry_t; declare it as `&'a [T]` with T the type \
                 standing for Whitelist_Entry_t"
            ),
            "{error}"
        );

        let error = expand_err(
            "aci_l2cap_coc_disconnect => L2capCocDisconnect {
                 #[wire(since = \"1.17.0\", before = \"1.17.0\")]
                 channel_index: u8,
             }",
        );
        assert!(error.contains("must start before it ends"), "{error}");
    }

    #[test]
    fn counted_return_structures_are_bounded() {
        let tokens = expand_str(
            "aci_gap_get_bonded_devices => GapGetBondedDevices {} -> GapBondedDevices {
                 bonded_device_entry: BoundedArray<BondedDeviceEntry, 35>,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("MAX_LEN : usize = 0 + 1usize + 245usize"),
            "{tokens}"
        );
        assert!(
            tokens.contains("usize :: from (__bonded_device_entry_count) * 7usize"),
            "{tokens}"
        );

        let error = expand_err(
            "aci_gap_get_bonded_devices => GapGetBondedDevices {} -> GapBondedDevices {
                 bonded_device_entry: BoundedBytes<35>,
             }",
        );
        assert!(
            error.contains("declare it as `BoundedArray<T, 35>` with T the type standing for Bonded_Device_Entry_t"),
            "{error}"
        );
    }

    #[test]
    fn several_counted_members_check_the_parameters_together() {
        let bounded = |source: &str| {
            expand_str(source)
                .unwrap()
                .contains("field : \"parameters\"")
        };
        assert!(!bounded(
            "aci_gap_update_adv_data => GapUpdateAdvData { adv_data: &'a [u8] }"
        ));
        assert!(bounded(
            "aci_gap_set_discoverable => GapSetDiscoverable {
                 advertising_type: u8,
                 advertising_interval_min: u16,
                 advertising_interval_max: u16,
                 own_address_type: u8,
                 advertising_filter_policy: u8,
                 local_name: &'a [u8],
                 service_uuid_list: &'a [u8],
                 conn_interval_min: u16,
                 conn_interval_max: u16,
             }"
        ));
    }

    #[test]
    fn counted_bytes_derive_their_count() {
        let tokens = expand_str(
            "aci_hal_write_config_data => HalWriteConfigData {
                 offset: u8,
                 value: &'a [u8],
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("type Params = HalWriteConfigDataParams < 'a > ;"),
            "{tokens}"
        );
        assert!(tokens.contains("pub offset : u8"), "{tokens}");
        assert!(tokens.contains("pub value : & 'a [u8]"), "{tokens}");
        assert!(
            tokens.contains(
                "TryFrom < HalWriteConfigDataParams < 'a > > for HalWriteConfigData < 'a >"
            ),
            "{tokens}"
        );
        assert!(
            !tokens.contains(
                ":: From < HalWriteConfigDataParams < 'a > >"
            ),
            "{tokens}"
        );
        assert!(tokens.contains("self . value . len () as u8"), "{tokens}");
        assert!(tokens.contains("fn try_new"), "{tokens}");
        assert!(tokens.contains("params . value . len () > 253usize"), "{tokens}");

        let tokens = expand_str(
            "aci_l2cap_coc_tx_data => L2capCocTxData { channel_index: u8, data: &'a [u8] }",
        )
        .unwrap();
        assert!(tokens.contains("self . data . len () as u16"), "{tokens}");

        let error = expand_err(
            "aci_hal_write_config_data => HalWriteConfigData {
                 offset: u8,
                 length: u8,
                 value: &'a [u8],
             }",
        );
        assert!(
            error.contains("writes Length from the length of Value; remove `length`"),
            "{error}"
        );

        for ty in ["&'a [u16]", "&'a mut [u8]", "[u8; 4]"] {
            let error = expand_err(&format!(
                "aci_hal_write_config_data => HalWriteConfigData {{ offset: u8, value: {ty} }}"
            ));
            assert!(
                error.contains("holds up to 253 bytes; declare it as `&'a [u8]`"),
                "{ty}: {error}"
            );
        }
    }

    #[test]
    fn union_selectors_derive_from_the_alternative() {
        let tokens = expand_str(
            "aci_gatt_add_service => GattAddService {
                 service_uuid: Uuid,
                 service_type: u8,
                 max_attribute_records: u8,
             } -> GattService { service_handle: u16 }",
        )
        .unwrap();
        assert!(
            tokens.contains("HciWireUnion > :: selector (& self . service_uuid) as u8"),
            "{tokens}"
        );
        assert!(
            tokens.contains("union_matches :: < Uuid > (& [(1u64 , 2usize) , (2u64 , 16usize)] , :: core :: option :: Option :: None , 1usize ,)"),
            "{tokens}"
        );
        assert!(
            tokens.contains("pub fn new (service_uuid : Uuid"),
            "{tokens}"
        );
        assert!(!tokens.contains("try_new"), "{tokens}");
        assert!(
            tokens.contains("From < GattAddServiceParams > for GattAddService"),
            "{tokens}"
        );

        let tokens = expand_str(
            "aci_gatt_include_service => GattIncludeService {
                 service_handle: u16,
                 include_start_handle: u16,
                 include_end_handle: u16,
                 include_uuid: Uuid,
             } -> GattInclude { include_handle: u16 }",
        )
        .unwrap();
        assert!(
            tokens.contains("& [(2u64 , 16usize)] , :: core :: option :: Option :: Some (2usize)"),
            "{tokens}"
        );

        let error = expand_err(
            "aci_gatt_add_service => GattAddService {
                 service_uuid_type: u8,
                 service_uuid: Uuid,
                 service_type: u8,
                 max_attribute_records: u8,
             } -> GattService { service_handle: u16 }",
        );
        assert!(
            error.contains(
                "writes Service_UUID_Type from the alternative of Service_UUID; remove \
                 `service_uuid_type`"
            ),
            "{error}"
        );
    }

    #[test]
    fn counted_return_bytes_are_bounded() {
        let tokens = expand_str(
            "aci_hal_read_config_data => HalReadConfigData { offset: u8 } -> HalConfigData {
                 data: BoundedBytes<250>,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("pub struct HalConfigData { pub data : BoundedBytes < 250 > , }"),
            "{tokens}"
        );
        assert!(
            tokens.contains("MAX_LEN : usize = 0 + 1usize + 250usize"),
            "{tokens}"
        );

        for ty in ["BoundedBytes<251>", "&'a [u8]", "[u8; 250]"] {
            let error = expand_err(&format!(
                "aci_hal_read_config_data => HalReadConfigData {{ offset: u8 }} -> HalConfigData {{
                     data: {ty},
                 }}"
            ));
            assert!(
                error.contains("holds up to 250 bytes; declare it as `BoundedBytes<250>`"),
                "{ty}: {error}"
            );
        }

        let error = expand_err(
            "aci_hal_read_config_data => HalReadConfigData { offset: u8 } -> HalConfigData {
                 data_length: u8,
                 data: BoundedBytes<250>,
             }",
        );
        assert!(
            error.contains("writes Data_Length from the length of Data"),
            "{error}"
        );
    }

    fn expand_system(source: &str) -> Result<String, String> {
        let input = syn::parse_str::<Input>(source).map_err(|error| error.to_string())?;
        expand_in(&wb(), input, Channel::System)
            .map(|tokens| tokens.to_string())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn system_commands_are_not_bt_hci_commands() {
        let tokens =
            expand_system("SHCI_C2_FUS_GetState => FusGetState {} -> FusState { error_code: u8 }")
                .unwrap();
        assert!(tokens.contains("SystemCommand for FusGetState"), "{tokens}");
        assert!(tokens.contains("const OPCODE : u16 = 64594u16"), "{tokens}");
        assert!(tokens.contains("type Return = FusState"), "{tokens}");
        assert!(!tokens.contains("cmd !"), "{tokens}");

        let error = expand_system("aci_hal_tone_stop => HalToneStop {}").unwrap_err();
        assert!(error.contains("is not an ST system command"), "{error}");
        let error = expand_str("SHCI_C2_Reinit => Reinit {}").unwrap_err();
        assert!(error.contains("is not an ST vendor command"), "{error}");
    }

    #[test]
    fn optional_members_are_options_sent_up_to_the_first_omitted() {
        let tokens = expand_system(
            "SHCI_C2_FUS_FwUpgrade => FusFwUpgrade {
                 fw_src_add: Option<u32>,
                 fw_dest_add: Option<u32>,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("if let Some (value) = & self . fw_dest_add"),
            "{tokens}"
        );
        assert!(
            tokens.contains("if params . fw_dest_add . is_some () && params . fw_src_add . is_none ()"),
            "{tokens}"
        );
        assert!(tokens.contains("pub fw_src_add : Option < u32 >"), "{tokens}");
        assert!(
            tokens.contains("TryFrom < FusFwUpgradeParams > for FusFwUpgrade"),
            "{tokens}"
        );
        assert!(
            !tokens.contains(":: From < FusFwUpgradeParams >"),
            "{tokens}"
        );
        assert!(
            tokens.contains("< u32 as :: stm32wb_hci :: wire :: HciWireType > :: WIDTH == 4usize"),
            "{tokens}"
        );
        assert!(tokens.contains("OmittedBefore"), "{tokens}");
        assert!(!tokens.contains("pub fn new"), "{tokens}");

        let error = expand_system(
            "SHCI_C2_FUS_FwUpgrade => FusFwUpgrade {
                 fw_src_add: u32,
                 fw_dest_add: Option<u32>,
             }",
        )
        .unwrap_err();
        assert!(
            error
                .contains("`fw_src_add: u32 (optional)` may be omitted; declare it as `Option<T>`"),
            "{error}"
        );
    }

    #[test]
    fn value_types_are_checked_against_the_documented_values() {
        let tokens = expand_str(
            "aci_gap_init => GapInit {
                 role: Role,
                 privacy_enabled: Privacy,
                 device_name_char_len: u8,
             } -> GapService {
                 service_handle: u16,
                 dev_name_char_handle: u16,
                 appearance_char_handle: u16,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("values_documented :: < Privacy > (& [(0i64 , 0i64) , (2i64 , 2i64)])"),
            "{tokens}"
        );
        assert!(
            tokens
                .contains("documents privacy_enabled as one of 0, 2 on STM32WB in 1.15.0..=1.24.0"),
            "{tokens}"
        );
        assert!(
            tokens.contains("flags_documented :: < Role > (15u64)"),
            "{tokens}"
        );
        assert!(
            tokens.contains(
                "documents Role as the flags 0x1, 0x2, 0x4, 0x8 on STM32WB in 1.15.0..=1.24.0"
            ),
            "{tokens}"
        );
        // Integers stand for no values, so they are not checked.
        assert!(!tokens.contains(":: < u8 >"), "{tokens}");
    }

    #[test]
    fn value_types_must_stand_for_every_documented_value() {
        let tokens = expand_str(
            "aci_gap_init => GapInit {
                 role: Role,
                 privacy_enabled: Privacy,
                 device_name_char_len: u8,
             } -> GapService {
                 service_handle: u16,
                 dev_name_char_handle: u16,
                 appearance_char_handle: u16,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains(
                "documented_values_declared :: < Privacy > (& [(0i64 , 0i64) , (2i64 , 2i64)])"
            ),
            "{tokens}"
        );
        assert!(
            tokens.contains("documented_flags_declared :: < Role > (15u64)"),
            "{tokens}"
        );
        // Return parameters keep undocumented values in `OrUnknown` instead.
        assert!(!tokens.contains(":: < u16 >"), "{tokens}");
    }

    #[test]
    fn omitted_values_are_left_out_of_the_reverse_check() {
        let tokens = expand_str(
            "aci_gap_terminate_gap_proc => GapTerminateGapProc {
                 #[wire(omit(0x00, \"a copy of the event mask's entry\"))]
                 procedure_code: GapProcedure,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains(
                "documented_values_declared :: < GapProcedure > (& [(1i64 , 1i64) , (2i64 , 2i64)"
            ),
            "{tokens}"
        );
        assert!(!tokens.contains("compile_error"), "{tokens}");
    }

    #[test]
    fn omissions_must_be_documented_somewhere() {
        let tokens = expand_str(
            "aci_gap_terminate_gap_proc => GapTerminateGapProc {
                 #[wire(omit(0x03, \"not documented anywhere\"))]
                 procedure_code: GapProcedure,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("documents 0x3 for Procedure_Code in no release; remove the omission"),
            "{tokens}"
        );
    }

    #[test]
    fn omissions_need_an_encoded_typed_field_and_a_reason() {
        let tokens = expand_str(
            "aci_gap_terminate_gap_proc => GapTerminateGapProc {
                 #[wire(omit(0x00, \"a copy of the event mask's entry\"))]
                 procedure_code: u8,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("an integer stands for every value"),
            "{tokens}"
        );
        let error = expand_str(
            "aci_gap_terminate_gap_proc => GapTerminateGapProc {
                 #[wire(omit(0x00, \" \"))]
                 procedure_code: GapProcedure,
             }",
        )
        .unwrap_err();
        assert!(
            error.contains("say why the type leaves the value out"),
            "{error}"
        );
        let error = expand_str(
            "aci_gap_terminate_gap_proc => GapTerminateGapProc {
                 #[wire(omit(0x00, \"one\"), omit(0x00, \"two\"))]
                 procedure_code: GapProcedure,
             }",
        )
        .unwrap_err();
        assert!(error.contains("the value is omitted twice"), "{error}");
    }

    #[test]
    fn durations_are_checked_against_the_documented_unit() {
        let tokens = expand_str(
            "aci_gap_start_connection_update => GapStartConnectionUpdate {
                 connection_handle: ConnHandle,
                 conn_interval_min: ConnInterval,
                 conn_interval_max: ConnInterval,
                 conn_latency: u16,
                 supervision_timeout: SupervisionTimeout,
                 minimum_ce_length: CeLength,
                 maximum_ce_length: CeLength,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains(
                "unit_documented :: < ConnInterval > (:: core :: option :: Option :: Some (1250u32))"
            ),
            "{tokens}"
        );
        assert!(
            tokens.contains(
                "documents Conn_Interval_Min in units of 1250 µs on STM32WB in 1.15.0..=1.24.0"
            ),
            "{tokens}"
        );
        assert!(
            tokens.contains("values_documented :: < SupervisionTimeout > (& [(10i64 , 3200i64)])"),
            "{tokens}"
        );
        // A member documenting no unit takes no duration.
        let tokens = expand_str(
            "aci_gap_init => GapInit {
                 role: Role,
                 privacy_enabled: Privacy,
                 device_name_char_len: u8,
             } -> GapService {
                 service_handle: u16,
                 dev_name_char_handle: u16,
                 appearance_char_handle: u16,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("unit_documented :: < Privacy > (:: core :: option :: Option :: None)"),
            "{tokens}"
        );
    }

    #[test]
    fn offsets_are_checked_against_the_documented_lengths() {
        let tokens = expand_str(
            "aci_hal_read_config_data => HalReadConfigData {
                 offset: ReadableConfigDataOffset,
             } -> HalConfigData {
                 data: BoundedBytes<250>,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains(
                "lengths_documented :: < ReadableConfigDataOffset > (& [(0i64 , 6u16) , (8i64 , 16u16) , (24i64 , 16u16) , (46i64 , 6u16)])"
            ),
            "{tokens}"
        );
        assert!(
            tokens.contains(
                "the catalog documents the lengths 6 bytes at 0, 16 bytes at 8, 16 bytes at 24, 6 bytes at 46 for Offset on STM32WB in 1.15.0..=1.24.0"
            ),
            "{tokens}"
        );
        // A member documenting no lengths is checked too, as a type giving
        // lengths must not stand for it.
        let tokens = expand_str(
            "aci_gap_set_io_capability => GapSetIoCapability { io_capability: IoCapability }",
        )
        .unwrap();
        assert!(
            tokens.contains("lengths_documented :: < IoCapability > (& [])"),
            "{tokens}"
        );
        assert!(
            tokens.contains("the catalog documents no lengths"),
            "{tokens}"
        );
    }

    #[test]
    fn return_parameters_keep_undocumented_values() {
        let tokens = expand_str(
            "aci_gap_get_security_level => GapGetSecurityLevel {
                 connection_handle: ConnHandle,
             } -> GapSecurityLevel {
                 security_mode: OrUnknown<SecurityMode>,
                 security_level: u8,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("decodes_any :: < OrUnknown < SecurityMode > > ()"),
            "{tokens}"
        );
        assert!(
            tokens.contains("GapSecurityLevel.security_mode: a return parameter may hold values"),
            "{tokens}"
        );
        assert!(
            tokens.contains(
                "values_documented :: < OrUnknown < SecurityMode > > (& [(1i64 , 1i64) , (2i64 , 2i64)])"
            ),
            "{tokens}"
        );
        assert!(
            tokens.contains(
                "values_documented :: < OrUnknown < SecurityMode > > (& [(1i64 , 1i64)])"
            ),
            "from 1.17.0: {tokens}"
        );
        assert!(!tokens.contains("decodes_any :: < u8 >"), "{tokens}");

        let tokens = expand_str(
            "aci_gap_set_io_capability => GapSetIoCapability { io_capability: IoCapability }",
        )
        .unwrap();
        assert!(!tokens.contains("decodes_any"), "parameters: {tokens}");
    }

    #[test]
    fn renamed_members_are_recognized_across_layouts() {
        let scalar = |name: &str| Field::new(name, FieldType::Scalar(Scalar::U8));
        let before = [scalar("Count"), scalar("SlaveSca")];
        let after = [
            scalar("Count"),
            scalar("PeripheralSca"),
            scalar("Extension"),
        ];
        let mut names = vec![vec!["Count"], vec!["SlaveSca"]];
        record_history_names(&mut names, &before, &after);
        assert_eq!(names, [vec!["Count"], vec!["SlaveSca", "PeripheralSca"]]);

        // A member inserted before changes the layout from there on.
        let inserted = [
            scalar("Count"),
            Field::new("Inserted", FieldType::Scalar(Scalar::U16)),
        ];
        let mut names = vec![vec!["Count"], vec!["SlaveSca"]];
        record_history_names(&mut names, &before, &inserted);
        assert_eq!(names, [vec!["Count"], vec!["SlaveSca"]]);
    }

    #[test]
    fn bearer_members_are_checked_in_each_range() {
        let tokens = expand_str(
            "aci_gatt_read_char_value => GattReadCharValue {
                 connection_handle: AttBearer,
                 attr_handle: u16,
             }",
        )
        .unwrap();
        // 32 enhanced channels before 1.17.0, 64 from it; other u16 members
        // are never bearers.
        assert!(
            tokens.contains("LAST_ENHANCED_BEARER == 59935u16"),
            "{tokens}"
        );
        assert!(
            tokens.contains("LAST_ENHANCED_BEARER == 59967u16"),
            "{tokens}"
        );
        assert_eq!(
            tokens.matches("LAST_ENHANCED_BEARER == 0u16").count(),
            2,
            "{tokens}"
        );
        assert!(
            tokens.contains("in 1.17.0..=1.24.0; declare it AttBearer"),
            "{tokens}"
        );

        // The server side confirms on enhanced bearers from 1.16.0.
        let tokens = expand_str(
            "aci_gatt_confirm_indication => GattConfirmIndication {
                 #[wire(before = \"1.16.0\")]
                 connection_handle: ConnHandle,
                 #[wire(since = \"1.16.0\")]
                 connection_handle: AttBearer,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains(
                "the catalog does not document Connection_Handle as an ATT bearer in 1.15.0"
            ),
            "{tokens}"
        );
        assert!(
            tokens.contains("pub connection_handle : ConnHandle"),
            "{tokens}"
        );
        assert!(
            tokens.contains("pub connection_handle : AttBearer"),
            "{tokens}"
        );
    }

    #[test]
    fn return_parameters_are_never_bearers() {
        let tokens = expand_str(
            "aci_hal_get_anchor_period => HalGetAnchorPeriod {} -> HalAnchorPeriod {
                 anchor_period: u32,
                 max_free_slot: u32,
             }",
        )
        .unwrap();
        assert!(!tokens.contains("LAST_ENHANCED_BEARER"), "{tokens}");
        let tokens = expand_str(
            "aci_gatt_read_handle_value => GattReadHandleValue {
                 attr_handle: u16,
                 offset: u16,
                 value_length_requested: u16,
             } -> GattHandleValue {
                 length: u16,
                 value: BoundedBytes<247>,
             }",
        )
        .unwrap();
        assert!(
            tokens.contains("GattHandleValue.length: the catalog does not document"),
            "{tokens}"
        );
    }

    #[test]
    fn standard_commands_use_their_opcode_group() {
        let expand_standard = |source: &str| {
            let input = syn::parse_str::<Input>(source).unwrap();
            expand_in(&wb(), input, Channel::Standard)
                .map(|tokens| tokens.to_string())
                .map_err(|error| error.to_string())
        };
        let tokens = expand_standard(
            "hci_disconnect => Disconnect { connection_handle: ConnHandle, reason: u8 }",
        )
        .unwrap();
        assert!(
            tokens.contains("Opcode :: new (:: bt_hci :: cmd :: OpcodeGroup :: LINK_CONTROL , 6u16)"),
            "{tokens}"
        );
        assert!(!tokens.contains("Return"), "{tokens}");
        assert!(
            tokens.contains("catalog :: Supported for Disconnect"),
            "{tokens}"
        );

        let tokens = expand_standard("hci_le_read_local_p256_public_key => Key {}").unwrap();
        assert!(tokens.contains("Key (LE , 37u16)"), "{tokens}");

        let error = expand_standard("aci_hal_get_anchor_period => Anchor {}").unwrap_err();
        assert!(error.contains("is not a Bluetooth Core command"), "{error}");
        let error = expand_str("hci_le_transmitter_test => Test {}").unwrap_err();
        assert!(error.contains("is not an ST vendor command"), "{error}");
    }

    #[test]
    fn wire_keys_are_given_once() {
        let field = |attrs: &str| {
            let field = syn::parse::Parser::parse_str(
                syn::Field::parse_named,
                &format!("{attrs} interval: u16"),
            )
            .unwrap();
            InputField::new(field)
                .map(|_| ())
                .map_err(|error| error.to_string())
        };
        field(r#"#[wire(name = "Interval", since = "1.16.0")]"#).unwrap();
        for attrs in [
            r#"#[wire(since = "1.16.0", since = "1.17.0")]"#,
            r#"#[wire(name = "A")] #[wire(name = "B")]"#,
        ] {
            let error = field(attrs).unwrap_err();
            assert!(error.contains("is given twice"), "{attrs}: {error}");
        }
    }
}
