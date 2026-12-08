//! Parsing of `vendor_command!`, `system_command!`, `standard_command!`,
//! `vendor_event!`, `system_event!`, and `vendor_struct!` field declarations
//! and their `#[wire(...)]` attributes.

use proc_macro2::Span;
use stm32wb_catalog::{Bundled, CommandScope, EventScope, Platform, Profile, ReleaseRange, Version};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Ident, LitInt, LitStr, Token, Type, braced, parenthesized};

use crate::plan::snake_case;

/// ```text
/// /// Documentation for the command.
/// aci_hal_read_config_data => HalReadConfigData { offset: u8 } -> HalConfigData {
///     data: BoundedBytes<250>,
/// }
/// ```
#[derive(Clone)]
pub struct Input {
    pub(crate) attrs: Vec<Attribute>,
    pub(crate) no_direct: bool,
    pub(crate) c_name: Ident,
    pub(crate) params: Fields,
    /// Return parameters after the status, which bt-hci consumes itself.
    pub(crate) returns: Option<Fields>,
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
    pub(crate) wire_name: Option<LitStr>,
    /// The releases of each platform with the field, in `Platform::ALL`
    /// order.
    bounds: [Bounds; 2],
    /// The only platform with the field, if it is not on both.
    pub(crate) platform: Option<(Platform, Span)>,
    /// The documented values the field's type deliberately does not stand
    /// for, each with the reason.
    pub(crate) omitted: Vec<Omission>,
    pub(crate) name: Ident,
    pub(crate) ty: Type,
}

/// A documented value a field's type deliberately does not stand for.
#[derive(Clone)]
pub(crate) struct Omission {
    pub(crate) value: i64,
    pub(crate) span: Span,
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
        let mut attrs = Vec::new();
        let mut no_direct = false;
        for attr in input.call(Attribute::parse_outer)? {
            if attr.path().is_ident("wire") {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("no_direct") {
                        if no_direct {
                            return Err(meta.error("duplicate `no_direct` in #[wire(...)]"));
                        }
                        no_direct = true;
                        Ok(())
                    } else {
                        Err(meta.error("unknown #[wire(...)] key on command; expected `no_direct`"))
                    }
                })?;
            } else {
                attrs.push(attr);
            }
        }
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
            no_direct,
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
    pub(crate) fn new(field: syn::Field) -> syn::Result<Self> {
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

    pub(crate) fn matches(&self, member: &str) -> bool {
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
    pub(crate) fn scope(self) -> CommandScope {
        match self {
            Channel::Vendor => CommandScope::Vendor,
            Channel::System => CommandScope::System,
            Channel::Standard => CommandScope::Standard,
        }
    }

    pub(crate) fn describe(self) -> &'static str {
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


/// Releases and the profiles supporting a command in them.
pub(crate) type Targets<'a> = Vec<(ReleaseRange, &'a [Profile])>;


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

