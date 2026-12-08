//! `vendor_command!`, `system_command!`, and `standard_command!`: commands
//! whose identity, availability, and wire layout come from the catalog.

use proc_macro2::TokenStream;
use quote::quote;
use stm32wb_catalog::{
    Bundled, Completion, DirectSignature, Field, FieldType, Platform, ReleaseRange, Scalar,
    Structs, UnionVariant,
};

use crate::emit::{Declares, encoded_command, opcode_group, return_struct};
pub use crate::parse::{Channel, Input};
use crate::parse::{Targets, bound_keys, check_bounds, fields_in};
use crate::plan::{Side, plan, record_history_names, record_names, same_layout, snake_case};
use crate::validate::{
    BearerGroup, DocumentedGroup, Documents, add_bearers, add_documents, bearer_assertions,
    bearer_groups, bearer_positions, documented_groups, documents, extra_union_assertions,
    profile_documents, value_assertions, width_assertions,
};
use crate::{cfg, complete};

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
    if channel != Channel::System && !input.no_direct && crate::direct_enabled() {
        tokens.extend(crate::direct::expand_implemented_in(
            bundled,
            &c_name,
            input.c_name.span(),
        )?);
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

    let (has_status, return_offset, returned) = match (facts.completion, &input.returns) {
        (Completion::CommandStatus, Some(returns)) => {
            return Err(syn::Error::new(
                returns.name.span(),
                format!("{c_name} completes with Command Status, which has no return parameters"),
            ));
        }
        (Completion::CommandStatus, None) => (true, 1, None),
        (Completion::CommandComplete, returns) => {
            let (has_status, return_offset, return_members) = match facts.returns {
                [status, rest @ ..]
                    if status.name == "Status" && status.ty == FieldType::Scalar(Scalar::U8) =>
                {
                    (true, 1, rest)
                }
                members if channel == Channel::System && !members.is_empty() => (false, 0, members),
                _ => {
                    return Err(syn::Error::new(
                        c_name.span(),
                        format!("{c_name}'s return parameters do not start with a status"),
                    ));
                }
            };
            let planned = match (return_members, returns) {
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
                            return_members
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
                        &command.return_names[return_offset..],
                        facts.return_structs,
                        Side::Returns,
                    )?,
                )),
            };
            (has_status, return_offset, planned)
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
        .chain(extra_union_assertions(
            &cfg,
            &input.params.name,
            &params,
            facts.params,
            &command.union_variants,
        ))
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
                    &facts.returns[return_offset..],
                    &command.return_documented,
                    Side::Returns,
                    true,
                ))
        }));
    let return_struct = returned.iter().map(|(returns, slots)| {
        return_struct(
            name,
            returns,
            slots,
            &cfg,
            has_status,
            channel != Channel::System,
        )
    });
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
                has_status,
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
    let direct_impl = (channel != Channel::System && !input.no_direct && crate::direct_enabled())
        .then(|| {
            crate::direct::expand_declared(
                c_name,
                name,
                &input.params,
                &params,
                facts.params,
                returned
                    .as_ref()
                    .map(|(returns, slots)| (*returns, slots.as_slice())),
                facts.returns,
                facts.completion,
                &command.cfg,
                &command.direct,
            )
        })
        .transpose()?;
    Ok(quote! {
        #declaration
        #(#return_struct)*
        #direct_impl
        #(#widths)*
    })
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
    /// Distinct compatible union variant tables seen across merged segments,
    /// keyed by parameter position.
    union_variants: Vec<(usize, Vec<&'a [UnionVariant]>)>,
    /// Extracted STM32WBA direct C signatures covering this variant, grouped
    /// by distinct `(symbol, params)` with the targets having each signature.
    direct: Vec<(&'a DirectSignature, TokenStream)>,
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
            Vec<(&'a DirectSignature, Targets<'a>)>,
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
            let has_status = matches!(
                returns.first(),
                Some(status) if status.name == "Status" && status.ty == FieldType::Scalar(Scalar::U8)
            );
            let return_fields = if has_status {
                returns.get(1..).unwrap_or_default()
            } else {
                returns
            };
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
                            documents(return_fields, profile, |member| {
                                active.command.domain(member, true, release)
                            }),
                        )
                    })
                })
                .collect::<Vec<_>>();
            let direct = if platform == Platform::Stm32wba && channel != Channel::System {
                Some(active.direct.ok_or_else(|| {
                    error(format!(
                        "{c_name} has no extracted direct C signature in {releases}"
                    ))
                })?)
            } else {
                None
            };
            let Some((_, variant, targets, groups, documented, return_documented, direct_groups)) =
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
                        no_direct: input.no_direct,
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
                    union_variants: Vec::new(),
                    direct: Vec::new(),
                };
                record_names(&mut variant.param_names, params);
                record_names(&mut variant.return_names, returns);
                record_union_variants(&mut variant.union_variants, params);
                let target = (releases, segment.profiles);
                let mut documented = Vec::new();
                let mut return_documented = Vec::new();
                for ((documents, return_documents), target) in documents {
                    add_documents(&mut documented, documents, target);
                    add_documents(&mut return_documented, return_documents, target);
                }
                let direct_groups = direct
                    .map(|signature| vec![(signature, vec![target])])
                    .unwrap_or_default();
                variants.push((
                    key,
                    variant,
                    vec![target],
                    vec![(bearers, vec![target])],
                    documented,
                    return_documented,
                    direct_groups,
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
            record_union_variants(&mut variant.union_variants, current.params);
            variant.facts = current;
            variant.releases.first = variant.releases.first.min(releases.first);
            variant.releases.last = variant.releases.last.max(releases.last);
            let target = (releases, segment.profiles);
            targets.push(target);
            add_bearers(groups, bearers, target);
            if let Some(signature) = direct {
                match direct_groups
                    .iter_mut()
                    .find(|(existing, _)| crate::direct::same_abi(existing, signature))
                {
                    Some((_, targets)) => targets.push(target),
                    None => direct_groups.push((signature, vec![target])),
                }
            }
            for ((documents, return_documents), target) in documents {
                add_documents(documented, documents, target);
                add_documents(return_documented, return_documents, target);
            }
        }

        Ok(variants
            .into_iter()
            .map(
                |(_, mut variant, targets, groups, documented, return_documented, direct_groups)| {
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
                    variant.cfg = Some(if channel == Channel::System {
                        cfg::releases(&bundled.catalog, targets.iter().map(|(r, _)| *r))
                    } else {
                        cfg::targets(&bundled.catalog, targets)
                    });
                    variant.bearers = bearer_groups(&bundled.catalog, groups);
                    variant.documented =
                        documented_groups(&bundled.catalog, documented, channel == Channel::System);
                    variant.return_documented = documented_groups(
                        &bundled.catalog,
                        return_documented,
                        channel == Channel::System,
                    );
                    variant.direct = direct_groups
                        .into_iter()
                        .map(|(signature, targets)| {
                            (signature, cfg::targets(&bundled.catalog, targets))
                        })
                        .collect();
                    variant
                },
            )
            .collect())
    }
}

fn record_union_variants<'a>(
    seen: &mut Vec<(usize, Vec<&'a [UnionVariant]>)>,
    members: &'a [Field],
) {
    for (position, member) in members.iter().enumerate() {
        let FieldType::Union { variants, .. } = &member.ty else {
            continue;
        };
        let variants = variants.as_slice();
        match seen.iter_mut().find(|(pos, _)| *pos == position) {
            Some((_, list)) => {
                if !list.contains(&variants) {
                    list.push(variants);
                }
            }
            None => seen.push((position, vec![variants])),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::InputField;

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
                == tokens
                    .matches("# [cfg (all (feature = \"_stm32wb\" , feature = \"_ble\"))]")
                    .count(),
            "available on every STM32WB BLE target: {tokens}"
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
        assert!(
            fixed_only.contains("filled = filled . checked_add (8usize)"),
            "{fixed_only}"
        );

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
            fixed_then_counted.contains("filled = filled . checked_add (4usize)"),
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
                "one layout throughout 1.17.0..=1.25.0; `whitelist_entry` cannot end before 1.18.0"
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
        assert!(tokens.contains("if __count > 35usize"), "{tokens}");
        assert!(tokens.contains("__count . checked_mul (7usize)"), "{tokens}");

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
            tokens.contains("type Params = __HalWriteConfigDataEncodedParams < 'a > ;"),
            "{tokens}"
        );
        assert!(
            !tokens.contains("WriteHci for HalWriteConfigDataParams"),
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
        // v1.25.0 switches aci_gatt_add_service to a ternary, so both variant
        // tables are checked against Uuid.
        assert!(
            tokens.contains("union_matches :: < Uuid > (& [(2u64 , 16usize)] , :: core :: option :: Option :: Some (2usize) , 1usize ,)"),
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
        let tokens = expand_system(
            "SHCI_C2_FUS_GetState => FusGetState {} -> FusState { state: u8, error_code: Option<u8> }",
        )
        .unwrap();
        assert!(tokens.contains("SystemCommand for FusGetState"), "{tokens}");
        assert!(tokens.contains("const OPCODE : u16 = 64594u16"), "{tokens}");
        assert!(tokens.contains("type Response = FusState"), "{tokens}");
        assert!(
            tokens.matches("# [cfg (").count()
                == tokens.matches("# [cfg (feature = \"_stm32wb\")]").count(),
            "system commands do not require a BLE stack profile: {tokens}"
        );
        assert!(!tokens.contains("cmd !"), "{tokens}");

        // Status-returning system commands decode ShciStatus before return fields.
        let tokens = expand_system("SHCI_C2_THREAD_Init => ThreadInit {}").unwrap();
        assert!(
            tokens.contains("type Response = :: core :: result :: Result < () , :: stm32wb_hci :: wire :: OrUnknown < :: stm32wb_hci :: shci :: ShciStatus >>"),
            "{tokens}"
        );

        // Release-limited system commands gate on releases alone, without any stack-*.
        let tokens =
            expand_system("SHCI_C2_SetSystemClock => SetSystemClock { clock_sel: u8 }").unwrap();
        assert!(tokens.contains("feature = \"fw_1_17_3\""), "{tokens}");
        assert!(!tokens.contains("stack-"), "{tokens}");
        assert!(!tokens.contains("_ble"), "{tokens}");

        // Trailing byte slices carry their length in the HCI header without a count field.
        let tokens = expand_system(
            "SHCI_C2_LLDTESTS_Init => LldTestsInit { #[wire(name = \"p_param\")] param: &'a [u8] }",
        )
        .unwrap();
        assert!(tokens.contains("writer . write_all (self . param)"), "{tokens}");
        assert!(tokens.contains("capacity : 255usize"), "{tokens}");
        let error = expand_system(
            "SHCI_C2_LLDTESTS_Init => LldTestsInit { #[wire(name = \"p_param\")] param: u8 }",
        )
        .unwrap_err();
        assert!(error.contains("&'a [u8]"), "{error}");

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
                .contains("documents privacy_enabled as one of 0, 2 on STM32WB in 1.15.0..=1.25.0"),
            "{tokens}"
        );
        assert!(
            tokens.contains("flags_documented :: < Role > (15u64)"),
            "{tokens}"
        );
        assert!(
            tokens.contains(
                "documents Role as the flags 0x1, 0x2, 0x4, 0x8 on STM32WB in 1.15.0..=1.25.0"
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
                "documents Conn_Interval_Min in units of 1250 µs on STM32WB in 1.15.0..=1.25.0"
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
                "the catalog documents the lengths 6 bytes at 0, 16 bytes at 8, 16 bytes at 24, 6 bytes at 46 for Offset on STM32WB in 1.15.0..=1.25.0"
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
            tokens.contains("in 1.17.0..=1.25.0; declare it AttBearer"),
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
