//! Wire layouts of command parameters, command returns, and event payloads.
//!
//! Each field is stored as one line of a small notation so that a release
//! diff of the checked-in catalog reads like a protocol changelog:
//!
//! ```text
//! Advertising_Type: u8
//! Direct_Address: [u8; 6]
//! Local_Name: [u8; Local_Name_Length] (capacity 242)
//! Adv_Set: [Adv_Set_t; Number_of_Sets] (capacity 63)
//! Service_UUID: union(Service_UUID_Type) { 1 => 2, 2 => 16 }
//! fw_src_add: u32 (optional)
//! p_param: [u8] (capacity 255)
//! ```
//!
//! A counted field's element count is the value of the named earlier field.
//! A union's width is selected by the value of the named earlier field; `_`
//! marks the width used for every other selector value. Optional members end
//! the layout: each is sent only if every earlier one is, so the parameters
//! stop at the first one omitted. A trailing byte slice also ends the layout,
//! carrying up to `capacity` bytes whose length is the rest of the payload.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use winnow::ascii::multispace0;
use winnow::combinator::{
    alt, cut_err, delimited, eof, opt, preceded, separated, separated_pair, terminated,
};
use winnow::error::{ContextError, StrContext, StrContextValue};
use winnow::prelude::*;
use winnow::token::take_while;

use crate::Error;

/// A fixed-width little-endian integer.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Scalar {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
}

impl Scalar {
    pub const fn width(self) -> u16 {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 => 4,
            Self::U64 | Self::I64 => 8,
        }
    }

    pub const fn is_signed(self) -> bool {
        matches!(self, Self::I8 | Self::I16 | Self::I32 | Self::I64)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "u8" => Self::U8,
            "u16" => Self::U16,
            "u32" => Self::U32,
            "u64" => Self::U64,
            "i8" => Self::I8,
            "i16" => Self::I16,
            "i32" => Self::I32,
            "i64" => Self::I64,
            _ => return None,
        })
    }
}

/// The element of an array: an integer or a named packed structure.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Element {
    Scalar(Scalar),
    Struct(String),
}

impl fmt::Display for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scalar(scalar) => f.write_str(scalar.name()),
            Self::Struct(name) => f.write_str(name),
        }
    }
}

/// One alternative of a selector-dependent union.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct UnionVariant {
    /// Selector value, or `None` for every value not listed explicitly.
    pub tag: Option<u64>,
    /// Encoded width of this alternative in bytes.
    pub width: u16,
}

impl fmt::Display for UnionVariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.tag {
            Some(tag) => write!(f, "{tag} => {}", self.width),
            None => write!(f, "_ => {}", self.width),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum FieldType {
    Scalar(Scalar),
    /// A single embedded packed structure.
    Struct(String),
    /// A fixed number of elements.
    Array {
        element: Element,
        len: u16,
    },
    /// A variable number of elements; `count` names the earlier field
    /// holding the element count. `capacity` is the element capacity the
    /// generated C buffer declares.
    Counted {
        element: Element,
        count: String,
        capacity: u16,
    },
    /// Bytes whose width depends on the value of the earlier `selector` field.
    Union {
        selector: String,
        variants: Vec<UnionVariant>,
    },
    /// An integer the sender may omit, together with every later member.
    Optional(Scalar),
    /// Trailing bytes whose length is the rest of the payload rather than an
    /// earlier member, up to `capacity` bytes.
    Trailing {
        capacity: u16,
    },
}

#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, DeserializeFromStr, SerializeDisplay,
)]
pub struct Field {
    pub name: String,
    pub ty: FieldType,
}

impl Field {
    pub fn new(name: impl Into<String>, ty: FieldType) -> Self {
        Self {
            name: name.into(),
            ty,
        }
    }
}

impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.name)?;
        match &self.ty {
            FieldType::Scalar(scalar) => f.write_str(scalar.name()),
            FieldType::Struct(name) => f.write_str(name),
            FieldType::Array { element, len } => write!(f, "[{element}; {len}]"),
            FieldType::Counted {
                element,
                count,
                capacity,
            } => write!(f, "[{element}; {count}] (capacity {capacity})"),
            FieldType::Union { selector, variants } => {
                write!(
                    f,
                    "union({selector}) {{ {} }}",
                    variants.iter().format(", ")
                )
            }
            FieldType::Optional(scalar) => write!(f, "{} (optional)", scalar.name()),
            FieldType::Trailing { capacity } => write!(f, "[u8] (capacity {capacity})"),
        }
    }
}

impl FromStr for Field {
    type Err = Error;

    fn from_str(source: &str) -> Result<Self, Error> {
        terminated(field, (multispace0, eof.context(expected("end of field"))))
            .parse(source)
            .map_err(|error| {
                Error::parse(format!(
                    "invalid field {source:?}: {} at {:?}",
                    error.inner(),
                    &source[error.offset()..]
                ))
            })
    }
}

/// Packed structures referenced by the layouts of one definition.
pub type Structs = BTreeMap<String, Vec<Field>>;

/// A layout extracted from the generated source, or the reason it could not
/// be derived without guessing.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(into = "LayoutRepr", try_from = "LayoutRepr")]
pub enum Layout {
    Fields(Vec<Field>),
    Unresolved(String),
}

impl Layout {
    pub fn fields(&self) -> Option<&[Field]> {
        match self {
            Self::Fields(fields) => Some(fields),
            Self::Unresolved(_) => None,
        }
    }

    /// Validate field references and compute the encoded size envelope.
    pub fn envelope(&self, structs: &Structs) -> Result<Option<Envelope>, Error> {
        match self {
            Self::Fields(fields) => envelope(fields, structs).map(Some),
            Self::Unresolved(_) => Ok(None),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum LayoutRepr {
    Fields(Vec<Field>),
    Unresolved(UnresolvedRepr),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnresolvedRepr {
    unresolved: String,
}

impl From<Layout> for LayoutRepr {
    fn from(layout: Layout) -> Self {
        match layout {
            Layout::Fields(fields) => Self::Fields(fields),
            Layout::Unresolved(unresolved) => Self::Unresolved(UnresolvedRepr { unresolved }),
        }
    }
}

impl TryFrom<LayoutRepr> for Layout {
    type Error = String;

    fn try_from(repr: LayoutRepr) -> Result<Self, String> {
        match repr {
            LayoutRepr::Fields(fields) => Ok(Self::Fields(fields)),
            LayoutRepr::Unresolved(UnresolvedRepr { unresolved })
                if unresolved.trim().is_empty() =>
            {
                Err("an unresolved layout must state why".to_owned())
            }
            LayoutRepr::Unresolved(UnresolvedRepr { unresolved }) => {
                Ok(Self::Unresolved(unresolved))
            }
        }
    }
}

/// Inclusive encoded size bounds of a layout in bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Envelope {
    pub min: usize,
    pub max: usize,
}

/// Fixed width of a structure, validating that it contains no variable parts.
pub fn struct_width(name: &str, structs: &Structs) -> Result<u16, Error> {
    let mut visiting = Vec::new();
    struct_width_inner(name, structs, &mut visiting)
}

fn struct_width_inner<'a>(
    name: &'a str,
    structs: &'a Structs,
    visiting: &mut Vec<&'a str>,
) -> Result<u16, Error> {
    if visiting.contains(&name) {
        return Err(Error::invalid(format!("structure {name} is recursive")));
    }
    let fields = structs
        .get(name)
        .ok_or_else(|| Error::invalid(format!("structure {name} is not defined")))?;
    visiting.push(name);
    let mut width = 0u16;
    for field in fields {
        let field_width = match &field.ty {
            FieldType::Scalar(scalar) => scalar.width(),
            FieldType::Struct(inner) => struct_width_inner(inner, structs, visiting)?,
            FieldType::Array { element, len } => element_width_inner(element, structs, visiting)?
                .checked_mul(*len)
                .ok_or_else(|| Error::invalid(format!("{name}.{} overflows", field.name)))?,
            _ => {
                visiting.pop();
                return Err(Error::invalid(format!(
                    "structure {name} field {} is not fixed-width",
                    field.name
                )));
            }
        };
        width = match width.checked_add(field_width) {
            Some(width) => width,
            None => {
                visiting.pop();
                return Err(Error::invalid(format!("structure {name} overflows")));
            }
        };
    }
    visiting.pop();
    Ok(width)
}

pub fn element_width(element: &Element, structs: &Structs) -> Result<u16, Error> {
    let mut visiting = Vec::new();
    element_width_inner(element, structs, &mut visiting)
}

fn element_width_inner<'a>(
    element: &'a Element,
    structs: &'a Structs,
    visiting: &mut Vec<&'a str>,
) -> Result<u16, Error> {
    match element {
        Element::Scalar(scalar) => Ok(scalar.width()),
        Element::Struct(name) => struct_width_inner(name, structs, visiting),
    }
}

fn envelope(fields: &[Field], structs: &Structs) -> Result<Envelope, Error> {
    let mut min = 0usize;
    let mut max = 0usize;
    let mut earlier: BTreeMap<&str, &FieldType> = BTreeMap::new();
    let mut optional: Option<&str> = None;
    let mut trailing: Option<&str> = None;
    for field in fields {
        if let Some(trailing) = trailing {
            return Err(Error::invalid(format!(
                "{} follows the trailing member {trailing}, which must end the layout",
                field.name
            )));
        }
        if let Some(optional) = optional
            && !matches!(field.ty, FieldType::Optional(_))
        {
            return Err(Error::invalid(format!(
                "{} follows the optional member {optional}, so it must be optional",
                field.name
            )));
        }
        let (field_min, field_max) = match &field.ty {
            FieldType::Scalar(scalar) => (scalar.width().into(), scalar.width().into()),
            FieldType::Struct(name) => {
                let width = struct_width(name, structs)?.into();
                (width, width)
            }
            FieldType::Array { element, len } => {
                let width = usize::from(element_width(element, structs)?) * usize::from(*len);
                (width, width)
            }
            FieldType::Counted {
                element,
                count,
                capacity,
            } => {
                require_scalar_reference(&earlier, &field.name, count)?;
                let width = usize::from(element_width(element, structs)?);
                (0, width * usize::from(*capacity))
            }
            FieldType::Union { selector, variants } => {
                require_scalar_reference(&earlier, &field.name, selector)?;
                if variants.is_empty() {
                    return Err(Error::invalid(format!("union {} is empty", field.name)));
                }
                for (index, variant) in variants.iter().enumerate() {
                    if variants[..index]
                        .iter()
                        .any(|earlier| earlier.tag == variant.tag)
                    {
                        return Err(Error::invalid(format!(
                            "union {} lists the variant for {} twice",
                            field.name,
                            variant
                                .tag
                                .map_or("every other value".to_owned(), |tag| tag.to_string())
                        )));
                    }
                }
                let widths = variants.iter().map(|variant| usize::from(variant.width));
                (widths.clone().min().unwrap_or(0), widths.max().unwrap_or(0))
            }
            FieldType::Optional(scalar) => {
                optional = Some(&field.name);
                (0, scalar.width().into())
            }
            FieldType::Trailing { capacity } => {
                trailing = Some(&field.name);
                (0, usize::from(*capacity))
            }
        };
        if earlier.insert(&field.name, &field.ty).is_some() {
            return Err(Error::invalid(format!("duplicate field {}", field.name)));
        }
        min += field_min;
        max += field_max;
    }
    Ok(Envelope { min, max })
}

fn require_scalar_reference(
    earlier: &BTreeMap<&str, &FieldType>,
    field: &str,
    reference: &str,
) -> Result<(), Error> {
    match earlier.get(reference) {
        Some(FieldType::Scalar(scalar)) if !scalar.is_signed() => Ok(()),
        Some(_) => Err(Error::invalid(format!(
            "{field} refers to {reference}, which is not an unsigned integer"
        ))),
        None => Err(Error::invalid(format!(
            "{field} refers to {reference}, which is not an earlier field"
        ))),
    }
}

/// One field of the notation, `name: type`.
fn field(input: &mut &str) -> ModalResult<Field> {
    separated_pair(
        identifier,
        punct(":"),
        alt((array, union, scalar_or_struct)),
    )
    .map(|(name, ty)| Field::new(name, ty))
    .parse_next(input)
}

/// `[element; len]`, `[element; count] (capacity n)`, or `[u8] (capacity n)`.
fn array(input: &mut &str) -> ModalResult<FieldType> {
    punct("[").parse_next(input)?;
    let elem = cut_err(element).parse_next(input)?;
    if opt(punct(";")).parse_next(input)?.is_none() {
        if elem != Element::Scalar(Scalar::U8) {
            return cut_err(punct(";"))
                .map(|_| unreachable!())
                .parse_next(input);
        }
        cut_err(punct("]")).parse_next(input)?;
        let capacity = cut_err(delimited(
            (punct("("), punct("capacity")),
            integer,
            punct(")"),
        ))
        .parse_next(input)?;
        return Ok(FieldType::Trailing { capacity });
    }
    let count = cut_err(terminated(word, punct("]"))).parse_next(input)?;
    if let Ok(len) = count.parse() {
        return Ok(FieldType::Array { element: elem, len });
    }
    let capacity = cut_err(delimited(
        (punct("("), punct("capacity")),
        integer,
        punct(")"),
    ))
    .parse_next(input)?;
    Ok(FieldType::Counted {
        element: elem,
        count: count.to_owned(),
        capacity,
    })
}

/// `union(selector) { tag => width, ..., _ => width }`.
fn union(input: &mut &str) -> ModalResult<FieldType> {
    (punct("union"), punct("(")).parse_next(input)?;
    let (selector, variants) = cut_err(separated_pair(
        identifier,
        punct(")"),
        delimited(punct("{"), separated(1.., variant, punct(",")), punct("}")),
    ))
    .parse_next(input)?;
    Ok(FieldType::Union {
        selector: selector.to_owned(),
        variants,
    })
}

/// `tag => width`, or `_ => width` for every other selector value.
fn variant(input: &mut &str) -> ModalResult<UnionVariant> {
    separated_pair(
        alt((punct("_").value(None), integer.map(Some))),
        punct("=>"),
        integer,
    )
    .map(|(tag, width)| UnionVariant { tag, width })
    .parse_next(input)
}

/// `scalar`, `scalar (optional)`, or `Struct_t`.
fn scalar_or_struct(input: &mut &str) -> ModalResult<FieldType> {
    Ok(match element.parse_next(input)? {
        Element::Scalar(scalar) => {
            match opt((punct("("), punct("optional"), punct(")"))).parse_next(input)? {
                Some(_) => FieldType::Optional(scalar),
                None => FieldType::Scalar(scalar),
            }
        }
        Element::Struct(name) => FieldType::Struct(name),
    })
}

fn element(input: &mut &str) -> ModalResult<Element> {
    identifier
        .map(|name| {
            Scalar::from_name(name)
                .map_or_else(|| Element::Struct(name.to_owned()), Element::Scalar)
        })
        .parse_next(input)
}

fn identifier<'s>(input: &mut &'s str) -> ModalResult<&'s str> {
    word.verify(|word: &str| !word.starts_with(|c: char| c.is_ascii_digit()))
        .context(expected("an identifier"))
        .parse_next(input)
}

fn integer<T: FromStr>(input: &mut &str) -> ModalResult<T> {
    word.parse_to()
        .context(expected("an integer"))
        .parse_next(input)
}

fn word<'s>(input: &mut &'s str) -> ModalResult<&'s str> {
    preceded(
        multispace0,
        take_while(1.., |c: char| c.is_ascii_alphanumeric() || c == '_'),
    )
    .parse_next(input)
}

/// A punctuation token or keyword, after any whitespace.
fn punct<'s>(token: &'static str) -> impl ModalParser<&'s str, &'s str, ContextError> {
    preceded(multispace0, token)
        .context(StrContext::Expected(StrContextValue::StringLiteral(token)))
}

fn expected(description: &'static str) -> StrContext {
    StrContext::Expected(StrContextValue::Description(description))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(source: &str) -> Field {
        let field: Field = source.parse().unwrap();
        assert_eq!(field.to_string(), source, "notation must round-trip");
        field
    }

    #[test]
    fn notation_round_trips_every_field_type() {
        assert_eq!(field("Status: u8").ty, FieldType::Scalar(Scalar::U8));
        assert_eq!(field("RSSI: i8").ty, FieldType::Scalar(Scalar::I8));
        field("Direct_Address: [u8; 6]");
        field("Entry: Adv_Set_t");
        field("Adv_Set: [Adv_Set_t; Number_of_Sets] (capacity 63)");
        field("Service_UUID: union(Service_UUID_Type) { 1 => 2, 2 => 16 }");
        field("Include_UUID: union(Include_UUID_Type) { 2 => 16, _ => 2 }");
        assert_eq!(
            field("fw_src_add: u32 (optional)").ty,
            FieldType::Optional(Scalar::U32)
        );
        assert_eq!(
            field("p_param: [u8] (capacity 255)").ty,
            FieldType::Trailing { capacity: 255 }
        );
    }

    #[test]
    fn notation_rejects_malformed_fields() {
        for source in [
            "Status u8",
            "Status: u8 trailing",
            "Data: [u8; Len]",
            "Data: [u8; Len] (capacity x)",
            "Data: [u8]",
            "Data: [u16] (capacity 4)",
            "1st: u8",
            "Uuid: union(Type) { }",
            "Entry: Adv_Set_t (optional)",
            "Address: u32 (capacity 4)",
        ] {
            assert!(source.parse::<Field>().is_err(), "{source}");
        }
    }

    #[test]
    fn envelopes_follow_references() {
        let structs = Structs::from([(
            "Adv_Set_t".to_owned(),
            vec![field("Handle: u8"), field("Duration: u16")],
        )]);
        let layout = Layout::Fields(vec![
            field("Enable: u8"),
            field("Number_of_Sets: u8"),
            field("Adv_Set: [Adv_Set_t; Number_of_Sets] (capacity 84)"),
        ]);
        assert_eq!(
            layout.envelope(&structs).unwrap(),
            Some(Envelope {
                min: 2,
                max: 2 + 3 * 84
            })
        );

        let dangling = Layout::Fields(vec![field("Data: [u8; Len] (capacity 4)")]);
        assert!(dangling.envelope(&structs).is_err());
        let undefined = Layout::Fields(vec![field("Entry: Missing_t")]);
        assert!(undefined.envelope(&structs).is_err());
        let optional = Layout::Fields(vec![
            field("Mode: u8"),
            field("Source: u32 (optional)"),
            field("Destination: u32 (optional)"),
        ]);
        assert_eq!(
            optional.envelope(&structs).unwrap(),
            Some(Envelope { min: 1, max: 9 })
        );
        let required_after_optional =
            Layout::Fields(vec![field("Source: u32 (optional)"), field("Mode: u8")]);
        assert!(required_after_optional.envelope(&structs).is_err());
        let counted_by_optional = Layout::Fields(vec![
            field("Len: u8 (optional)"),
            field("Data: [u8; Len] (capacity 4)"),
        ]);
        assert!(counted_by_optional.envelope(&structs).is_err());

        let trailing = Layout::Fields(vec![
            field("Mode: u8"),
            field("p_param: [u8] (capacity 255)"),
        ]);
        assert_eq!(
            trailing.envelope(&structs).unwrap(),
            Some(Envelope { min: 1, max: 256 })
        );
        let after_trailing = Layout::Fields(vec![
            field("p_param: [u8] (capacity 255)"),
            field("Mode: u8"),
        ]);
        assert!(after_trailing.envelope(&structs).is_err());
        let trailing_after_optional = Layout::Fields(vec![
            field("Source: u32 (optional)"),
            field("p_param: [u8] (capacity 255)"),
        ]);
        assert!(trailing_after_optional.envelope(&structs).is_err());

        assert_eq!(
            Layout::Unresolved("pointer field".into())
                .envelope(&structs)
                .unwrap(),
            None
        );
    }
}
