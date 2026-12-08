//! The values a member may take, as the generated headers document them.
//!
//! Each `@param` block of a generated header may list its values after
//! `Values:`, or its bits after `Flags:`:
//!
//! ```text
//! @param Advertising_Interval_Min Minimum advertising interval.
//!        Time = N * 0.625 ms.
//!        Values:
//!        - 0x0020 (20.000 ms)  ... 0x4000 (10240.000 ms)
//! ```
//!
//! The catalog records each list with the releases documenting it, one item
//! per line of the list, written the way the header writes the value:
//!
//! ```text
//! 0x00: ADV_IND (Connectable undirected advertising)
//! 0x0020..=0x4000
//! -127..=20: Tx power
//! ```
//!
//! A time member's unit is derived from the durations the list writes next to
//! its values, such as `(20.000 ms)` for 0x0020, and must agree with every one
//! of them.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Element, Error, FieldType, Layout, Platform, Profile, ReleaseRange, Scalar};

/// One documented value, or an inclusive range of them, with its label.
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, DeserializeFromStr, SerializeDisplay,
)]
pub struct DomainItem {
    pub first: i64,
    pub last: i64,
    /// Hexadecimal digits the header writes the value with, or `None` for a
    /// decimal value.
    pub hex_digits: Option<u8>,
    pub label: Option<String>,
}

impl DomainItem {
    /// The length of the data at this value, as a label such as
    /// `Static Random Address; 6 bytes` ends.
    pub fn length(&self) -> Option<u16> {
        let label = self.label.as_deref()?;
        let (_, last) = label.rsplit_once("; ")?;
        let count = last
            .strip_suffix(" bytes")
            .or_else(|| last.strip_suffix(" byte"))?;
        count.parse().ok()
    }

    fn write_value(&self, f: &mut fmt::Formatter<'_>, value: i64) -> fmt::Result {
        match self.hex_digits {
            Some(digits) => write!(f, "0x{value:0width$X}", width = usize::from(digits)),
            None => write!(f, "{value}"),
        }
    }
}

impl fmt::Display for DomainItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_value(f, self.first)?;
        if self.last != self.first {
            f.write_str("..=")?;
            self.write_value(f, self.last)?;
        }
        if let Some(label) = &self.label {
            write!(f, ": {label}")?;
        }
        Ok(())
    }
}

/// A value written in hexadecimal (`0x0020`) or decimal (`-127`), with the
/// hexadecimal digits it was written with.
pub fn parse_value(text: &str) -> Option<(i64, Option<u8>)> {
    match text.strip_prefix("0x") {
        Some(digits) if !digits.is_empty() && digits.len() <= 16 => {
            let value = u64::from_str_radix(digits, 16).ok()?;
            let upper = digits
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
            let value = i64::try_from(value).ok()?;
            upper.then_some((value, Some(digits.len() as u8)))
        }
        Some(_) => None,
        None => text.parse().ok().map(|value| (value, None)),
    }
}

impl FromStr for DomainItem {
    type Err = Error;

    fn from_str(source: &str) -> Result<Self, Error> {
        let error = || Error::parse(format!("invalid domain item {source:?}"));
        let (values, label) = match source.split_once(": ") {
            Some((values, label)) => (values, Some(label.to_owned())),
            None => (source, None),
        };
        let (first, last) = match values.split_once("..=") {
            Some((first, last)) => (first, Some(last)),
            None => (values, None),
        };
        let (first, digits) = parse_value(first).ok_or_else(error)?;
        let last = match last {
            Some(last) => match parse_value(last).ok_or_else(error)? {
                (value, last_digits) if last_digits.is_some() == digits.is_some() => value,
                _ => return Err(error()),
            },
            None => first,
        };
        let item = Self {
            first,
            last,
            hex_digits: digits,
            label,
        };
        if item.first > item.last || item.to_string() != source {
            return Err(error());
        }
        Ok(item)
    }
}

/// Whether a list gives the values of a member or the bits of a bitmap.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DomainKind {
    Values,
    Flags,
}

/// The documented values of one member.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Domain {
    pub kind: DomainKind,
    pub items: Vec<DomainItem>,
    /// The duration of one unit in microseconds, for a time member.
    pub unit_us: Option<u32>,
}

/// The documented values of one member over a range of releases.
///
/// Written as a table with `values` or `flags`, `unit_us` for a time member,
/// and `returned = true` for a return parameter.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(into = "MemberDomainRepr", try_from = "MemberDomainRepr")]
pub struct MemberDomain {
    pub releases: ReleaseRange,
    pub member: String,
    /// Whether the member is a return parameter rather than a parameter.
    pub returned: bool,
    pub domain: Domain,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberDomainRepr {
    releases: ReleaseRange,
    member: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    returned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    values: Option<Vec<DomainItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    flags: Option<Vec<DomainItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit_us: Option<u32>,
}

impl From<MemberDomain> for MemberDomainRepr {
    fn from(member: MemberDomain) -> Self {
        let (values, flags) = split_items(&member.domain);
        Self {
            releases: member.releases,
            member: member.member,
            returned: member.returned,
            values,
            flags,
            unit_us: member.domain.unit_us,
        }
    }
}

impl TryFrom<MemberDomainRepr> for MemberDomain {
    type Error = String;

    fn try_from(repr: MemberDomainRepr) -> Result<Self, String> {
        let domain = join_items(&repr.member, repr.values, repr.flags, repr.unit_us)?;
        Ok(Self {
            releases: repr.releases,
            member: repr.member,
            returned: repr.returned,
            domain,
        })
    }
}

/// The documented values of one field of a C structure over a range of
/// releases, from the field's comment in `ble_types.h`.
///
/// Written as a table naming the `structure` and its `member`, with `values`
/// or `flags`, and `unit_us` for a time member.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(into = "StructDomainRepr", try_from = "StructDomainRepr")]
pub struct StructDomain {
    pub releases: ReleaseRange,
    /// The C name of the structure, such as `Adv_Set_t`.
    pub structure: String,
    pub member: String,
    pub domain: Domain,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StructDomainRepr {
    releases: ReleaseRange,
    structure: String,
    member: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    values: Option<Vec<DomainItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    flags: Option<Vec<DomainItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit_us: Option<u32>,
}

impl From<StructDomain> for StructDomainRepr {
    fn from(field: StructDomain) -> Self {
        let (values, flags) = split_items(&field.domain);
        Self {
            releases: field.releases,
            structure: field.structure,
            member: field.member,
            values,
            flags,
            unit_us: field.domain.unit_us,
        }
    }
}

impl TryFrom<StructDomainRepr> for StructDomain {
    type Error = String;

    fn try_from(repr: StructDomainRepr) -> Result<Self, String> {
        let member = format!("{}.{}", repr.structure, repr.member);
        let domain = join_items(&member, repr.values, repr.flags, repr.unit_us)?;
        Ok(Self {
            releases: repr.releases,
            structure: repr.structure,
            member: repr.member,
            domain,
        })
    }
}

type Items = Option<Vec<DomainItem>>;

/// A domain's items as the `values` or the `flags` it is written with.
fn split_items(domain: &Domain) -> (Items, Items) {
    let items = Some(domain.items.clone());
    match domain.kind {
        DomainKind::Values => (items, None),
        DomainKind::Flags => (None, items),
    }
}

/// The domain written with exactly one of `values` or `flags`.
fn join_items(
    member: &str,
    values: Items,
    flags: Items,
    unit_us: Option<u32>,
) -> Result<Domain, String> {
    let (kind, items) = match (values, flags) {
        (Some(items), None) => (DomainKind::Values, items),
        (None, Some(items)) => (DomainKind::Flags, items),
        _ => {
            return Err(format!(
                "domain of {member} must set exactly one of `values` or `flags`"
            ));
        }
    };
    Ok(Domain {
        kind,
        items,
        unit_us,
    })
}

/// The inclusive range of values a scalar holds.
fn scalar_range(scalar: Scalar) -> (i64, i64) {
    match scalar {
        Scalar::I8 => (i64::from(i8::MIN), i64::from(i8::MAX)),
        Scalar::I16 => (i64::from(i16::MIN), i64::from(i16::MAX)),
        Scalar::I32 => (i64::from(i32::MIN), i64::from(i32::MAX)),
        Scalar::I64 => (i64::MIN, i64::MAX),
        Scalar::U8 => (0, i64::from(u8::MAX)),
        Scalar::U16 => (0, i64::from(u16::MAX)),
        Scalar::U32 => (0, i64::from(u32::MAX)),
        Scalar::U64 => (0, i64::MAX),
    }
}

/// The value range a wire member can hold (including the signed two's-complement
/// reading headers use for unsigned bytes like dBm levels), or `None` if `ty` is
/// not an integer, an up-to-8-byte array, or an integer array.
pub fn value_range(ty: &FieldType) -> Option<(i64, i64)> {
    value_range_and_name(ty).map(|(min, max, _)| (min, max))
}

fn value_range_and_name(ty: &FieldType) -> Option<(i64, i64, String)> {
    // A byte array of up to 8 bytes, such as an event mask, is a
    // little-endian integer on the wire.
    let (min, max, type_name) = match ty {
        FieldType::Scalar(scalar) | FieldType::Optional(scalar) => {
            let (min, max) = scalar_range(*scalar);
            (min, max, scalar.name().to_owned())
        }
        FieldType::Array {
            element: Element::Scalar(Scalar::U8),
            len: len @ 1..=8,
        } => {
            let max = if *len == 8 {
                i64::MAX
            } else {
                (1i64 << (8 * u32::from(*len))) - 1
            };
            (0, max, format!("[u8; {len}]"))
        }
        // The values of any other array of integers are those of each element.
        FieldType::Array {
            element: Element::Scalar(scalar),
            ..
        }
        | FieldType::Counted {
            element: Element::Scalar(scalar),
            ..
        } => {
            let (min, max) = scalar_range(*scalar);
            (min, max, format!("{} element", scalar.name()))
        }
        FieldType::Trailing { .. } => {
            let (min, max) = scalar_range(Scalar::U8);
            (min, max, "u8 element".to_owned())
        }
        _ => return None,
    };
    // Headers document some unsigned members, such as a transmit power in
    // dBm, with negative values: the byte's two's-complement reading.
    let min = if min == 0 && max < i64::MAX {
        -(max + 1) / 2
    } else {
        min
    };
    Some((min, max, type_name))
}

/// A domain belongs to an integer member of the layout, or to an array of
/// integers whose every element it constrains, lists distinct items
/// in ascending order, holds only values the member can encode, and, for
/// flags, lists single bits or a named zero. The domain of an unresolved
/// layout is checked against the annotation supplying it.
pub(crate) fn validate_domain(layout: &Layout, domain: &MemberDomain) -> Result<(), Error> {
    let member = &domain.member;
    let Layout::Fields(fields) = layout else {
        return Ok(());
    };
    let Some(field) = fields.iter().find(|field| field.name == *member) else {
        return Err(Error::invalid(format!(
            "{member} has a domain, but is not a member"
        )));
    };
    let Some((min, max, type_name)) = value_range_and_name(&field.ty) else {
        return Err(Error::invalid(format!(
            "{member} has a domain, but is not an integer"
        )));
    };
    let items = &domain.domain.items;
    if items.is_empty() {
        return Err(Error::invalid(format!("{member} has an empty domain")));
    }
    for item in items {
        if item.first < min || item.last > max {
            return Err(Error::invalid(format!(
                "{member} documents {item}, which a {type_name} cannot hold"
            )));
        }
        if domain.domain.kind == DomainKind::Flags
            && (item.first != item.last
                || item.first < 0
                || (item.first != 0 && item.first & (item.first - 1) != 0))
        {
            return Err(Error::invalid(format!(
                "{member} documents the flag {item}, which is not a single bit"
            )));
        }
    }
    // Items may overlap: some lists depend on the stack profile, such as
    // `0x00 ... 0x25: for BO variant` and `0x00 ... 0xFF: otherwise`.
    if items.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(Error::invalid(format!(
            "{member} documents values out of order or twice"
        )));
    }
    if domain.domain.unit_us == Some(0) {
        return Err(Error::invalid(format!("{member} has a zero unit")));
    }
    // Every condition a label states must be one the catalog interprets.
    for profile in Profile::ALL {
        domain
            .domain
            .items(profile)
            .map_err(|error| Error::invalid(format!("{member}: {error}")))?;
    }
    Ok(())
}

/// The platform a phrase such as `only for STM32WB` names, if it ends right
/// after the name, as in `(only for STM32WB)` or `with STM32WBA`.
fn platform_after(label: &str, phrase: &str) -> Option<Platform> {
    let rest = &label[label.find(phrase)? + phrase.len()..];
    let rest = rest.strip_prefix(" STM32WB")?;
    let (platform, rest) = match rest.strip_prefix('A') {
        Some(rest) => (Platform::Stm32wba, rest),
        None => (Platform::Stm32wb, rest),
    };
    rest.chars()
        .next()
        .is_none_or(|next| !next.is_ascii_alphanumeric() && next != ' ')
        .then_some(platform)
}

/// The profiles a phrase of an item's label restricts it to, if it names
/// one: the full stack is the `BLE_Stack_full` binaries, and the BO variant
/// the Beacon Only one.
fn profiles_named(label: &str) -> Option<&'static [Profile]> {
    if ["only for full stack", "only for STM32WB full stack"]
        .iter()
        .any(|phrase| label.contains(phrase))
    {
        Some(&[Profile::FullExtended, Profile::Full])
    } else if label.contains("for BO variant") {
        Some(&[Profile::HciAdvScan])
    } else {
        None
    }
}

/// The parenthesized or bracketed phrases of a label, where it states
/// conditions such as `(not supported)` or `[only for STM32WBA]`.
fn qualifiers(label: &str) -> impl Iterator<Item = &str> {
    label
        .split(['(', '['])
        .skip(1)
        .filter_map(|rest| rest.split_once([')', ']']).map(|(qualifier, _)| qualifier))
}

/// Qualifiers that state no condition the catalog applies. `Host only`
/// marks some `CONFIG_DATA_*` offsets in STM32WB 1.19.1..=1.21.0 and STM32WBA
/// 1.3.1..=1.5.0 only; the releases before and after document the same
/// offsets without it, so it reads as a note rather than a profile
/// restriction.
const NOTES: [&str; 1] = ["Host only"];

impl Domain {
    /// The items the BLE stack of `profile` accepts: every item, except
    /// those whose label says they are not supported, not supported on the
    /// profile's platform, only on the other platform (or is just its name,
    /// `STM32WB` or `STM32WBA`), or only for profiles other than `profile`,
    /// such as the full stack or the BO variant. An item labelled
    /// `otherwise` is accepted when no item restricted to some profiles is.
    /// A label naming any other condition, other than the [`NOTES`], is an
    /// error rather than a guess.
    pub(crate) fn items(&self, profile: Profile) -> Result<Vec<&DomainItem>, String> {
        let mut items = Vec::new();
        let mut otherwise = Vec::new();
        let mut restricted = false;
        for item in &self.items {
            let label = item.label.as_deref().unwrap_or_default();
            // Some structure fields label each platform's range with its bare
            // name.
            let platform = platform_after(label, "not supported on")
                .map(|platform| (platform, false))
                .or_else(|| platform_after(label, "only for").map(|platform| (platform, true)))
                .or_else(|| platform_after(label, "with").map(|platform| (platform, true)))
                .or(match label {
                    "STM32WB" => Some((Platform::Stm32wb, true)),
                    "STM32WBA" => Some((Platform::Stm32wba, true)),
                    _ => None,
                });
            let applies = match (platform, profiles_named(label)) {
                (Some((platform, only)), _) => (platform == profile.platform()) == only,
                (None, Some(profiles)) => {
                    let applies = profiles.contains(&profile);
                    restricted |= applies;
                    applies
                }
                (None, None) if label == "otherwise" => {
                    otherwise.push(item);
                    false
                }
                (None, None)
                    if label.ends_with("(not supported)") || label.ends_with("[not supported]") =>
                {
                    false
                }
                (None, None)
                    if label.contains("STM32WB")
                        || label.contains("variant")
                        || qualifiers(label).any(|qualifier| {
                            !NOTES.contains(&qualifier)
                                && (qualifier.contains("only") || qualifier.contains("supported"))
                        }) =>
                {
                    return Err(format!(
                        "{item} names a condition the catalog cannot interpret"
                    ));
                }
                (None, None) => true,
            };
            if applies {
                items.push(item);
            }
        }
        if !restricted {
            items.extend(otherwise);
            items.sort();
        }
        Ok(items)
    }

    /// The inclusive ranges of values the BLE stack of `profile` accepts,
    /// leaving out the items their labels restrict to the other platform or
    /// other profiles, or say are not supported. Flags, which document bits
    /// rather than values, are an error.
    pub fn ranges(&self, profile: Profile) -> Result<Vec<(i64, i64)>, String> {
        if self.kind == DomainKind::Flags {
            return Err("its documentation lists bits rather than values".to_owned());
        }
        Ok(self
            .items(profile)?
            .into_iter()
            .map(|item| (item.first, item.last))
            .collect())
    }

    /// The length each single value the BLE stack of `profile` accepts
    /// documents for its data, the values being those
    /// [`ranges`](Self::ranges) gives. Flags are an error.
    pub fn lengths(&self, profile: Profile) -> Result<Vec<(i64, u16)>, String> {
        self.ranges(profile)?;
        Ok(self
            .items(profile)?
            .into_iter()
            .filter(|item| item.first == item.last)
            .filter_map(|item| Some((item.first, item.length()?)))
            .collect())
    }

    /// The union of the flags the BLE stack of `profile` accepts, the items
    /// being selected as for [`ranges`](Self::ranges).
    /// Values, which the bits of a flag type could combine into undocumented
    /// ones, are an error.
    pub fn bits(&self, profile: Profile) -> Result<u64, String> {
        if self.kind == DomainKind::Values {
            return Err("its documentation lists values rather than bits".to_owned());
        }
        Ok(self
            .items(profile)?
            .into_iter()
            .fold(0, |bits, item| bits | item.first as u64))
    }
}
