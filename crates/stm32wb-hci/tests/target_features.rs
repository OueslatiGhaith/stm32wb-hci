//! The target-selecting Cargo features must match the bundled catalogs.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use stm32wb_catalog::{Platform, Profile, bundled};

fn features() -> toml::Table {
    include_str!("../Cargo.toml")
        .parse::<toml::Table>()
        .unwrap()["features"]
        .as_table()
        .unwrap()
        .clone()
}

/// The features `feature` enables.
fn enabled(features: &toml::Table, feature: &str) -> Vec<String> {
    features[feature]
        .as_array()
        .unwrap()
        .iter()
        .map(|enabled| enabled.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn release_features_match_the_catalogs() {
    let features = features();
    for platform in Platform::ALL {
        let declared = features
            .keys()
            .filter(|feature| feature.starts_with(platform.release_feature_prefix()))
            .cloned()
            .collect::<BTreeSet<_>>();
        let catalog = bundled(platform)
            .unwrap()
            .catalog
            .versions()
            .map(|release| platform.release_feature(release))
            .collect::<BTreeSet<_>>();
        assert_eq!(declared, catalog);
        for feature in &declared {
            assert_eq!(
                enabled(&features, feature),
                [platform.feature()],
                "{feature}"
            );
        }
    }
}

#[test]
fn profile_features_match_the_catalogs() {
    let features = features();
    let declared = features
        .keys()
        .filter(|feature| feature.starts_with("stack-"))
        .cloned()
        .collect::<BTreeSet<_>>();
    let profiles = Profile::ALL
        .iter()
        .map(|profile| profile.feature_name())
        .collect::<BTreeSet<_>>();
    assert_eq!(declared, profiles);
    for platform in Platform::ALL {
        assert_eq!(bundled(platform).unwrap().catalog.platform, platform);
        for profile in platform.profiles() {
            assert_eq!(
                enabled(&features, &profile.feature_name()),
                [platform.feature(), "_ble"],
                "{profile}"
            );
        }
    }
}

#[test]
fn platform_features_enable_nothing() {
    let features = features();
    for platform in Platform::ALL {
        assert!(enabled(&features, platform.feature()).is_empty());
    }
    assert!(enabled(&features, "_ble").is_empty());
}

#[test]
fn the_default_target_is_the_newest_full_extended_binary() {
    let manifest = include_str!("../Cargo.toml")
        .parse::<toml::Table>()
        .unwrap();
    let newest = bundled(Platform::Stm32wb)
        .unwrap()
        .catalog
        .versions()
        .last()
        .unwrap();
    let default = manifest["features"]["default"].as_array().unwrap();
    assert!(
        default.contains(&Platform::Stm32wb.release_feature(newest).into()),
        "{default:?}"
    );
    assert!(
        default.contains(&Profile::FullExtended.feature_name().into()),
        "{default:?}"
    );
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Library code outside `mod tests` must gate on the monotonic `wb_since_*` /
/// `wb_before_*` / `wba_since_*` / `wba_before_*` cfgs emitted by `build.rs`
/// rather than naming `fw_*` or `wba_*` Cargo features directly.
#[test]
fn library_code_uses_monotonic_release_cfgs() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_sources(&src_dir, &mut files);
    assert!(!files.is_empty());

    let mut violations = Vec::new();
    for path in files {
        let content = fs::read_to_string(&path).unwrap();
        let mut test_brace_depth: usize = 0;
        for (index, raw_line) in content.lines().enumerate() {
            let code = raw_line.split("//").next().unwrap_or("");
            if test_brace_depth == 0 {
                if code.trim_start().starts_with("mod tests") && code.contains('{') {
                    test_brace_depth = code.matches('{').count() - code.matches('}').count();
                    continue;
                }
                let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
                if compact.contains("feature=\"fw_") || compact.contains("feature=\"wba_") {
                    violations.push(format!(
                        "{}:{}: {}",
                        path.strip_prefix(env!("CARGO_MANIFEST_DIR"))
                            .unwrap_or(&path)
                            .display(),
                        index + 1,
                        raw_line.trim()
                    ));
                }
            } else {
                test_brace_depth = test_brace_depth + code.matches('{').count()
                    - code.matches('}').count();
            }
        }
    }
    assert!(
        violations.is_empty(),
        "use monotonic wb_since_*/wb_before_*/wba_since_*/wba_before_* cfgs instead of release features:\n{}",
        violations.join("\n")
    );
}
