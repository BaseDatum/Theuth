//! Configuration for the native CAD plugin (`cad:` in `config.yaml`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::paths::expand_tilde;

/// Default per-call timeout for blocking CAD operations (seconds).
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// Minimum allowed timeout (seconds) to avoid accidental zero timeouts.
const MIN_TIMEOUT_SECS: u64 = 5;

/// `cad:` config section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CadConfig {
    /// Enable the native CAD tools. Default: `true`.
    pub enabled: bool,
    /// Directory searched for AutoCAD `.shx` vector fonts (passed through as `shx_dir` /
    /// `--shx-dir`). Defaults to `<data_dir>/cad/fonts` (`~/.theuth/cad/fonts`).
    pub shx_dir: Option<PathBuf>,
    /// Per-call timeout in seconds for blocking CAD work. Default: `120`.
    pub timeout_secs: u64,
}

impl Default for CadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            shx_dir: None,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

impl CadConfig {
    /// Resolve the effective SHX font directory, expanding a leading `~` and defaulting to
    /// `<data_dir>/cad/fonts`.
    pub fn resolved_shx_dir(&self, data_dir: &Path) -> PathBuf {
        match &self.shx_dir {
            Some(p) if !p.as_os_str().is_empty() => expand_tilde(p),
            _ => data_dir.join("cad").join("fonts"),
        }
    }

    /// Per-call execution timeout.
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.max(MIN_TIMEOUT_SECS))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_shx_dir_is_under_data_dir() {
        let cfg = CadConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.timeout(), Duration::from_secs(DEFAULT_TIMEOUT_SECS));
        let data_dir = PathBuf::from("/tmp/theuth-home");
        assert_eq!(
            cfg.resolved_shx_dir(&data_dir),
            PathBuf::from("/tmp/theuth-home/cad/fonts")
        );
    }

    #[test]
    fn explicit_shx_dir_overrides_default() {
        let cfg = CadConfig {
            shx_dir: Some(PathBuf::from("/opt/shx-fonts")),
            timeout_secs: 45,
            ..Default::default()
        };
        assert_eq!(
            cfg.resolved_shx_dir(Path::new("/tmp/theuth-home")),
            PathBuf::from("/opt/shx-fonts")
        );
        assert_eq!(cfg.timeout(), Duration::from_secs(45));
    }

    #[test]
    fn tilde_shx_dir_expands_against_home() {
        let cfg = CadConfig {
            shx_dir: Some(PathBuf::from("~/.theuth/cad/fonts")),
            ..Default::default()
        };
        let resolved = cfg.resolved_shx_dir(Path::new("/unused"));
        if let Some(home) = dirs::home_dir() {
            assert_eq!(resolved, home.join(".theuth/cad/fonts"));
        }
    }
}
