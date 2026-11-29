//! `#[cfg]` predicates selecting the targets a catalog entry exists on.

use std::collections::BTreeSet;

use proc_macro2::TokenStream;
use quote::quote;
use stm32wb_catalog::{Catalog, Platform, Profile, ReleaseRange, Version};

/// The `#[cfg]` predicate of every target across `platforms` whose stack
/// implements the command `c_name`.
pub fn command_available(c_name: &syn::Ident, platforms: &[Platform]) -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(c_name.span(), message);
    let name = c_name.to_string();
    let mut predicates = Vec::new();
    for &platform in platforms {
        let bundled = stm32wb_catalog::bundled(platform)
            .map_err(|failure| error(format!("the bundled catalog is invalid: {failure}")))?;
        if bundled.catalog.command_named(&name).is_none() {
            continue;
        }
        let segments = bundled
            .command_segments(&name)
            .map_err(|failure| error(failure.to_string()))?;
        let active: Vec<_> = segments
            .iter()
            .filter(|segment| segment.entry.excluded.is_none())
            .map(|segment| (segment.releases, segment.profiles))
            .collect();
        if !active.is_empty() {
            predicates.push(targets(&bundled.catalog, active));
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
/// catalog's platform the segments cover: the platform's feature when they
/// cover every target.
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
        return quote!(feature = #feature);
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
