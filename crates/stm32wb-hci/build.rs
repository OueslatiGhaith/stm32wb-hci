//! Emit monotonic `wb_since_*` / `wb_before_*` and `wba_since_*` / `wba_before_*`
//! cfgs from the release features declared in `Cargo.toml`.

use std::env;
use std::fs;
use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=Cargo.toml");

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set");
    let manifest = fs::read_to_string(Path::new(&manifest_dir).join("Cargo.toml"))
        .expect("read Cargo.toml");

    let wb = parse_releases(&manifest, "fw_");
    let wba = parse_releases(&manifest, "wba_");

    let selected_wb = selected_releases("fw_", &wb);
    let selected_wba = selected_releases("wba_", &wba);

    // Emit active cfgs only when a single release is selected across both
    // platforms; otherwise leave `check_target!()` to report the invalid set.
    let (active_wb, active_wba) = match (selected_wb.as_slice(), selected_wba.as_slice()) {
        (&[release], &[]) => {
            println!("cargo::rustc-env=STM32WB_HCI_PLATFORM=stm32wb");
            println!("cargo::rustc-env=STM32WB_HCI_DIRECT=0");
            (Some(release), None)
        }
        (&[], &[release]) => {
            println!("cargo::rustc-env=STM32WB_HCI_PLATFORM=stm32wba");
            let direct = if env::var_os("CARGO_FEATURE_DIRECT").is_some() {
                "1"
            } else {
                "0"
            };
            println!("cargo::rustc-env=STM32WB_HCI_DIRECT={direct}");
            (None, Some(release))
        }
        _ => (None, None),
    };

    emit("wb", &wb, active_wb);
    emit("wba", &wba, active_wba);
}

fn parse_releases(manifest: &str, prefix: &str) -> Vec<(u16, u16, u16)> {
    let mut in_features = false;
    let mut releases = Vec::new();
    for raw_line in manifest.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_features = section.trim() == "features";
            continue;
        }
        if !in_features {
            continue;
        }
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        let Some(version) = key.trim().strip_prefix(prefix) else {
            continue;
        };
        let mut parts = version.split('_');
        let parse_part = |part: Option<&str>| -> u16 {
            part.expect("major_minor_patch release feature")
                .parse()
                .expect("numeric release component")
        };
        let major = parse_part(parts.next());
        let minor = parse_part(parts.next());
        let patch = parse_part(parts.next());
        assert!(parts.next().is_none(), "unexpected release feature {key}");
        releases.push((major, minor, patch));
    }
    releases.sort_unstable();
    releases.dedup();
    assert!(!releases.is_empty(), "no {prefix}* release features found");
    releases
}

fn selected_releases(prefix: &str, releases: &[(u16, u16, u16)]) -> Vec<(u16, u16, u16)> {
    let env_prefix = prefix.to_ascii_uppercase();
    releases
        .iter()
        .copied()
        .filter(|&(maj, min, pat)| {
            env::var_os(format!("CARGO_FEATURE_{env_prefix}{maj}_{min}_{pat}")).is_some()
        })
        .collect()
}

fn emit(cfg_prefix: &str, releases: &[(u16, u16, u16)], active: Option<(u16, u16, u16)>) {
    for &(maj, min, pat) in releases {
        let since = format!("{cfg_prefix}_since_{maj}_{min}_{pat}");
        let before = format!("{cfg_prefix}_before_{maj}_{min}_{pat}");
        println!("cargo::rustc-check-cfg=cfg({since})");
        println!("cargo::rustc-check-cfg=cfg({before})");
        if let Some(current) = active {
            if current >= (maj, min, pat) {
                println!("cargo::rustc-cfg={since}");
            } else {
                println!("cargo::rustc-cfg={before}");
            }
        }
    }
}
