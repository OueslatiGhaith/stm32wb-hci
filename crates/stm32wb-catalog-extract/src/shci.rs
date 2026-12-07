//! System (SHCI) events from the tagged `shci.h`, and system commands from
//! the `shci.c` wrappers sending them.
//!
//! Event codes are the values of `SHCI_SUB_EVT_CODE_t`, evaluated by clang.
//! `shci.h` documents each payload structure with a comment, directly above
//! it, whose first line is the event's enumerator name; that attachment links
//! a code to its packed structure. An event whose
//! enumerator documents no structure is left unresolved rather than assumed
//! to be empty.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;

use clang::{Entity, EntityKind, TranslationUnit, TypeKind};
use stm32wb_catalog::{
    CommandScope, Completion, Domain, DomainItem, DomainKind, EventScope, Field, FieldType, Layout,
    Scalar, Structs,
};

use crate::c::{self, CRecord, CType, descendants, int_value, local, operator, parameter, strip};
use crate::commands::ExtractedCommand;
use crate::events::ExtractedEvent;

const CODES: &str = "SHCI_SUB_EVT_CODE_t";
const CMD_STATUS: &str = "SHCI_CmdStatus_t";

/// The SHCI command status codes `SHCI_CmdStatus_t` defines in `shci.h`.
pub fn statuses(unit: &TranslationUnit<'_>) -> Result<Vec<(String, u8)>> {
    let decl = unit
        .get_entity()
        .get_children()
        .into_iter()
        .find(|entity| {
            entity.get_kind() == EntityKind::TypedefDecl
                && entity.get_name().as_deref() == Some(CMD_STATUS)
        })
        .and_then(|typedef| typedef.get_typedef_underlying_type())
        .and_then(enum_decl)
        .with_context(|| format!("{CMD_STATUS} is not declared as an enum"))?;
    let mut values = Vec::new();
    for constant in decl.get_children() {
        if constant.get_kind() != EntityKind::EnumConstantDecl {
            continue;
        }
        let name = constant
            .get_name()
            .context("an SHCI status code has no name")?;
        let value = constant
            .get_enum_constant_value()
            .and_then(|(value, _)| u8::try_from(value).ok())
            .with_context(|| format!("{name} is not an 8-bit status code"))?;
        values.push((name, value));
    }
    if values.is_empty() {
        bail!("{CMD_STATUS} has no enumerators");
    }
    Ok(values)
}

fn enum_decl(ty: clang::Type<'_>) -> Option<Entity<'_>> {
    ty.get_canonical_type()
        .get_declaration()
        .filter(|declaration| declaration.get_kind() == EntityKind::EnumDecl)
}

fn enum_domain(decl: Entity<'_>) -> Result<Domain> {
    let mut items = Vec::new();
    for constant in decl.get_children() {
        if constant.get_kind() != EntityKind::EnumConstantDecl {
            continue;
        }
        let name = constant
            .get_name()
            .context("an SHCI enum constant has no name")?;
        let (value, _) = constant
            .get_enum_constant_value()
            .with_context(|| format!("{name} has no enum value"))?;
        items.push(DomainItem {
            first: value,
            last: value,
            hex_digits: Some(2),
            label: Some(name),
        });
    }
    if items.is_empty() {
        bail!("an SHCI enum has no enumerators");
    }
    Ok(Domain {
        kind: DomainKind::Values,
        items,
        unit_us: None,
    })
}

fn record_enum_domains(
    record_name: &str,
    entities: &[Entity<'_>],
) -> Result<Vec<(String, bool, Domain)>> {
    let Some(record) = entities
        .iter()
        .find(|entity| {
            entity.get_kind() == EntityKind::TypedefDecl
                && entity.get_name().as_deref() == Some(record_name)
        })
        .and_then(|typedef| typedef.get_typedef_underlying_type())
        .and_then(|ty| ty.get_canonical_type().get_declaration())
        .filter(|decl| decl.get_kind() == EntityKind::StructDecl)
    else {
        return Ok(Vec::new());
    };
    let mut domains = Vec::new();
    for field in record.get_children() {
        if field.get_kind() != EntityKind::FieldDecl {
            continue;
        }
        let Some(decl) = field.get_type().and_then(enum_decl) else {
            continue;
        };
        let field_name = field.get_name().context("an SHCI event field has no name")?;
        domains.push((field_name, false, enum_domain(decl)?));
    }
    Ok(domains)
}

pub fn extract(
    unit: &TranslationUnit<'_>,
    records: &BTreeMap<String, CRecord>,
) -> Result<Vec<ExtractedEvent>> {
    let entities = unit.get_entity().get_children();
    let codes = entities
        .iter()
        .find(|entity| {
            entity.get_kind() == EntityKind::TypedefDecl
                && entity.get_name().as_deref() == Some(CODES)
        })
        .and_then(|typedef| typedef.get_typedef_underlying_type())
        .and_then(|ty| ty.get_canonical_type().get_declaration())
        .filter(|declaration| declaration.get_kind() == EntityKind::EnumDecl)
        .with_context(|| format!("{CODES} is not declared as an enum"))?;

    // Typedef name -> the enumerator its documentation comment names.
    let mut documented: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entity in &entities {
        if entity.get_kind() != EntityKind::TypedefDecl {
            continue;
        }
        let (Some(name), Some(comment)) = (entity.get_name(), entity.get_comment()) else {
            continue;
        };
        // clang attaches the nearest preceding documentation comment even
        // across intervening comments; only a comment ending on the line
        // before the declaration documents it.
        let comment_end = entity
            .get_comment_range()
            .map(|range| range.get_end().get_spelling_location().line);
        let declaration_start = entity
            .get_range()
            .map(|range| range.get_start().get_spelling_location().line);
        if comment_end
            .zip(declaration_start)
            .is_none_or(|(end, start)| end + 1 != start)
        {
            continue;
        }
        if let Some(first) = comment
            .lines()
            .map(|line| {
                line.trim()
                    .trim_start_matches("/**")
                    .trim_start_matches('*')
                    .trim()
            })
            .find(|line| !line.is_empty())
        {
            documented.entry(first.to_owned()).or_default().push(name);
        }
    }

    let mut events = Vec::new();
    for constant in codes.get_children() {
        if constant.get_kind() != EntityKind::EnumConstantDecl {
            continue;
        }
        let name = constant
            .get_name()
            .context("an SHCI event code has no name")?;
        let code = constant
            .get_enum_constant_value()
            .and_then(|(value, _)| u16::try_from(value).ok())
            .with_context(|| format!("{name} is not a 16-bit code"))?;
        let mut structs = Structs::new();
        let mut domains = Vec::new();
        let payload = match documented.get(&name).map(Vec::as_slice) {
            None | Some([]) => {
                Layout::Unresolved(format!("shci.h documents no payload structure for {name}"))
            }
            Some([record_name]) => {
                domains = record_enum_domains(record_name, &entities)?;
                payload(record_name, records, &mut structs).unwrap_or_else(|reason| {
                    structs.clear();
                    Layout::Unresolved(reason)
                })
            }
            Some(several) => {
                bail!("{name} documents several structures: {several:?}");
            }
        };
        events.push(ExtractedEvent {
            scope: EventScope::System,
            code,
            name,
            payload,
            structs,
            bearers: Vec::new(),
            domains,
        });
    }
    if events.is_empty() {
        bail!("{CODES} has no enumerators");
    }
    Ok(events)
}

fn payload(
    record_name: &str,
    records: &BTreeMap<String, CRecord>,
    structs: &mut Structs,
) -> Result<Layout, String> {
    let record = records
        .get(record_name)
        .ok_or_else(|| format!("{record_name} is not a structure"))?;
    if record.union || !record.packed {
        return Err(format!("{record_name} is not a packed structure"));
    }
    let fields = record
        .fields
        .iter()
        .map(|field| {
            c::fixed_field(field, records, structs)
                .map(|ty| Field::new(field.name.clone(), ty))
                .map_err(|error| format!("{record_name}.{error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Layout::Fields(fields))
}

/// The function every system command wrapper sends its command with:
/// `shci_send(opcode, length, parameters, response)`.
const SEND: &str = "shci_send";

/// System commands from the `shci.c` wrappers.
///
/// Each wrapper calls `shci_send` once. The parameters it sends take one of
/// three shapes the analysis derives:
///
/// - none: a length and buffer of 0;
/// - a packed structure: `sizeof` the structure, sent from a pointer to it;
/// - a local byte buffer of constant length, filled either byte by byte from
///   the wrapper's parameters (each byte one parameter, truncated to a byte)
///   or through a cast to a packed structure.
///
/// A length computed at run time, or any other shape, leaves the parameters
/// unresolved. Return parameters are the bytes of the Command Complete
/// payload the wrapper reads: `payload[0]` is the status, and later bytes
/// are stored through a pointer parameter or copied into one's member.
///
/// A pointer member of a parameter structure is an address the wireless CPU
/// reads, 4 bytes on the Cortex-M4 the wrappers are compiled for (AAPCS32
/// section 5.1.1), and is recorded as a `u32`.
/// Parameter domains extracted from `shci.h` macros, anonymous enums, and
/// field comments, keyed by `(command_name, member_name)`.
pub type HeaderDomains = BTreeMap<(String, String), Domain>;

/// Extract SHCI parameter domains from `shci.h` (both its clang AST and raw
/// text for `#define` bitflags and values).
pub fn header_domains(unit: &TranslationUnit<'_>, header: &str) -> Result<HeaderDomains> {
    let mut domains = HeaderDomains::new();
    define_domains(header, &mut domains)?;
    anonymous_enum_domains(unit, &mut domains)?;
    documented_shci_domains(unit, &mut domains)?;
    Ok(domains)
}

fn parse_shift(expr: &str) -> Option<(u8, u8)> {
    let inner = expr.strip_prefix('(')?.strip_suffix(')')?;
    let (lhs, rhs) = inner.split_once("<<")?;
    let lhs = lhs.trim().parse::<u8>().ok()?;
    let rhs = rhs.trim().parse::<u8>().ok()?;
    Some((lhs, rhs))
}

fn push_domain_item(
    domains: &mut HeaderDomains,
    command: &str,
    member: &str,
    kind: DomainKind,
    item: DomainItem,
) {
    domains
        .entry((command.to_owned(), member.to_owned()))
        .or_insert_with(|| Domain {
            kind,
            items: Vec::new(),
            unit_us: None,
        })
        .items
        .push(item);
}

fn define_domains(header: &str, domains: &mut HeaderDomains) -> Result<()> {
    let mut in_options_ext = false;
    for line in header.lines() {
        let trimmed = line.trim();
        if trimmed.contains("Options extension") {
            in_options_ext = true;
            continue;
        }
        let mut words = trimmed.split_whitespace();
        if words.next() != Some("#define") {
            continue;
        }
        let Some(name) = words.next() else {
            continue;
        };
        if !name.starts_with("SHCI_C2_BLE_INIT_OPTIONS_") {
            in_options_ext = false;
        }
        let Some(value_str) = words.next() else {
            continue;
        };

        if name.starts_with("SHCI_C2_BLE_INIT_OPTIONS_") {
            let (bit, shift) = parse_shift(value_str)
                .with_context(|| format!("cannot read {name} definition {trimmed:?}"))?;
            match bit {
                0 => {}
                1 if in_options_ext => {
                    if shift >= 8 {
                        bail!("{name} bit {shift} exceeds u8 Options_extension");
                    }
                    let val = 1i64 << shift;
                    push_domain_item(
                        domains,
                        "SHCI_C2_BLE_Init",
                        "Options_extension",
                        DomainKind::Flags,
                        DomainItem {
                            first: val,
                            last: val,
                            hex_digits: Some(2),
                            label: Some(name.to_owned()),
                        },
                    );
                }
                1 if shift < 8 => {
                    let val = 1i64 << shift;
                    push_domain_item(
                        domains,
                        "SHCI_C2_BLE_Init",
                        "Options",
                        DomainKind::Flags,
                        DomainItem {
                            first: val,
                            last: val,
                            hex_digits: Some(2),
                            label: Some(name.to_owned()),
                        },
                    );
                }
                // CubeWB 1.15.0 placed bits 8 and 9 under Options before Options_extension existed.
                1 => {}
                _ => bail!("unexpected bit value in {name}: {trimmed:?}"),
            }
        } else if name.starts_with("SHCI_C2_BLE_INIT_CFG_BLE_LS_") {
            let (bit, shift) = parse_shift(value_str)
                .with_context(|| format!("cannot read {name} definition {trimmed:?}"))?;
            match bit {
                0 => {}
                1 if shift < 8 => {
                    let val = 1i64 << shift;
                    push_domain_item(
                        domains,
                        "SHCI_C2_BLE_Init",
                        "LsSource",
                        DomainKind::Flags,
                        DomainItem {
                            first: val,
                            last: val,
                            hex_digits: Some(2),
                            label: Some(name.to_owned()),
                        },
                    );
                }
                _ => bail!("unexpected shift in {name}: {trimmed:?}"),
            }
        } else if name.starts_with("SHCI_C2_BLE_INIT_RX_MODEL_") {
            let (val, shift) = parse_shift(value_str)
                .with_context(|| format!("cannot read {name} definition {trimmed:?}"))?;
            if shift != 0 {
                bail!("unexpected shift in {name}: {trimmed:?}");
            }
            push_domain_item(
                domains,
                "SHCI_C2_BLE_Init",
                "rx_model_config",
                DomainKind::Values,
                DomainItem {
                    first: i64::from(val),
                    last: i64::from(val),
                    hex_digits: Some(2),
                    label: Some(name.to_owned()),
                },
            );
        } else if name.starts_with("SHCI_C2_BLE_INIT_BLE_CORE_") {
            let val = value_str
                .parse::<u8>()
                .with_context(|| format!("cannot read {name} definition {trimmed:?}"))?;
            push_domain_item(
                domains,
                "SHCI_C2_BLE_Init",
                "ble_core_version",
                DomainKind::Values,
                DomainItem {
                    first: i64::from(val),
                    last: i64::from(val),
                    hex_digits: None,
                    label: Some(name.to_owned()),
                },
            );
        } else if name.starts_with("SHCI_C2_CONFIG_CONFIG1_") {
            let (bit, shift) = parse_shift(value_str)
                .with_context(|| format!("cannot read {name} definition {trimmed:?}"))?;
            match bit {
                0 => {}
                1 if shift < 8 => {
                    let val = 1i64 << shift;
                    push_domain_item(
                        domains,
                        "SHCI_C2_Config",
                        "Config1",
                        DomainKind::Flags,
                        DomainItem {
                            first: val,
                            last: val,
                            hex_digits: Some(2),
                            label: Some(name.to_owned()),
                        },
                    );
                }
                _ => bail!("unexpected shift in {name}: {trimmed:?}"),
            }
        } else if name.starts_with("SHCI_C2_CONFIG_EVTMASK1_") {
            let (bit, shift) = parse_shift(value_str)
                .with_context(|| format!("cannot read {name} definition {trimmed:?}"))?;
            match bit {
                0 => {}
                1 if shift < 8 => {
                    let val = 1i64 << shift;
                    push_domain_item(
                        domains,
                        "SHCI_C2_Config",
                        "EvtMask1",
                        DomainKind::Flags,
                        DomainItem {
                            first: val,
                            last: val,
                            hex_digits: Some(2),
                            label: Some(name.to_owned()),
                        },
                    );
                }
                _ => bail!("unexpected shift in {name}: {trimmed:?}"),
            }
        }
    }

    for (command, member) in [
        ("SHCI_C2_BLE_Init", "Options"),
        ("SHCI_C2_BLE_Init", "LsSource"),
        ("SHCI_C2_BLE_Init", "rx_model_config"),
        ("SHCI_C2_BLE_Init", "ble_core_version"),
        ("SHCI_C2_Config", "Config1"),
        ("SHCI_C2_Config", "EvtMask1"),
    ] {
        if !domains.contains_key(&(command.to_owned(), member.to_owned())) {
            bail!("shci.h defines no constants for {command}.{member}");
        }
    }
    Ok(())
}

fn anonymous_enum_domains(unit: &TranslationUnit<'_>, domains: &mut HeaderDomains) -> Result<()> {
    for entity in unit.get_entity().get_children() {
        if entity.get_kind() != EntityKind::EnumDecl {
            continue;
        }
        let has = |constant_name: &str| {
            entity.get_children().into_iter().any(|child| {
                child.get_kind() == EntityKind::EnumConstantDecl
                    && child.get_name().as_deref() == Some(constant_name)
            })
        };
        if has("EXT_PA_ENABLED_LOW") {
            domains.insert(
                ("SHCI_C2_ExtpaConfig".to_owned(), "gpio_polarity".to_owned()),
                enum_domain(entity)?,
            );
        } else if has("EXT_PA_DISABLED") {
            domains.insert(
                ("SHCI_C2_ExtpaConfig".to_owned(), "gpio_status".to_owned()),
                enum_domain(entity)?,
            );
        }
    }
    for member in ["gpio_polarity", "gpio_status"] {
        if !domains.contains_key(&("SHCI_C2_ExtpaConfig".to_owned(), member.to_owned())) {
            bail!("shci.h has no anonymous enum for SHCI_C2_ExtpaConfig.{member}");
        }
    }
    Ok(())
}

fn parse_comment_values(comment: &str, value_first: bool) -> Vec<DomainItem> {
    let mut items = Vec::new();
    for line in comment.lines() {
        let stripped = line.trim().trim_start_matches('*').trim();
        let Some(rest) = stripped.strip_prefix("- ") else {
            continue;
        };
        let Some((left, right)) = rest.split_once(':') else {
            continue;
        };
        let (val_str, label) = if value_first {
            (left.trim(), right.trim())
        } else {
            (right.trim(), left.trim())
        };
        let Ok(value) = val_str.parse::<i64>() else {
            continue;
        };
        items.push(DomainItem {
            first: value,
            last: value,
            hex_digits: None,
            label: (!label.is_empty()).then(|| label.to_owned()),
        });
    }
    items
}

fn documented_shci_domains(unit: &TranslationUnit<'_>, domains: &mut HeaderDomains) -> Result<()> {
    let entities = unit.get_entity().get_children();
    let ble_init_struct = entities
        .iter()
        .find(|entity| {
            entity.get_kind() == EntityKind::TypedefDecl
                && entity.get_name().as_deref() == Some("SHCI_C2_Ble_Init_Cmd_Param_t")
        })
        .and_then(|typedef| typedef.get_typedef_underlying_type())
        .and_then(|ty| ty.get_canonical_type().get_declaration())
        .filter(|decl| decl.get_kind() == EntityKind::StructDecl)
        .context("shci.h does not declare SHCI_C2_Ble_Init_Cmd_Param_t")?;

    let mut found_ext_pkt = false;
    let mut found_sca = false;
    let mut found_viterbi = false;
    for field in ble_init_struct.get_children() {
        if field.get_kind() != EntityKind::FieldDecl {
            continue;
        }
        let Some(name) = field.get_name() else {
            continue;
        };
        let Some(comment) = field.get_comment() else {
            continue;
        };
        let (items, slot) = match name.as_str() {
            "ExtendedPacketLengthEnable" => {
                (parse_comment_values(&comment, false), &mut found_ext_pkt)
            }
            "MasterSca" | "CentralSca" => (parse_comment_values(&comment, false), &mut found_sca),
            "ViterbiEnable" => (parse_comment_values(&comment, true), &mut found_viterbi),
            _ => continue,
        };
        if items.is_empty() {
            bail!("SHCI_C2_Ble_Init_Cmd_Param_t.{name} comment documents no values");
        }
        *slot = true;
        domains.insert(
            ("SHCI_C2_BLE_Init".to_owned(), name),
            Domain {
                kind: DomainKind::Values,
                items,
                unit_us: None,
            },
        );
    }
    if !(found_ext_pkt && found_sca && found_viterbi) {
        bail!("shci.h did not document all expected SHCI_C2_Ble_Init_Cmd_Param_t value fields");
    }

    let radio_lp = entities
        .iter()
        .find(|entity| {
            entity.get_kind() == EntityKind::FunctionDecl
                && entity.get_name().as_deref() == Some("SHCI_C2_RADIO_AllowLowPower")
        })
        .and_then(|decl| decl.get_comment())
        .context("shci.h does not document SHCI_C2_RADIO_AllowLowPower")?;
    if !radio_lp.lines().any(|line| {
        line.contains("FlagRadioLowPowerOn") && line.to_ascii_lowercase().contains("true or false")
    }) {
        bail!("SHCI_C2_RADIO_AllowLowPower does not document FlagRadioLowPowerOn as boolean");
    }
    domains.insert(
        (
            "SHCI_C2_RADIO_AllowLowPower".to_owned(),
            "FlagRadioLowPowerOn".to_owned(),
        ),
        Domain {
            kind: DomainKind::Values,
            items: vec![
                DomainItem {
                    first: 0,
                    last: 0,
                    hex_digits: None,
                    label: Some("false".to_owned()),
                },
                DomainItem {
                    first: 1,
                    last: 1,
                    hex_digits: None,
                    label: Some("true".to_owned()),
                },
            ],
            unit_us: None,
        },
    );
    Ok(())
}

pub fn commands(
    unit: &TranslationUnit<'_>,
    records: &BTreeMap<String, CRecord>,
    header_domains: &HeaderDomains,
) -> Result<Vec<ExtractedCommand>> {
    let mut commands = Vec::new();
    for function in c::main_file_entities(unit) {
        if function.get_kind() != EntityKind::FunctionDecl || !function.is_definition() {
            continue;
        }
        let name = function.get_name().context("an SHCI wrapper has no name")?;
        let sends = descendants(function)
            .into_iter()
            .filter(|node| {
                node.get_kind() == EntityKind::CallExpr && node.get_name().as_deref() == Some(SEND)
            })
            .collect::<Vec<_>>();
        let send = match sends[..] {
            // Local commands, e.g. reading the firmware information from
            // shared memory, send nothing.
            [] => continue,
            [send] => send,
            _ => bail!("{name} calls {SEND} more than once"),
        };
        let arguments = send.get_arguments().unwrap_or_default();
        let [opcode, length, buffer, _response] = arguments[..] else {
            bail!("{name} calls {SEND} with {} arguments", arguments.len());
        };
        let opcode = int_value(opcode)
            .and_then(|opcode| u16::try_from(opcode).ok())
            .filter(|opcode| opcode >> 10 == 0x3F)
            .with_context(|| format!("{name} sends no constant OGF 0x3F opcode"))?;

        let mut structs = Structs::new();
        let params = params_layout(function, length, buffer, records, &mut structs).unwrap_or_else(
            |reason| {
                structs.clear();
                Layout::Unresolved(reason)
            },
        );
        let returns = returns_layout(function).unwrap_or_else(Layout::Unresolved);
        let mut domains = command_enum_domains(function, &params, &returns)?;
        if let Some(fields) = params.fields() {
            for field in fields {
                if let Some(domain) = header_domains.get(&(name.clone(), field.name.clone()))
                    && !domains
                        .iter()
                        .any(|(member, returned, _)| !*returned && member == &field.name)
                {
                    domains.push((field.name.clone(), false, domain.clone()));
                }
            }
        }
        commands.push(ExtractedCommand {
            scope: CommandScope::System,
            opcode,
            name,
            completion: Completion::CommandComplete,
            params,
            returns: Some(returns),
            status_only_return: false,
            structs,
            bearers: Vec::new(),
            domains,
            proven_counts: Vec::new(),
            byte_counted: Vec::new(),
        });
    }
    if commands.is_empty() {
        bail!("no function calls {SEND}");
    }
    Ok(commands)
}

/// The fields of a packed parameter structure, with pointers as addresses.
fn record_fields(
    record_name: &str,
    records: &BTreeMap<String, CRecord>,
    structs: &mut Structs,
) -> Result<(Vec<Field>, usize), String> {
    let record = records
        .get(record_name)
        .ok_or_else(|| format!("{record_name} is not a structure"))?;
    if record.union || !record.packed {
        return Err(format!("{record_name} is not a packed structure"));
    }
    let fields = record
        .fields
        .iter()
        .map(|field| {
            let ty = match field.ty {
                CType::Pointer => Ok(FieldType::Scalar(Scalar::U32)),
                _ => c::fixed_field(field, records, structs),
            };
            ty.map(|ty| Field::new(field.name.clone(), ty))
                .map_err(|error| format!("{record_name}.{error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((fields, record.size))
}

/// The packed structure a pointer-typed expression points to.
fn pointee_record(expression: Entity<'_>) -> Option<String> {
    let ty = expression.get_type()?;
    if ty.get_canonical_type().get_kind() != TypeKind::Pointer {
        return None;
    }
    c::typedef_name(ty.get_pointee_type()?)
}

fn params_layout(
    function: Entity<'_>,
    length: Entity<'_>,
    buffer: Entity<'_>,
    records: &BTreeMap<String, CRecord>,
    structs: &mut Structs,
) -> Result<Layout, String> {
    let length = int_value(length)
        .and_then(|length| usize::try_from(length).ok())
        .ok_or("the parameter length is computed at run time")?;
    let buffer = strip(buffer);
    if length == 0 {
        return if int_value(buffer) == Some(0) {
            Ok(Layout::Fields(Vec::new()))
        } else {
            Err("a buffer is sent with no length".to_owned())
        };
    }

    // A local byte buffer, filled in the wrapper.
    if let Some(variable) = local(buffer) {
        return local_buffer(function, &variable, length, records, structs);
    }

    // A pointer to the parameter structure.
    let record = pointee_record(buffer)
        .ok_or("the parameters are neither a local buffer nor a structure pointer")?;
    let (fields, size) = record_fields(&record, records, structs)?;
    if size != length {
        return Err(format!(
            "{length} bytes are sent from the {size}-byte {record}"
        ));
    }
    Ok(Layout::Fields(fields))
}

fn local_buffer(
    function: Entity<'_>,
    variable: &str,
    length: usize,
    records: &BTreeMap<String, CRecord>,
    structs: &mut Structs,
) -> Result<Layout, String> {
    let mut bytes: BTreeMap<usize, String> = BTreeMap::new();
    let mut record = None;
    for node in descendants(function) {
        if node.get_kind() != EntityKind::BinaryOperator || operator(node).as_deref() != Some("=") {
            continue;
        }
        let [left, right] = node.get_children()[..] else {
            continue;
        };
        let left = strip(left);
        match left.get_kind() {
            // variable[index] = parameter;
            EntityKind::ArraySubscriptExpr => {
                let [base, index] = left.get_children()[..] else {
                    continue;
                };
                if local(base).as_deref() != Some(variable) {
                    continue;
                }
                let index = int_value(index)
                    .and_then(|index| usize::try_from(index).ok())
                    .ok_or_else(|| format!("{variable} is written at a computed index"))?;
                let name = parameter(right).ok_or_else(|| {
                    format!("{variable}[{index}] is not written from a parameter")
                })?;
                if bytes.insert(index, name).is_some() {
                    return Err(format!("{variable}[{index}] is written more than once"));
                }
            }
            // ((Structure *)variable)->member = parameter;
            EntityKind::MemberRefExpr => {
                let Some(base) = left.get_children().first().copied() else {
                    continue;
                };
                if local(base).as_deref() != Some(variable) {
                    continue;
                }
                let name = pointee_record(strip_parens(base))
                    .ok_or_else(|| format!("{variable} is cast to no structure"))?;
                if record
                    .replace(name.clone())
                    .is_some_and(|other| other != name)
                {
                    return Err(format!("{variable} is cast to several structures"));
                }
            }
            _ => {}
        }
    }
    match (record, bytes.is_empty()) {
        (Some(record), true) => {
            let (fields, size) = record_fields(&record, records, structs)?;
            if size != length {
                return Err(format!(
                    "{length} bytes are sent from the {size}-byte {record}"
                ));
            }
            Ok(Layout::Fields(fields))
        }
        (None, false) => {
            if !bytes.keys().copied().eq(0..length) {
                return Err(format!(
                    "{length} bytes are sent but {variable} is written at {:?}",
                    bytes.keys().collect::<Vec<_>>()
                ));
            }
            Ok(Layout::Fields(
                bytes
                    .into_values()
                    .map(|name| Field::new(name, FieldType::Scalar(Scalar::U8)))
                    .collect(),
            ))
        }
        (Some(_), false) => Err(format!("{variable} is written both ways")),
        (None, true) => Err(format!("{variable} is sent without being written")),
    }
}

/// Descend through parentheses only, keeping casts, whose type is the
/// structure a buffer is viewed as.
fn strip_parens(mut entity: Entity<'_>) -> Entity<'_> {
    while entity.get_kind() == EntityKind::ParenExpr {
        match entity.get_children().first() {
            Some(child) => entity = *child,
            None => break,
        }
    }
    entity
}

/// `...->payload[index]`: the byte of the Command Complete payload read.
fn payload_index(entity: Entity<'_>) -> Option<usize> {
    // The subscript itself only, not the conversions wrapping it, so each
    // read is found once.
    if entity.get_kind() != EntityKind::ArraySubscriptExpr {
        return None;
    }
    let [base, index] = entity.get_children()[..] else {
        return None;
    };
    let base = strip(base);
    let field = (base.get_kind() == EntityKind::MemberRefExpr)
        .then(|| base.get_reference())
        .flatten()?
        .get_name()?;
    (field == "payload")
        .then(|| int_value(index))
        .flatten()
        .and_then(|index| usize::try_from(index).ok())
}

fn returns_layout(function: Entity<'_>) -> Result<Layout, String> {
    let nodes = descendants(function);
    let reads = nodes
        .iter()
        .filter_map(|node| payload_index(*node))
        .collect::<Vec<_>>();
    if !reads.contains(&0) {
        return Err("the wrapper does not read the status".to_owned());
    }

    // Each later byte, with the field it is stored in and its width.
    let mut stored: BTreeMap<usize, (String, Scalar)> = BTreeMap::new();
    for node in &nodes {
        let reads_in = |entity: Entity<'_>| {
            descendants(entity)
                .into_iter()
                .filter_map(payload_index)
                .collect::<Vec<_>>()
        };
        match node.get_kind() {
            // *p_name = payload[index];
            EntityKind::BinaryOperator if operator(*node).as_deref() == Some("=") => {
                let [left, right] = node.get_children()[..] else {
                    continue;
                };
                let [index] = reads_in(right)[..] else {
                    continue;
                };
                let left = strip(left);
                let pointer = (left.get_kind() == EntityKind::UnaryOperator
                    && operator(left).as_deref() == Some("*"))
                .then(|| left.get_children().first().copied())
                .flatten()
                .and_then(parameter)
                .ok_or_else(|| format!("payload[{index}] is stored in no pointer parameter"))?;
                let name = pointer.strip_prefix("p_").unwrap_or(&pointer).to_owned();
                if stored.insert(index, (name, Scalar::U8)).is_some() {
                    return Err(format!("payload[{index}] is stored more than once"));
                }
            }
            // memcpy(&pParam->member, &payload[index], sizeof(pParam->member));
            EntityKind::CallExpr if node.get_name().as_deref() == Some("memcpy") => {
                let arguments = node.get_arguments().unwrap_or_default();
                let [destination, source, length] = arguments[..] else {
                    continue;
                };
                let [index] = reads_in(source)[..] else {
                    continue;
                };
                let destination = strip(destination);
                let member = (destination.get_kind() == EntityKind::UnaryOperator
                    && operator(destination).as_deref() == Some("&"))
                .then(|| destination.get_children().first().copied())
                .flatten()
                .map(strip)
                .filter(|member| member.get_kind() == EntityKind::MemberRefExpr)
                .and_then(|member| member.get_reference())
                .ok_or_else(|| format!("payload[{index}] is copied into no member"))?;
                let scalar = member
                    .get_type()
                    .and_then(c::scalar)
                    .ok_or_else(|| format!("payload[{index}] is copied into a non-integer"))?;
                if int_value(length) != Some(i64::from(scalar.width())) {
                    return Err(format!("payload[{index}] is copied with another length"));
                }
                let name = member
                    .get_name()
                    .ok_or_else(|| format!("payload[{index}] is copied into an unnamed member"))?;
                if stored.insert(index, (name, scalar)).is_some() {
                    return Err(format!("payload[{index}] is stored more than once"));
                }
            }
            _ => {}
        }
    }

    let first_name = match function
        .get_result_type()
        .map(|ty| ty.get_display_name())
        .as_deref()
    {
        Some(CMD_STATUS) => "Status",
        _ => "state",
    };
    let mut fields = vec![Field::new(first_name, FieldType::Scalar(Scalar::U8))];
    let mut next = 1;
    for (index, (name, scalar)) in stored {
        if index != next {
            return Err(format!(
                "payload[{index}] does not follow the previous byte"
            ));
        }
        next += usize::from(scalar.width());
        fields.push(Field::new(name, FieldType::Scalar(scalar)));
    }
    if let Some(unexplained) = reads.iter().find(|&&index| index != 0 && index >= next) {
        return Err(format!("payload[{unexplained}] is read but not stored"));
    }
    Ok(Layout::Fields(fields))
}

/// Enum value domains for an SHCI wrapper's enum parameters and output
/// pointer-to-enum parameters, matched against the extracted layouts.
fn command_enum_domains(
    function: Entity<'_>,
    params: &Layout,
    returns: &Layout,
) -> Result<Vec<(String, bool, Domain)>> {
    let mut domains = Vec::new();
    for param in function.get_arguments().unwrap_or_default() {
        let (Some(name), Some(ty)) = (param.get_name(), param.get_type()) else {
            continue;
        };
        if let Some(decl) = enum_decl(ty) {
            if params
                .fields()
                .is_some_and(|fields| fields.iter().any(|field| field.name == name))
            {
                domains.push((name, false, enum_domain(decl)?));
            }
        } else if ty.get_canonical_type().get_kind() == TypeKind::Pointer
            && let Some(decl) = ty.get_pointee_type().and_then(enum_decl)
        {
            let field_name = name.strip_prefix("p_").unwrap_or(&name);
            if returns
                .fields()
                .is_some_and(|fields| fields.iter().any(|field| field.name == field_name))
            {
                domains.push((field_name.to_owned(), true, enum_domain(decl)?));
            }
        }
    }
    Ok(domains)
}
