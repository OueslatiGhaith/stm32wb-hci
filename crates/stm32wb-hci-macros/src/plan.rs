//! Matching declared Rust fields against catalog wire layouts and inspecting
//! field types (`Option`, `[T; N]`, `BoundedBytes`, `BoundedArray`, slices,
//! and `Elements`).

use std::ptr;

use stm32wb_catalog::layout::{element_width, struct_width};
use stm32wb_catalog::{Element, Field, FieldType, Scalar, Structs, UnionVariant};
use syn::spanned::Spanned;
use syn::{Ident, Type};

use crate::parse::{Fields, InputField};

/// The element type of an array type `[T; N]`.
pub(crate) fn array_element(ty: &Type) -> Option<&Type> {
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

pub(crate) fn names_and_types(fields: &Fields) -> (Vec<&Ident>, Vec<&Type>) {
    fields
        .fields
        .iter()
        .map(|field| (&field.name, &field.ty))
        .unzip()
}


/// Whether two union variant tables agree on every selector tag either
/// explicitly names and on their default width if both have one.
pub(crate) fn compatible_union_variants(left: &[UnionVariant], right: &[UnionVariant]) -> bool {
    let width_for = |variants: &[UnionVariant], tag: u64| {
        variants
            .iter()
            .find(|variant| variant.tag == Some(tag))
            .or_else(|| variants.iter().find(|variant| variant.tag.is_none()))
            .map(|variant| variant.width)
    };
    let default = |variants: &[UnionVariant]| {
        variants
            .iter()
            .find(|variant| variant.tag.is_none())
            .map(|variant| variant.width)
    };
    left.iter()
        .filter_map(|variant| variant.tag.map(|tag| (tag, variant.width)))
        .all(|(tag, width)| width_for(right, tag) == Some(width))
        && right
            .iter()
            .filter_map(|variant| variant.tag.map(|tag| (tag, variant.width)))
            .all(|(tag, width)| width_for(left, tag) == Some(width))
        && match (default(left), default(right)) {
            (Some(left), Some(right)) => left == right,
            _ => true,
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
            .all(|(l, r)| match (shape(left, l), shape(right, r)) {
                (
                    FieldType::Union {
                        selector: left_selector,
                        variants: left_variants,
                    },
                    FieldType::Union {
                        selector: right_selector,
                        variants: right_variants,
                    },
                ) => {
                    left_selector == right_selector
                        && compatible_union_variants(&left_variants, &right_variants)
                }
                (left_shape, right_shape) => left_shape == right_shape,
            })
}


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
    pub(crate) fn a_what(self) -> &'static str {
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
    pub(crate) fn width(self) -> u16 {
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
                FieldType::Trailing { .. } if side != Side::Params => {
                    return unsupported("a trailing byte slice");
                }
                FieldType::Trailing { capacity } => {
                    let Some(Some(ty)) = slice_element(&field.ty) else {
                        return Err(syn::Error::new(
                            field.ty.span(),
                            format!("`{member}` holds up to {capacity} bytes; declare it as `&'a [u8]`"),
                        ));
                    };
                    if !is_u8(ty) {
                        return Err(syn::Error::new(
                            field.ty.span(),
                            format!("`{member}` holds up to {capacity} bytes; declare it as `&'a [u8]`"),
                        ));
                    }
                    return Ok(Slot::Elements {
                        field,
                        capacity: *capacity,
                        element: ElementType::Byte,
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

    fn variant(tag: Option<u64>, width: u16) -> UnionVariant {
        UnionVariant { tag, width }
    }

    #[test]
    fn union_variants_match_across_switch_and_ternary() {
        let switched = [variant(Some(1), 2), variant(Some(2), 16)];
        let ternary = [variant(Some(2), 16), variant(None, 2)];
        assert!(compatible_union_variants(&switched, &ternary));
        assert!(compatible_union_variants(&ternary, &switched));

        // Conflicting widths or extra tags without a matching default do not match.
        assert!(!compatible_union_variants(
            &switched,
            &[variant(Some(2), 16), variant(None, 4)]
        ));
        assert!(!compatible_union_variants(
            &switched,
            &[variant(Some(1), 2), variant(Some(2), 16), variant(Some(3), 4)]
        ));
        assert!(!compatible_union_variants(
            &[variant(Some(2), 16), variant(None, 2)],
            &[variant(Some(2), 16), variant(None, 4)]
        ));
    }
}

