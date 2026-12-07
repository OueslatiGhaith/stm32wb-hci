//! Print the Cargo feature sets of every distinct bundled target, one per line.
//!
//! Used by CI to not pull in `stm32wb-catalog-extract`'s heavy dependencies.
//!
//! Usage:
//! - `cargo run -q -p stm32wb-catalog --example targets`
//! - `cargo run -q -p stm32wb-catalog --example targets -- --platform stm32wba`
//! - `cargo run -q -p stm32wb-catalog --example targets -- --system`

use std::env;
use std::process::ExitCode;

use stm32wb_catalog::{Platform, bundled};

fn main() -> ExitCode {
    match run(env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let mut platform = Platform::Stm32wb;
    let mut system = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--platform" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value for --platform".to_owned())?;

                platform = match value.as_str() {
                    "stm32wb" => Platform::Stm32wb,
                    "stm32wba" => Platform::Stm32wba,
                    other => return Err(format!("unknown platform `{other}`")),
                };
            }
            "--system" => system = true,
            other => return Err(format!("unknown argument `{other}`")),
        }
    }

    let catalog = bundled(platform).map_err(|error| error.to_string())?;
    if system {
        for release in catalog.distinct_system_releases() {
            println!("{}", platform.release_feature(release));
        }
    } else {
        for target in catalog.distinct_targets() {
            println!("{}", target.features());
        }
    }

    Ok(())
}
