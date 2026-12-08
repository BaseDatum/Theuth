//! `t __cargo-shim [--tool cargo|rustc] -- <args...>`: machine-wide build-slot
//! shim entry point.
//!
//! Runs before Tokio, clap, or logging initialization so light subcommands
//! (`cargo fmt`, `cargo metadata`, `cargo --version`) and nested invocations
//! (`THEUTH_BUILD_SLOT` set) pass straight through with minimal startup cost.

use std::ffi::OsString;
use std::path::Path;

use figment::Figment;
use figment::providers::{Format, Yaml};
use platform::build_slots::{BuildsConfig, ShimRunOptions};

/// Parse `args` (argv after `__cargo-shim`), load `builds` config from
/// `<data_dir>/config.yaml`, and execute the build-slot shim.
pub fn run(args: Vec<OsString>) -> i32 {
    let (tool, tool_args) = parse_shim_args(args);
    let data_dir = platform::env::data_dir();
    let cfg = load_builds_config(&data_dir);
    let opts = ShimRunOptions::from_env(&data_dir, cfg);
    platform::build_slots::run_shim(&tool, &tool_args, opts)
}

/// Extract optional `--tool <name>` and `--` separator; defaults to `"cargo"`.
fn parse_shim_args(args: Vec<OsString>) -> (String, Vec<OsString>) {
    let mut iter = args.into_iter().peekable();
    let mut tool = "cargo".to_owned();
    if iter.peek().and_then(|s| s.to_str()) == Some("--tool") {
        let _ = iter.next();
        if let Some(name) = iter.next() {
            tool = name.to_string_lossy().into_owned();
        }
    }
    if iter.peek().and_then(|s| s.to_str()) == Some("--") {
        let _ = iter.next();
    }
    (tool, iter.collect())
}

/// Read `builds` from `<data_dir>/config.yaml` (defaults when absent or invalid).
fn load_builds_config(data_dir: &Path) -> BuildsConfig {
    let config_path = data_dir.join("config.yaml");
    if !config_path.is_file() {
        return BuildsConfig::default();
    }
    Figment::new()
        .merge(Yaml::file(&config_path))
        .extract_inner::<BuildsConfig>("builds")
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_shim_args_handles_tool_flag_and_default() {
        let (tool, rest) = parse_shim_args(
            ["--tool", "rustc", "--", "src/main.rs"]
                .into_iter()
                .map(OsString::from)
                .collect(),
        );
        assert_eq!(tool, "rustc");
        assert_eq!(rest, vec![OsString::from("src/main.rs")]);

        let (tool, rest) = parse_shim_args(
            ["build", "--release"]
                .into_iter()
                .map(OsString::from)
                .collect(),
        );
        assert_eq!(tool, "cargo");
        assert_eq!(
            rest,
            vec![OsString::from("build"), OsString::from("--release")]
        );
    }

    #[test]
    fn load_builds_config_reads_yaml_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_builds_config(dir.path()), BuildsConfig::default());

        std::fs::write(
            dir.path().join("config.yaml"),
            "builds:\n  max_concurrent: 2\n  min_free_memory_pct: 30\n  real_cargo: /opt/rust/bin/cargo\n  real_rustc: /opt/rust/bin/rustc\n",
        )
        .unwrap();
        assert_eq!(
            load_builds_config(dir.path()),
            BuildsConfig {
                max_concurrent: 2,
                min_free_memory_pct: 30,
                real_cargo: Some(std::path::PathBuf::from("/opt/rust/bin/cargo")),
                real_rustc: Some(std::path::PathBuf::from("/opt/rust/bin/rustc")),
            }
        );
    }
}
