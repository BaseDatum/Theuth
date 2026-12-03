//! Hard caps, defaults, and `agent.three_d` configuration (design doc 236 §11, contract §2 & §5).

use serde::{Deserialize, Serialize};

/// Maximum number of layers in a `.scene3d` document.
pub const MAX_LAYERS: usize = 8;
/// Maximum number of points in a `points` layer.
pub const MAX_POINTS: usize = 20_000;
/// Maximum number of segments in a `lines` layer.
pub const MAX_SEGMENTS: usize = 20_000;
/// Maximum number of triangles in a `mesh` layer.
pub const MAX_TRIANGLES: usize = 50_000;
/// Maximum grid dimension per axis (`nx`, `ny`) in a `surface` layer.
pub const MAX_SURFACE: usize = 256;
/// Maximum number of nodes in a `graph` layer.
pub const MAX_NODES: usize = 2_000;
/// Maximum number of edges in a `graph` layer.
pub const MAX_EDGES: usize = 8_000;
/// Maximum number of bars in a `bars` layer.
pub const MAX_BARS: usize = 5_000;
/// Maximum number of labels in a `labels` layer.
pub const MAX_LABELS: usize = 200;
/// Maximum serialized byte size of an inline fence or Deck section `.scene3d` spec (256 KiB).
pub const MAX_SPEC_BYTES: usize = 262_144;
/// Maximum serialized byte size of a `.scene3d` artifact (1 MiB).
pub const MAX_ARTIFACT_SPEC_BYTES: usize = 1_048_576;

/// Maximum length of a `Scene3d::title` in Unicode scalar values.
pub const MAX_TITLE_CHARS: usize = 120;
/// Maximum length of a `Scene3d::caption` in Unicode scalar values.
pub const MAX_CAPTION_CHARS: usize = 400;
/// Maximum length of an axis label in Unicode scalar values.
pub const MAX_AXIS_LABEL_CHARS: usize = 40;
/// Maximum length of a layer/legend/item label in Unicode scalar values.
pub const MAX_ITEM_LABEL_CHARS: usize = 120;
/// Default tick count on axes.
pub const DEFAULT_TICKS: u32 = 5;
/// Maximum tick count on axes.
pub const MAX_TICKS: u32 = 20;

/// Minimum allowed `max_statements` per eval.
pub const MIN_MAX_STATEMENTS: usize = 16;
/// Default `max_statements` per eval.
pub const DEFAULT_MAX_STATEMENTS: usize = 512;
/// Hard ceiling for `max_statements` per eval.
pub const HARD_MAX_STATEMENTS: usize = 4_096;

/// Minimum allowed `max_faces_per_part` per eval.
pub const MIN_MAX_FACES_PER_PART: usize = 1_000;
/// Default `max_faces_per_part` per eval.
pub const DEFAULT_MAX_FACES_PER_PART: usize = 50_000;
/// Hard ceiling for `max_faces_per_part` per eval.
pub const HARD_MAX_FACES_PER_PART: usize = 200_000;

/// Minimum allowed wall-clock eval timeout (ms).
pub const MIN_EVAL_MS: u64 = 200;
/// Default wall-clock eval timeout (ms).
pub const DEFAULT_EVAL_MS: u64 = 2_000;
/// Hard ceiling for wall-clock eval timeout (ms).
pub const HARD_MAX_EVAL_MS: u64 = 10_000;

/// Default abandoned eval (zombie) budget before refusing new evals.
pub const DEFAULT_MAX_ZOMBIES: usize = 2;
/// Hard ceiling for abandoned eval (zombie) budget.
pub const HARD_MAX_ZOMBIES: usize = 4;

/// Minimum concurrent evals per engine.
pub const MIN_CONCURRENT: usize = 1;
/// Default concurrent evals per engine.
pub const DEFAULT_CONCURRENT: usize = 2;
/// Hard ceiling for concurrent evals per engine.
pub const HARD_MAX_CONCURRENT: usize = 4;
/// Wait timeout (ms) when acquiring a concurrency permit.
pub const CONCURRENT_WAIT_MS: u64 = 10_000;

/// Minimum per-session evals per minute.
pub const MIN_EVALS_PER_MIN: u32 = 1;
/// Default per-session evals per minute.
pub const DEFAULT_EVALS_PER_MIN: u32 = 30;
/// Hard ceiling for per-session evals per minute.
pub const HARD_MAX_EVALS_PER_MIN: u32 = 120;
/// Token-bucket burst allowance per session.
pub const EVAL_BURST: u32 = 5;

/// Minimum GLB artifact ceiling (1 MiB).
pub const MIN_GLB_MAX_BYTES: u64 = 1024 * 1024;
/// Default GLB artifact ceiling (16 MiB).
pub const DEFAULT_GLB_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Hard ceiling for GLB artifact size (32 MiB).
pub const HARD_MAX_GLB_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Minimum PNG byte ceiling (256 KiB).
pub const MIN_PNG_MAX_BYTES: u64 = 256 * 1024;
/// Default PNG byte ceiling (4 MiB).
pub const DEFAULT_PNG_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Hard ceiling for PNG byte size (4 MiB).
pub const HARD_MAX_PNG_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Minimum inline `.scene3d` spec byte ceiling (16 KiB).
pub const MIN_SCENE_MAX_BYTES: u64 = 16 * 1024;
/// Default inline `.scene3d` spec byte ceiling (256 KiB).
pub const DEFAULT_SCENE_MAX_BYTES: u64 = MAX_SPEC_BYTES as u64;
/// Hard ceiling for inline `.scene3d` spec bytes (1 MiB).
pub const HARD_MAX_SCENE_MAX_BYTES: u64 = MAX_ARTIFACT_SPEC_BYTES as u64;

/// Minimum preview PNG edge length (px).
pub const MIN_PREVIEW_SIZE: u32 = 128;
/// Default preview PNG edge length (px).
pub const DEFAULT_PREVIEW_SIZE: u32 = 1024;
/// Maximum preview PNG edge length (px).
pub const HARD_MAX_PREVIEW_SIZE: u32 = 2048;

/// Which rendering backend to use for offscreen pictures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Renderer {
    /// Use GPU when available for hero/viz shots, CPU for model thumbnails and fallback.
    #[default]
    Auto,
    /// Force the pure-Rust CPU renderer for everything (no GPU device).
    Cpu,
    /// Prefer GPU rendering whenever supported.
    Gpu,
}

/// Picture background appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    /// Follow the connected client's appearance.
    #[default]
    Auto,
    /// Dark theme background and palette.
    Dark,
    /// Light theme background and palette.
    Light,
}

/// `agent.three_d` configuration section (design doc 236 §11, contract §5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreeDConfig {
    /// Enable the 3D tools and viewer; when `false`, fences fall back to text.
    pub enabled: bool,
    /// Maximum forma script statements per evaluation (`16..=4096`).
    pub max_statements: usize,
    /// Maximum faces per generated part (`1000..=200000`).
    pub max_faces_per_part: usize,
    /// Wall-clock timeout per evaluation in milliseconds (`200..=10000`).
    pub eval_ms: u64,
    /// Abandoned evaluations tolerated before refusing new ones (`0..=4`).
    pub max_zombies: usize,
    /// Maximum concurrent evaluations per engine (`1..=4`).
    pub concurrent: usize,
    /// Maximum evaluations per session per minute (`1..=120`).
    pub evals_per_min: u32,
    /// Maximum GLB artifact size in bytes (`1 MiB..=32 MiB`).
    pub glb_max_bytes: u64,
    /// Maximum rendered PNG size in bytes (`256 KiB..=4 MiB`).
    pub png_max_bytes: u64,
    /// Maximum inline `.scene3d` spec size in bytes (`16 KiB..=1 MiB`).
    pub scene_max_bytes: u64,
    /// Preferred offscreen renderer.
    pub renderer: Renderer,
    /// Default preview PNG edge size in pixels (`128..=2048`).
    pub preview_size: u32,
    /// Picture background appearance.
    pub appearance: Appearance,
}

impl Default for ThreeDConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_statements: DEFAULT_MAX_STATEMENTS,
            max_faces_per_part: DEFAULT_MAX_FACES_PER_PART,
            eval_ms: DEFAULT_EVAL_MS,
            max_zombies: DEFAULT_MAX_ZOMBIES,
            concurrent: DEFAULT_CONCURRENT,
            evals_per_min: DEFAULT_EVALS_PER_MIN,
            glb_max_bytes: DEFAULT_GLB_MAX_BYTES,
            png_max_bytes: DEFAULT_PNG_MAX_BYTES,
            scene_max_bytes: DEFAULT_SCENE_MAX_BYTES,
            renderer: Renderer::Auto,
            preview_size: DEFAULT_PREVIEW_SIZE,
            appearance: Appearance::Auto,
        }
    }
}

/// Effective, clamped runtime limits derived from [`ThreeDConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Whether the 3D subsystem is enabled.
    pub enabled: bool,
    /// Clamped statement cap per eval.
    pub max_statements: usize,
    /// Clamped face cap per part.
    pub max_faces_per_part: usize,
    /// Clamped wall-clock eval timeout in milliseconds.
    pub eval_ms: u64,
    /// Clamped abandoned-eval (zombie) cap.
    pub max_zombies: usize,
    /// Clamped concurrency cap.
    pub concurrent: usize,
    /// Clamped per-session evals per minute.
    pub evals_per_min: u32,
    /// Per-session token-bucket burst size.
    pub eval_burst: u32,
    /// Clamped GLB artifact ceiling in bytes.
    pub glb_max_bytes: u64,
    /// Clamped PNG ceiling in bytes.
    pub png_max_bytes: u64,
    /// Clamped inline scene spec ceiling in bytes.
    pub scene_max_bytes: u64,
    /// Effective renderer mode.
    pub renderer: Renderer,
    /// Clamped preview edge size in pixels.
    pub preview_size: u32,
    /// Effective appearance.
    pub appearance: Appearance,
}

impl Default for Limits {
    fn default() -> Self {
        Self::from_config(&ThreeDConfig::default())
    }
}

impl Limits {
    /// Clamp every key in `cfg` to its documented `[min, hard_max]` range.
    pub fn from_config(cfg: &ThreeDConfig) -> Self {
        let evals_per_min = cfg
            .evals_per_min
            .clamp(MIN_EVALS_PER_MIN, HARD_MAX_EVALS_PER_MIN);
        Self {
            enabled: cfg.enabled,
            max_statements: cfg
                .max_statements
                .clamp(MIN_MAX_STATEMENTS, HARD_MAX_STATEMENTS),
            max_faces_per_part: cfg
                .max_faces_per_part
                .clamp(MIN_MAX_FACES_PER_PART, HARD_MAX_FACES_PER_PART),
            eval_ms: cfg.eval_ms.clamp(MIN_EVAL_MS, HARD_MAX_EVAL_MS),
            max_zombies: cfg.max_zombies.min(HARD_MAX_ZOMBIES),
            concurrent: cfg.concurrent.clamp(MIN_CONCURRENT, HARD_MAX_CONCURRENT),
            evals_per_min,
            eval_burst: EVAL_BURST.min(evals_per_min).max(1),
            glb_max_bytes: cfg
                .glb_max_bytes
                .clamp(MIN_GLB_MAX_BYTES, HARD_MAX_GLB_MAX_BYTES),
            png_max_bytes: cfg
                .png_max_bytes
                .clamp(MIN_PNG_MAX_BYTES, HARD_MAX_PNG_MAX_BYTES),
            scene_max_bytes: cfg
                .scene_max_bytes
                .clamp(MIN_SCENE_MAX_BYTES, HARD_MAX_SCENE_MAX_BYTES),
            renderer: cfg.renderer,
            preview_size: cfg
                .preview_size
                .clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE),
            appearance: cfg.appearance,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_clamps_to_documented_ranges() {
        let low = ThreeDConfig {
            enabled: true,
            max_statements: 1,
            max_faces_per_part: 10,
            eval_ms: 1,
            max_zombies: 0,
            concurrent: 0,
            evals_per_min: 0,
            glb_max_bytes: 100,
            png_max_bytes: 100,
            scene_max_bytes: 100,
            renderer: Renderer::Cpu,
            preview_size: 16,
            appearance: Appearance::Dark,
        };
        let lim = Limits::from_config(&low);
        assert_eq!(lim.max_statements, MIN_MAX_STATEMENTS);
        assert_eq!(lim.max_faces_per_part, MIN_MAX_FACES_PER_PART);
        assert_eq!(lim.eval_ms, MIN_EVAL_MS);
        assert_eq!(lim.max_zombies, 0);
        assert_eq!(lim.concurrent, MIN_CONCURRENT);
        assert_eq!(lim.evals_per_min, MIN_EVALS_PER_MIN);
        assert_eq!(lim.glb_max_bytes, MIN_GLB_MAX_BYTES);
        assert_eq!(lim.png_max_bytes, MIN_PNG_MAX_BYTES);
        assert_eq!(lim.scene_max_bytes, MIN_SCENE_MAX_BYTES);
        assert_eq!(lim.preview_size, MIN_PREVIEW_SIZE);

        let high = ThreeDConfig {
            enabled: true,
            max_statements: 1_000_000,
            max_faces_per_part: 1_000_000,
            eval_ms: 999_999,
            max_zombies: 99,
            concurrent: 99,
            evals_per_min: 999,
            glb_max_bytes: 1024 * 1024 * 1024,
            png_max_bytes: 1024 * 1024 * 1024,
            scene_max_bytes: 1024 * 1024 * 1024,
            renderer: Renderer::Gpu,
            preview_size: 8192,
            appearance: Appearance::Light,
        };
        let lim = Limits::from_config(&high);
        assert_eq!(lim.max_statements, HARD_MAX_STATEMENTS);
        assert_eq!(lim.max_faces_per_part, HARD_MAX_FACES_PER_PART);
        assert_eq!(lim.eval_ms, HARD_MAX_EVAL_MS);
        assert_eq!(lim.max_zombies, HARD_MAX_ZOMBIES);
        assert_eq!(lim.concurrent, HARD_MAX_CONCURRENT);
        assert_eq!(lim.evals_per_min, HARD_MAX_EVALS_PER_MIN);
        assert_eq!(lim.glb_max_bytes, HARD_MAX_GLB_MAX_BYTES);
        assert_eq!(lim.png_max_bytes, HARD_MAX_PNG_MAX_BYTES);
        assert_eq!(lim.scene_max_bytes, HARD_MAX_SCENE_MAX_BYTES);
        assert_eq!(lim.preview_size, HARD_MAX_PREVIEW_SIZE);
    }
}
