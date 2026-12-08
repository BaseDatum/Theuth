//! Hard caps, defaults, and `agent.three_d` configuration (design doc 236 §11, contract §2 & §5).

use serde::{Deserialize, Serialize};

pub use theuth_3d_spec::limits::*;

/// Platform-specific defaults and hard ceilings for the bounded 3D kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelLimitTable {
    /// Default `max_statements` per eval.
    pub default_max_statements: usize,
    /// Hard ceiling for `max_statements` per eval.
    pub hard_max_statements: usize,
    /// Default `max_faces_per_part` per eval.
    pub default_max_faces_per_part: usize,
    /// Hard ceiling for `max_faces_per_part` per eval.
    pub hard_max_faces_per_part: usize,
    /// Default abandoned eval (zombie) budget.
    pub default_max_zombies: usize,
    /// Hard ceiling for abandoned eval (zombie) budget.
    pub hard_max_zombies: usize,
    /// Default concurrent evals per engine.
    pub default_concurrent: usize,
    /// Hard ceiling for concurrent evals per engine.
    pub hard_max_concurrent: usize,
    /// Default GLB artifact ceiling (bytes).
    pub default_glb_max_bytes: u64,
    /// Hard ceiling for GLB artifact size (bytes).
    pub hard_max_glb_max_bytes: u64,
    /// Default PNG byte ceiling (bytes).
    pub default_png_max_bytes: u64,
    /// Hard ceiling for PNG byte size (bytes).
    pub hard_max_png_max_bytes: u64,
    /// Default preview PNG edge length (px).
    pub default_preview_size: u32,
    /// Maximum preview PNG edge length (px).
    pub hard_max_preview_size: u32,
}

/// Desktop defaults and hard ceilings.
pub const DESKTOP_KERNEL_LIMITS: KernelLimitTable = KernelLimitTable {
    default_max_statements: 512,
    hard_max_statements: 4_096,
    default_max_faces_per_part: 500_000,
    hard_max_faces_per_part: 500_000,
    default_max_zombies: 2,
    hard_max_zombies: 4,
    default_concurrent: 2,
    hard_max_concurrent: 4,
    default_glb_max_bytes: 100 * 1024 * 1024,
    hard_max_glb_max_bytes: 100 * 1024 * 1024,
    default_png_max_bytes: 4 * 1024 * 1024,
    hard_max_png_max_bytes: 4 * 1024 * 1024,
    default_preview_size: 1024,
    hard_max_preview_size: 2048,
};

/// iOS defaults and hard ceilings sized to keep `model_eval` + a 1024 px render well under ~1.5 GB.
pub const IOS_KERNEL_LIMITS: KernelLimitTable = KernelLimitTable {
    default_max_statements: 256,
    hard_max_statements: 1_024,
    default_max_faces_per_part: 100_000,
    hard_max_faces_per_part: 150_000,
    default_max_zombies: 1,
    hard_max_zombies: 2,
    default_concurrent: 1,
    hard_max_concurrent: 2,
    default_glb_max_bytes: 25 * 1024 * 1024,
    hard_max_glb_max_bytes: 32 * 1024 * 1024,
    default_png_max_bytes: 3 * 1024 * 1024,
    hard_max_png_max_bytes: 3 * 1024 * 1024,
    default_preview_size: 1024,
    hard_max_preview_size: 1024,
};

#[cfg(target_os = "ios")]
const ACTIVE_KERNEL_LIMITS: KernelLimitTable = IOS_KERNEL_LIMITS;
#[cfg(not(target_os = "ios"))]
const ACTIVE_KERNEL_LIMITS: KernelLimitTable = DESKTOP_KERNEL_LIMITS;

const _: () = {
    assert!(
        IOS_KERNEL_LIMITS.default_max_statements <= DESKTOP_KERNEL_LIMITS.default_max_statements
    );
    assert!(IOS_KERNEL_LIMITS.hard_max_statements <= DESKTOP_KERNEL_LIMITS.hard_max_statements);
    assert!(
        IOS_KERNEL_LIMITS.default_max_faces_per_part
            <= DESKTOP_KERNEL_LIMITS.default_max_faces_per_part
    );
    assert!(
        IOS_KERNEL_LIMITS.hard_max_faces_per_part <= DESKTOP_KERNEL_LIMITS.hard_max_faces_per_part
    );
    assert!(IOS_KERNEL_LIMITS.default_max_zombies <= DESKTOP_KERNEL_LIMITS.default_max_zombies);
    assert!(IOS_KERNEL_LIMITS.hard_max_zombies <= DESKTOP_KERNEL_LIMITS.hard_max_zombies);
    assert!(IOS_KERNEL_LIMITS.default_concurrent <= DESKTOP_KERNEL_LIMITS.default_concurrent);
    assert!(IOS_KERNEL_LIMITS.hard_max_concurrent <= DESKTOP_KERNEL_LIMITS.hard_max_concurrent);
    assert!(IOS_KERNEL_LIMITS.default_glb_max_bytes <= DESKTOP_KERNEL_LIMITS.default_glb_max_bytes);
    assert!(
        IOS_KERNEL_LIMITS.hard_max_glb_max_bytes <= DESKTOP_KERNEL_LIMITS.hard_max_glb_max_bytes
    );
    assert!(IOS_KERNEL_LIMITS.default_png_max_bytes <= DESKTOP_KERNEL_LIMITS.default_png_max_bytes);
    assert!(
        IOS_KERNEL_LIMITS.hard_max_png_max_bytes <= DESKTOP_KERNEL_LIMITS.hard_max_png_max_bytes
    );
    assert!(IOS_KERNEL_LIMITS.default_preview_size <= DESKTOP_KERNEL_LIMITS.default_preview_size);
    assert!(IOS_KERNEL_LIMITS.hard_max_preview_size <= DESKTOP_KERNEL_LIMITS.hard_max_preview_size);
    assert!(IOS_KERNEL_LIMITS.default_preview_size <= IOS_KERNEL_LIMITS.hard_max_preview_size);
    assert!(IOS_KERNEL_LIMITS.hard_max_preview_size >= 1024);
};

/// Minimum allowed `max_statements` per eval.
pub const MIN_MAX_STATEMENTS: usize = 16;
/// Default `max_statements` per eval.
pub const DEFAULT_MAX_STATEMENTS: usize = ACTIVE_KERNEL_LIMITS.default_max_statements;
/// Hard ceiling for `max_statements` per eval.
pub const HARD_MAX_STATEMENTS: usize = ACTIVE_KERNEL_LIMITS.hard_max_statements;

/// Minimum allowed `max_faces_per_part` per eval.
pub const MIN_MAX_FACES_PER_PART: usize = 1_000;
/// Default `max_faces_per_part` per eval.
pub const DEFAULT_MAX_FACES_PER_PART: usize = ACTIVE_KERNEL_LIMITS.default_max_faces_per_part;
/// Hard ceiling for `max_faces_per_part` per eval.
pub const HARD_MAX_FACES_PER_PART: usize = ACTIVE_KERNEL_LIMITS.hard_max_faces_per_part;

/// Minimum allowed wall-clock eval timeout (ms).
pub const MIN_EVAL_MS: u64 = 200;
/// Default wall-clock eval timeout (ms).
pub const DEFAULT_EVAL_MS: u64 = 10_000;
/// Hard ceiling for wall-clock eval timeout (ms).
pub const HARD_MAX_EVAL_MS: u64 = 60_000;

/// Default abandoned eval (zombie) budget before refusing new evals.
pub const DEFAULT_MAX_ZOMBIES: usize = ACTIVE_KERNEL_LIMITS.default_max_zombies;
/// Hard ceiling for abandoned eval (zombie) budget.
pub const HARD_MAX_ZOMBIES: usize = ACTIVE_KERNEL_LIMITS.hard_max_zombies;

/// Minimum concurrent evals per engine.
pub const MIN_CONCURRENT: usize = 1;
/// Default concurrent evals per engine.
pub const DEFAULT_CONCURRENT: usize = ACTIVE_KERNEL_LIMITS.default_concurrent;
/// Hard ceiling for concurrent evals per engine.
pub const HARD_MAX_CONCURRENT: usize = ACTIVE_KERNEL_LIMITS.hard_max_concurrent;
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
/// Default GLB artifact ceiling (100 MiB on desktop, 25 MiB on iOS).
pub const DEFAULT_GLB_MAX_BYTES: u64 = ACTIVE_KERNEL_LIMITS.default_glb_max_bytes;
/// Hard ceiling for GLB artifact size (100 MiB on desktop, 32 MiB on iOS).
pub const HARD_MAX_GLB_MAX_BYTES: u64 = ACTIVE_KERNEL_LIMITS.hard_max_glb_max_bytes;

/// Minimum PNG byte ceiling (256 KiB).
pub const MIN_PNG_MAX_BYTES: u64 = 256 * 1024;
/// Default PNG byte ceiling (4 MiB on desktop, 3 MiB on iOS).
pub const DEFAULT_PNG_MAX_BYTES: u64 = ACTIVE_KERNEL_LIMITS.default_png_max_bytes;
/// Hard ceiling for PNG byte size (4 MiB on desktop, 3 MiB on iOS).
pub const HARD_MAX_PNG_MAX_BYTES: u64 = ACTIVE_KERNEL_LIMITS.hard_max_png_max_bytes;

/// Minimum inline `.scene3d` spec byte ceiling (16 KiB).
pub const MIN_SCENE_MAX_BYTES: u64 = 16 * 1024;
/// Default inline `.scene3d` spec byte ceiling (256 KiB).
pub const DEFAULT_SCENE_MAX_BYTES: u64 = MAX_SPEC_BYTES as u64;
/// Hard ceiling for inline `.scene3d` spec bytes (1 MiB).
pub const HARD_MAX_SCENE_MAX_BYTES: u64 = MAX_ARTIFACT_SPEC_BYTES as u64;

/// Minimum preview PNG edge length (px).
pub const MIN_PREVIEW_SIZE: u32 = 128;
/// Default preview PNG edge length (px).
pub const DEFAULT_PREVIEW_SIZE: u32 = ACTIVE_KERNEL_LIMITS.default_preview_size;
/// Maximum preview PNG edge length (px).
pub const HARD_MAX_PREVIEW_SIZE: u32 = ACTIVE_KERNEL_LIMITS.hard_max_preview_size;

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
    /// Maximum faces per generated part (`1000..=500000`).
    pub max_faces_per_part: usize,
    /// Wall-clock timeout per evaluation in milliseconds (`200..=60000`).
    pub eval_ms: u64,
    /// Abandoned evaluations tolerated before refusing new ones (`0..=4`).
    pub max_zombies: usize,
    /// Maximum concurrent evaluations per engine (`1..=4`).
    pub concurrent: usize,
    /// Maximum evaluations per session per minute (`1..=120`).
    pub evals_per_min: u32,
    /// Maximum GLB artifact size in bytes (`1 MiB..=100 MiB`).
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

    #[test]
    fn ios_limits_are_no_looser_than_desktop() {
        const {
            assert!(
                IOS_KERNEL_LIMITS.default_max_statements
                    <= DESKTOP_KERNEL_LIMITS.default_max_statements
            );
            assert!(
                IOS_KERNEL_LIMITS.hard_max_statements <= DESKTOP_KERNEL_LIMITS.hard_max_statements
            );
            assert!(
                IOS_KERNEL_LIMITS.default_max_faces_per_part
                    <= DESKTOP_KERNEL_LIMITS.default_max_faces_per_part
            );
            assert!(
                IOS_KERNEL_LIMITS.hard_max_faces_per_part
                    <= DESKTOP_KERNEL_LIMITS.hard_max_faces_per_part
            );
            assert!(
                IOS_KERNEL_LIMITS.default_max_zombies <= DESKTOP_KERNEL_LIMITS.default_max_zombies
            );
            assert!(IOS_KERNEL_LIMITS.hard_max_zombies <= DESKTOP_KERNEL_LIMITS.hard_max_zombies);
            assert!(
                IOS_KERNEL_LIMITS.default_concurrent <= DESKTOP_KERNEL_LIMITS.default_concurrent
            );
            assert!(
                IOS_KERNEL_LIMITS.hard_max_concurrent <= DESKTOP_KERNEL_LIMITS.hard_max_concurrent
            );
            assert!(
                IOS_KERNEL_LIMITS.default_glb_max_bytes
                    <= DESKTOP_KERNEL_LIMITS.default_glb_max_bytes
            );
            assert!(
                IOS_KERNEL_LIMITS.hard_max_glb_max_bytes
                    <= DESKTOP_KERNEL_LIMITS.hard_max_glb_max_bytes
            );
            assert!(
                IOS_KERNEL_LIMITS.default_png_max_bytes
                    <= DESKTOP_KERNEL_LIMITS.default_png_max_bytes
            );
            assert!(
                IOS_KERNEL_LIMITS.hard_max_png_max_bytes
                    <= DESKTOP_KERNEL_LIMITS.hard_max_png_max_bytes
            );
            assert!(
                IOS_KERNEL_LIMITS.default_preview_size
                    <= DESKTOP_KERNEL_LIMITS.default_preview_size
            );
            assert!(
                IOS_KERNEL_LIMITS.hard_max_preview_size
                    <= DESKTOP_KERNEL_LIMITS.hard_max_preview_size
            );
            assert!(IOS_KERNEL_LIMITS.default_preview_size >= MIN_PREVIEW_SIZE);
            assert!(IOS_KERNEL_LIMITS.hard_max_preview_size >= 1024);
            assert!(IOS_SCENE_LIMITS.max_points <= DESKTOP_SCENE_LIMITS.max_points);
            assert!(IOS_SCENE_LIMITS.max_segments <= DESKTOP_SCENE_LIMITS.max_segments);
            assert!(IOS_SCENE_LIMITS.max_triangles <= DESKTOP_SCENE_LIMITS.max_triangles);
            assert!(IOS_SCENE_LIMITS.max_surface <= DESKTOP_SCENE_LIMITS.max_surface);
            assert!(IOS_SCENE_LIMITS.max_nodes <= DESKTOP_SCENE_LIMITS.max_nodes);
            assert!(IOS_SCENE_LIMITS.max_edges <= DESKTOP_SCENE_LIMITS.max_edges);
            assert!(IOS_SCENE_LIMITS.max_bars <= DESKTOP_SCENE_LIMITS.max_bars);
        }
    }
}
