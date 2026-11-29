//! C ABI signatures of STM32CubeWBA's direct BLE stack functions.
//!
//! Each command on STM32WBA is implemented by a C function in the prebuilt
//! BLE stack library: declared in `auto/ble_*.h` with a lowercase symbol on
//! releases before 1.4.0, and in `auto/ble_raw_api.h` with an uppercase
//! symbol from 1.4.0 on. Every command function returns `tBleStatus` (`u8`).
//!
//! Each parameter is written in a small notation matching [`crate::layout`]:
//!
//! ```text
//! Service_UUID_Type: u8
//! Service_UUID: *const Service_UUID_t
//! Service_Handle: *mut u16
//! ```

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use winnow::ascii::multispace0;
use winnow::combinator::{alt, cut_err, eof, preceded, separated_pair, terminated};
use winnow::error::{ContextError, StrContext, StrContextValue};
use winnow::prelude::*;
use winnow::token::take_while;

use crate::{Completion, Element, Error, FieldType, Layout, ReleaseRange, Scalar};

/// What a C pointer parameter in a direct stack function points to.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DirectPointee {
    Scalar(Scalar),
    /// A typedef'd packed structure or union.
    Record(String),
}

impl fmt::Display for DirectPointee {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scalar(scalar) => f.write_str(scalar.name()),
            Self::Record(name) => f.write_str(name),
        }
    }
}

/// The C ABI type of one parameter of a direct stack function.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DirectType {
    Scalar(Scalar),
    ConstPtr(DirectPointee),
    MutPtr(DirectPointee),
}

impl fmt::Display for DirectType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scalar(scalar) => f.write_str(scalar.name()),
            Self::ConstPtr(pointee) => write!(f, "*const {pointee}"),
            Self::MutPtr(pointee) => write!(f, "*mut {pointee}"),
        }
    }
}

/// One parameter of a direct stack function, written `"Name: Type"`.
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, DeserializeFromStr, SerializeDisplay,
)]
pub struct DirectParam {
    pub name: String,
    pub ty: DirectType,
}

impl DirectParam {
    pub fn new(name: impl Into<String>, ty: DirectType) -> Self {
        Self {
            name: name.into(),
            ty,
        }
    }
}

impl fmt::Display for DirectParam {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.ty)
    }
}

impl FromStr for DirectParam {
    type Err = Error;

    fn from_str(source: &str) -> Result<Self, Error> {
        terminated(
            direct_param,
            (multispace0, eof.context(expected("end of direct parameter"))),
        )
        .parse(source)
        .map_err(|error| {
            Error::parse(format!(
                "invalid direct parameter {source:?}: {} at {:?}",
                error.inner(),
                &source[error.offset()..]
            ))
        })
    }
}

/// The C ABI signature of a command function in one release snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotDirect {
    /// The exported C symbol name of the stack function.
    pub symbol: String,
    pub params: Vec<DirectParam>,
}

/// The C ABI signature of a command function over a range of releases.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DirectSignature {
    pub releases: ReleaseRange,
    /// The exported C symbol name of the stack function.
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<DirectParam>,
}

/// Check that a signature names a valid C symbol and distinct valid parameters.
pub(crate) fn validate_signature(signature: &DirectSignature) -> Result<(), Error> {
    if !is_c_identifier(&signature.symbol) {
        return Err(Error::invalid(format!(
            "direct symbol {:?} is not a valid C identifier",
            signature.symbol
        )));
    }
    let mut seen = BTreeSet::new();
    for param in &signature.params {
        if !is_c_identifier(&param.name) {
            return Err(Error::invalid(format!(
                "direct parameter {:?} is not a valid C identifier",
                param.name
            )));
        }
        if !seen.insert(&param.name) {
            return Err(Error::invalid(format!(
                "direct parameter {} is listed twice",
                param.name
            )));
        }
        match &param.ty {
            DirectType::ConstPtr(DirectPointee::Record(name))
            | DirectType::MutPtr(DirectPointee::Record(name))
                if !is_c_identifier(name) =>
            {
                return Err(Error::invalid(format!(
                    "direct parameter {} names invalid record type {name:?}",
                    param.name
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Check that `signature`'s C parameters agree with a command's resolved
/// parameter and return wire layouts.
///
/// Unresolved layouts cannot be fully checked, though resolved inputs are still
/// verified against the leading parameters of `signature` when returns are
/// unresolved.
pub fn validate_against_layout(
    signature: &DirectSignature,
    completion: Completion,
    params: &Layout,
    returns: Option<&Layout>,
) -> Result<(), Error> {
    let Layout::Fields(inputs) = params else {
        return Ok(());
    };
    if signature.params.len() < inputs.len() {
        return Err(Error::invalid(format!(
            "direct function {} takes {} parameters, fewer than the {} command parameters",
            signature.symbol,
            signature.params.len(),
            inputs.len()
        )));
    }
    for (index, (field, direct)) in inputs.iter().zip(&signature.params).enumerate() {
        if direct.name != field.name {
            return Err(Error::invalid(format!(
                "direct parameter {} of {} is `{}`, expected `{}`",
                index + 1,
                signature.symbol,
                direct.name,
                field.name
            )));
        }
        if !matches_input(&field.ty, &direct.ty) {
            return Err(Error::invalid(format!(
                "direct parameter `{direct}` of {} does not match input layout `{field}`",
                signature.symbol
            )));
        }
    }

    let trailing = &signature.params[inputs.len()..];
    match (completion, returns) {
        (Completion::CommandStatus, _) => {
            if !trailing.is_empty() {
                return Err(Error::invalid(format!(
                    "Command Status direct function {} has {} unexpected trailing parameter(s)",
                    signature.symbol,
                    trailing.len()
                )));
            }
        }
        (Completion::CommandComplete, Some(Layout::Unresolved(_)) | None) => {}
        (Completion::CommandComplete, Some(Layout::Fields(outputs))) => {
            let [status, after_status @ ..] = outputs.as_slice() else {
                return Err(Error::invalid(format!(
                    "direct function {} has empty return layout",
                    signature.symbol
                )));
            };
            if status.name != "Status" || status.ty != FieldType::Scalar(Scalar::U8) {
                return Err(Error::invalid(format!(
                    "direct function {} return layout does not start with Status: u8",
                    signature.symbol
                )));
            }
            let mut non_echoed = Vec::new();
            for output in after_status {
                if let Some(input) = inputs.iter().find(|input| input.name == output.name) {
                    if input.ty != output.ty {
                        return Err(Error::invalid(format!(
                            "echoed return `{output}` of {} disagrees with input `{input}`",
                            signature.symbol
                        )));
                    }
                } else {
                    non_echoed.push(output);
                }
            }
            if trailing.len() != non_echoed.len() {
                return Err(Error::invalid(format!(
                    "direct function {} has {} output parameter(s), expected {}",
                    signature.symbol,
                    trailing.len(),
                    non_echoed.len()
                )));
            }
            for (index, (field, direct)) in non_echoed.iter().zip(trailing).enumerate() {
                if direct.name != field.name {
                    return Err(Error::invalid(format!(
                        "direct output parameter {} of {} is `{}`, expected `{}`",
                        index + 1,
                        signature.symbol,
                        direct.name,
                        field.name
                    )));
                }
                if !matches_output(&field.ty, &direct.ty) {
                    return Err(Error::invalid(format!(
                        "direct output parameter `{direct}` of {} does not match return layout `{field}`",
                        signature.symbol
                    )));
                }
            }
        }
    }
    Ok(())
}

fn matches_input(field: &FieldType, direct: &DirectType) -> bool {
    match (field, direct) {
        (FieldType::Scalar(s), DirectType::Scalar(d)) => s == d,
        (FieldType::Struct(name), DirectType::ConstPtr(DirectPointee::Record(record))) => {
            name == record
        }
        (
            FieldType::Array {
                element: Element::Scalar(s),
                ..
            }
            | FieldType::Counted {
                element: Element::Scalar(s),
                ..
            },
            DirectType::ConstPtr(DirectPointee::Scalar(d)),
        ) => s == d,
        (
            FieldType::Array {
                element: Element::Struct(name),
                ..
            }
            | FieldType::Counted {
                element: Element::Struct(name),
                ..
            },
            DirectType::ConstPtr(DirectPointee::Record(record)),
        ) => name == record,
        (FieldType::Union { .. }, DirectType::ConstPtr(DirectPointee::Record(_))) => true,
        _ => false,
    }
}

fn matches_output(field: &FieldType, direct: &DirectType) -> bool {
    match (field, direct) {
        (FieldType::Scalar(s), DirectType::MutPtr(DirectPointee::Scalar(d))) => s == d,
        (FieldType::Struct(name), DirectType::MutPtr(DirectPointee::Record(record))) => {
            name == record
        }
        (
            FieldType::Array {
                element: Element::Scalar(s),
                ..
            }
            | FieldType::Counted {
                element: Element::Scalar(s),
                ..
            },
            DirectType::MutPtr(DirectPointee::Scalar(d)),
        ) => s == d,
        (
            FieldType::Array {
                element: Element::Struct(name),
                ..
            }
            | FieldType::Counted {
                element: Element::Struct(name),
                ..
            },
            DirectType::MutPtr(DirectPointee::Record(record)),
        ) => name == record,
        _ => false,
    }
}

fn is_c_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {
            chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

fn direct_param(input: &mut &str) -> ModalResult<DirectParam> {
    separated_pair(identifier, punct(":"), direct_type)
        .map(|(name, ty)| DirectParam::new(name, ty))
        .parse_next(input)
}

fn direct_type(input: &mut &str) -> ModalResult<DirectType> {
    alt((const_ptr, mut_ptr, scalar_type)).parse_next(input)
}

fn const_ptr(input: &mut &str) -> ModalResult<DirectType> {
    preceded((punct("*"), punct("const")), cut_err(pointee))
        .map(DirectType::ConstPtr)
        .parse_next(input)
}

fn mut_ptr(input: &mut &str) -> ModalResult<DirectType> {
    preceded((punct("*"), punct("mut")), cut_err(pointee))
        .map(DirectType::MutPtr)
        .parse_next(input)
}

fn scalar_type(input: &mut &str) -> ModalResult<DirectType> {
    identifier
        .verify_map(Scalar::from_name)
        .context(expected("a scalar type"))
        .map(DirectType::Scalar)
        .parse_next(input)
}

fn pointee(input: &mut &str) -> ModalResult<DirectPointee> {
    identifier
        .map(|name| {
            Scalar::from_name(name)
                .map_or_else(|| DirectPointee::Record(name.to_owned()), DirectPointee::Scalar)
        })
        .parse_next(input)
}

fn identifier<'s>(input: &mut &'s str) -> ModalResult<&'s str> {
    preceded(
        multispace0,
        take_while(1.., |c: char| c.is_ascii_alphanumeric() || c == '_'),
    )
    .verify(|word: &str| !word.starts_with(|c: char| c.is_ascii_digit()))
    .context(expected("an identifier"))
    .parse_next(input)
}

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

    fn param(source: &str) -> DirectParam {
        let param: DirectParam = source.parse().unwrap();
        assert_eq!(param.to_string(), source, "notation must round-trip");
        param
    }

    fn fields(list: &[&str]) -> Layout {
        Layout::Fields(list.iter().map(|s| s.parse().unwrap()).collect())
    }

    #[test]
    fn notation_round_trips_every_direct_type() {
        assert_eq!(
            param("Service_UUID_Type: u8").ty,
            DirectType::Scalar(Scalar::U8)
        );
        assert_eq!(
            param("Connection_Handle: u16").ty,
            DirectType::Scalar(Scalar::U16)
        );
        assert_eq!(
            param("Peer_Address: *const u8").ty,
            DirectType::ConstPtr(DirectPointee::Scalar(Scalar::U8))
        );
        assert_eq!(
            param("Service_UUID: *const Service_UUID_t").ty,
            DirectType::ConstPtr(DirectPointee::Record("Service_UUID_t".into()))
        );
        assert_eq!(
            param("Service_Handle: *mut u16").ty,
            DirectType::MutPtr(DirectPointee::Scalar(Scalar::U16))
        );
        assert_eq!(
            param("Bonded_Device_Entry: *mut Bonded_Device_Entry_t").ty,
            DirectType::MutPtr(DirectPointee::Record("Bonded_Device_Entry_t".into()))
        );
    }

    #[test]
    fn notation_rejects_malformed_params() {
        for source in [
            "Mode u8",
            "Mode: u8 trailing",
            "Mode: Service_UUID_t",
            "Mode: *u8",
            "Mode: *const",
            "1st: u8",
        ] {
            assert!(source.parse::<DirectParam>().is_err(), "{source}");
        }
    }

    #[test]
    fn layout_validation_accepts_matching_inputs_outputs_unions_and_echoes() {
        let sig = DirectSignature {
            releases: "1.4.0..=1.10.0".parse().unwrap(),
            symbol: "ACI_GATT_ADD_SERVICE".into(),
            params: vec![
                param("Service_UUID_Type: u8"),
                param("Service_UUID: *const Service_UUID_t"),
                param("Service_Type: u8"),
                param("Max_Attribute_Records: u8"),
                param("Service_Handle: *mut u16"),
            ],
        };
        let params = fields(&[
            "Service_UUID_Type: u8",
            "Service_UUID: union(Service_UUID_Type) { 1 => 2, 2 => 16 }",
            "Service_Type: u8",
            "Max_Attribute_Records: u8",
        ]);
        let returns = fields(&["Status: u8", "Service_Handle: u16"]);
        validate_against_layout(&sig, Completion::CommandComplete, &params, Some(&returns))
            .unwrap();

        // Echoed input parameter is omitted from the C parameter list.
        let echoed = DirectSignature {
            releases: "1.4.0..=1.10.0".parse().unwrap(),
            symbol: "ACI_GAP_GET_OOB_DATA".into(),
            params: vec![
                param("OOB_Data_Type: u8"),
                param("Address_Type: *mut u8"),
                param("Address: *mut u8"),
                param("OOB_Data_Len: *mut u8"),
                param("OOB_Data: *mut u8"),
            ],
        };
        let params = fields(&["OOB_Data_Type: u8"]);
        let returns = fields(&[
            "Status: u8",
            "Address_Type: u8",
            "Address: [u8; 6]",
            "OOB_Data_Type: u8",
            "OOB_Data_Len: u8",
            "OOB_Data: [u8; 16]",
        ]);
        validate_against_layout(
            &echoed,
            Completion::CommandComplete,
            &params,
            Some(&returns),
        )
        .unwrap();
    }

    #[test]
    fn layout_validation_rejects_abi_mismatches() {
        let base = DirectSignature {
            releases: "1.4.0..=1.10.0".parse().unwrap(),
            symbol: "ACI_TEST".into(),
            params: vec![param("Handle: u16"), param("Value: *mut u8")],
        };
        let params = fields(&["Handle: u16"]);
        let returns = fields(&["Status: u8", "Value: u8"]);
        validate_against_layout(&base, Completion::CommandComplete, &params, Some(&returns))
            .unwrap();

        // Wrong scalar width on input.
        let mut wrong_width = base.clone();
        wrong_width.params[0] = param("Handle: u8");
        assert!(
            validate_against_layout(
                &wrong_width,
                Completion::CommandComplete,
                &params,
                Some(&returns)
            )
            .is_err()
        );

        // Const pointer where mut pointer is required for output.
        let mut const_out = base.clone();
        const_out.params[1] = param("Value: *const u8");
        assert!(
            validate_against_layout(
                &const_out,
                Completion::CommandComplete,
                &params,
                Some(&returns)
            )
            .is_err()
        );

        // Mut pointer on input.
        let mut mut_in = base.clone();
        mut_in.params[0] = param("Handle: *mut u16");
        assert!(
            validate_against_layout(&mut_in, Completion::CommandComplete, &params, Some(&returns))
                .is_err()
        );

        // Command Status with trailing output parameter.
        assert!(
            validate_against_layout(&base, Completion::CommandStatus, &params, None).is_err()
        );
    }
}
