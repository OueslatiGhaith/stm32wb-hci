//! Compile-time width, structure identity, ATT bearer, and documented-value
//! assertions emitted alongside generated declarations.

use std::{ptr, slice};

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use stm32wb_catalog::{
    Bearer, Catalog, Domain, DomainKind, Field, FieldType, Profile, ReleaseRange, Scalar, Version,
};
use syn::spanned::Spanned;
use syn::{Ident, Type};

use crate::cfg;
use crate::parse::{InputField, Targets};
use crate::plan::{ElementType, Side, Slot};

/// Assert at compile time that each fixed-width field's type has the
/// catalog's width, and each union's type the catalog's alternatives.
pub(crate) fn width_assertions<'a>(
    cfg: &'a Option<TokenStream>,
    owner: &'a Ident,
    slots: &'a [Slot<'a>],
) -> impl Iterator<Item = TokenStream> + 'a {
    let stmts = slots
        .iter()
        .filter_map(|slot| match slot {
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
                    structure.map(|(ty, c_name)| struct_identity(owner, field, ty, c_name));
                Some(quote_spanned! {ty.span()=>
                    ::core::assert!(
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
                    ::core::assert!(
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
                let identity = c_name.map(|c_name| struct_identity(owner, field, ty, c_name));
                Some(quote_spanned! {ty.span()=>
                    ::core::assert!(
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
            } => Some(union_assertion(owner, field, member, variants, selector)),
            _ => None,
        })
        .collect::<Vec<_>>();
    (!stmts.is_empty())
        .then(|| {
            quote! {
                #cfg
                const _: () = { #(#stmts)* };
            }
        })
        .into_iter()
}

/// Assert that every union slot also matches each distinct compatible variant
/// table seen in earlier merged releases.
pub(crate) fn extra_union_assertions<'a>(
    cfg: &'a Option<TokenStream>,
    owner: &'a Ident,
    slots: &'a [Slot<'a>],
    members: &'a [Field],
    extra: &'a [(usize, Vec<&'a [stm32wb_catalog::UnionVariant]>)],
) -> impl Iterator<Item = TokenStream> + 'a {
    let stmts = slots
        .iter()
        .flat_map(|slot| {
            let Slot::Union {
                field,
                member,
                variants,
                selector,
            } = slot
            else {
                return Vec::new();
            };
            let position = members
                .iter()
                .position(|other| std::ptr::eq(other, *member))
                .expect("union slot refers to a catalog member");
            let Some((_, seen)) = extra.iter().find(|(pos, _)| *pos == position) else {
                return Vec::new();
            };
            seen.iter()
                .filter(|other| **other != *variants)
                .map(|other| union_assertion(owner, field, member, other, selector))
                .collect()
        })
        .collect::<Vec<_>>();
    (!stmts.is_empty())
        .then(|| {
            quote! {
                #cfg
                const _: () = { #(#stmts)* };
            }
        })
        .into_iter()
}

fn union_assertion(
    owner: &Ident,
    field: &crate::parse::InputField,
    member: &Field,
    variants: &[stm32wb_catalog::UnionVariant],
    selector: &Field,
) -> TokenStream {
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
    quote_spanned! {ty.span()=>
        ::core::assert!(
            ::stm32wb_hci::wire::union_matches::<#ty>(
                &[#(#explicit),*],
                #default,
                #selector_width,
            ),
            #message
        );
    }
}

/// Assert at compile time that `ty` stands for the C structure `c_name`.
fn struct_identity(owner: &Ident, field: &InputField, ty: &Type, c_name: &str) -> TokenStream {
    let message = format!(
        "{owner}.{}: the catalog member is a {c_name}; declare it with the type standing for \
         {c_name}",
        field.name
    );
    quote_spanned! {ty.span()=>
        ::core::assert!(
            ::stm32wb_hci::wire::stands_for::<#ty>(#c_name),
            #message
        );
    }
}

/// The catalog's ATT bearer members, by position with the last enhanced
/// bearer each takes, for the releases and profiles listing exactly those.
pub(crate) struct BearerGroup {
    pub(crate) positions: Vec<(usize, u16)>,
    pub(crate) cfg: Option<TokenStream>,
    /// The releases, for messages.
    pub(crate) releases: String,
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
        let mut stmts = Vec::new();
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
            stmts.push(quote_spanned! {ty.span()=>
                ::core::assert!(
                    <#ty as ::stm32wb_hci::wire::HciWireType>::LAST_ENHANCED_BEARER == #last,
                    #message
                );
            });
        }
        if !stmts.is_empty() {
            assertions.push(quote! {
                #cfg
                const _: () = { #(#stmts)* };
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
    system: bool,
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
            let cfg = if system {
                cfg::releases(catalog, targets.iter().map(|(r, _)| *r))
            } else {
                cfg::targets(catalog, targets)
            };
            DocumentedGroup {
                documents,
                cfg: Some(cfg),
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
    let mut checked_slots = Vec::new();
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
        checked_slots.push((field, member, ty, position));
    }

    for group in groups {
        let mut stmts = Vec::new();
        for &(field, member, ty, position) in &checked_slots {
            if decoded {
                let message = format!(
                    "{owner}.{}: {} may hold values the catalog does not document for {} on {}; declare it as `OrUnknown<T>`, which keeps them, or as an integer",
                    field.name,
                    side.a_what(),
                    member.name,
                    group.releases
                );
                stmts.push(quote_spanned! {ty.span()=>
                    ::core::assert!(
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
                stmts.push(quote_spanned! {ty.span()=>
                    ::core::assert!(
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
                stmts.push(quote_spanned! {ty.span()=>
                    ::core::assert!(
                        ::stm32wb_hci::wire::unit_documented::<#ty>(#documented),
                        #message
                    );
                });
            }
            if !decoded {
                stmts.extend(reverse_assertion(owner, field, member, ty, group, position));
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
            stmts.push(quote_spanned! {ty.span()=>
                ::core::assert!(
                    #check,
                    #message
                );
            });
        }
        if !stmts.is_empty() {
            let cfg = group
                .cfg
                .as_ref()
                .map(|predicate| quote!(#[cfg(#predicate)]));
            assertions.push(quote! {
                #cfg
                const _: () = { #(#stmts)* };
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
        ::core::assert!(#check, #message);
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

