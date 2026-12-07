//! `#[cfg]` predicates selecting the targets a catalog entry exists on.

use std::collections::BTreeSet;

use proc_macro2::TokenStream;
use quote::quote;
use stm32wb_catalog::{Catalog, CommandScope, Platform, Profile, ReleaseRange, Version};

/// The `#[cfg]` predicate of every target across `platforms` whose stack
/// implements the command `c_name`.
pub fn command_available(c_name: &syn::Ident, platforms: &[Platform]) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(c_name.span(), message);
    let name = c_name.to_string();
    let predicate_for = |platform: Platform| -> syn::Result<Option<TokenStream>> {
        let bundled = stm32wb_catalog::bundled(platform)
            .map_err(|failure| error(format!("the bundled catalog is invalid: {failure}")))?;
        let Some(command) = bundled.catalog.command_named(&name) else {
            return Ok(None);
        };
        let segments = bundled
            .command_segments(&name)
            .map_err(|failure| error(failure.to_string()))?;
        let active: Vec<_> = segments
            .iter()
            .filter(|segment| segment.entry.excluded.is_none())
            .map(|segment| (segment.releases, segment.profiles))
            .collect();
        if active.is_empty() {
            return Ok(None);
        }
        let predicate = if command.scope == CommandScope::System {
            releases(&bundled.catalog, active.into_iter().map(|(r, _)| r))
        } else {
            targets(&bundled.catalog, active)
        };
        Ok(Some(predicate))
    };

    if let Some(active) = crate::active_platform() {
        if !platforms.contains(&active) {
            return Ok(quote!(any()));
        }
        if let Some(predicate) = predicate_for(active)? {
            return Ok(predicate);
        }
        for &other in platforms.iter().filter(|&&platform| platform != active) {
            if predicate_for(other)?.is_some() {
                return Ok(quote!(any()));
            }
        }
        return if let [platform] = platforms {
            Err(error(format!(
                "{c_name} exists in no {} release",
                platform.package()
            )))
        } else {
            Err(error(format!("{c_name} exists in no release")))
        };
    }

    let mut predicates = Vec::new();
    for &platform in platforms {
        if let Some(predicate) = predicate_for(platform)? {
            predicates.push(predicate);
        }
    }
    match predicates.as_slice() {
        [] => {
            if let [platform] = platforms {
                Err(error(format!(
                    "{c_name} exists in no {} release",
                    platform.package()
                )))
            } else {
                Err(error(format!("{c_name} exists in no release")))
            }
        }
        [only] => Ok(only.clone()),
        many => Ok(quote!(any(#(#many),*))),
    }
}

/// The predicate enabling an item on every `(release, profile)` pair of the
/// catalog's platform the segments cover. On STM32WB, BLE items covering every
/// target still require `_ble` so a release-only build exposes SHCI without BLE.
pub fn targets<'a>(
    catalog: &Catalog,
    segments: impl IntoIterator<Item = (ReleaseRange, &'a [Profile])>,
) -> TokenStream {
    let segments = segments.into_iter().collect::<Vec<_>>();
    let covered = segments
        .iter()
        .flat_map(|(releases, profiles)| {
            releases_in(catalog, *releases)
                .flat_map(move |release| profiles.iter().map(move |profile| (release, *profile)))
        })
        .collect::<BTreeSet<_>>();
    if covered.len() == catalog.targets().count() {
        let feature = catalog.platform.feature();
        return match catalog.platform {
            Platform::Stm32wb => quote!(all(feature = #feature, feature = "_ble")),
            Platform::Stm32wba => quote!(feature = #feature),
        };
    }
    let alternatives = segments.iter().map(|(releases, profiles)| {
        let releases = releases_in(catalog, *releases)
            .map(|release| catalog.platform.release_feature(release));
        let profiles = profiles.iter().map(|profile| profile.feature_name());
        quote! {
            all(
                any(#(feature = #releases),*),
                any(#(feature = #profiles),*)
            )
        }
    });
    quote!(any(#(#alternatives),*))
}

/// The predicate enabling a system (SHCI) item on every release of the
/// catalog's platform the ranges cover, without requiring any BLE stack profile.
pub fn releases(
    catalog: &Catalog,
    ranges: impl IntoIterator<Item = ReleaseRange>,
) -> TokenStream {
    let covered = ranges
        .into_iter()
        .flat_map(|range| releases_in(catalog, range))
        .collect::<BTreeSet<_>>();
    if covered.len() == catalog.versions().count() {
        let feature = catalog.platform.feature();
        return quote!(feature = #feature);
    }
    let releases = covered
        .into_iter()
        .map(|release| catalog.platform.release_feature(release));
    quote!(any(#(feature = #releases),*))
}

/// `#[cfg(predicate)]`.
pub fn attr(predicate: &TokenStream) -> TokenStream {
    quote!(#[cfg(#predicate)])
}

fn releases_in(catalog: &Catalog, range: ReleaseRange) -> impl Iterator<Item = Version> + '_ {
    catalog
        .versions()
        .filter(move |release| range.contains(*release))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_available_covers_every_platform_with_the_command() {
        let ident = quote::format_ident!("aci_write_config_data");
        let tokens = command_available(&ident, &Platform::ALL)
            .unwrap()
            .to_string();
        assert!(tokens.contains("fw_1_23_0"), "{tokens}");
        assert!(tokens.contains("wba_1_7_0"), "{tokens}");
        assert!(!tokens.contains("fw_1_22_1"), "{tokens}");
        assert!(!tokens.contains("wba_1_6_1"), "{tokens}");
    }

    #[test]
    fn command_available_handles_single_platform_commands() {
        let ident = quote::format_ident!("aci_gap_adv_set_periodic_enable");
        let tokens = command_available(&ident, &Platform::ALL)
            .unwrap()
            .to_string();
        assert!(tokens.contains("wba_"), "{tokens}");
        assert!(!tokens.contains("fw_"), "{tokens}");
    }

    #[test]
    fn command_available_rejects_unknown_commands() {
        let ident = quote::format_ident!("aci_does_not_exist");
        let error = command_available(&ident, &Platform::ALL)
            .unwrap_err()
            .to_string();
        assert!(error.contains("exists in no release"), "{error}");
    }
}
