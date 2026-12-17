//! Kernel abstraction seam (contract §3).
//!
//! Nothing outside `crates/theuth-3d` ever names a forma type; every CAD/mesh
//! backend implements [`Kernel`] and converts to/from our [`Model`].

pub(crate) mod export;
pub mod forma;
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
pub(crate) mod manifold_fallback;

use std::fmt;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::limits::{DEFAULT_MAX_FACES_PER_PART, DEFAULT_MAX_STATEMENTS, DEFAULT_PREVIEW_SIZE};
use crate::scene::{Model, Unit};

pub use self::forma::FormaKernel;

/// Script dialect accepted by [`Kernel::eval`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    /// Pipeline notation (`name = box(1,1,1) | cut(...)`).
    #[default]
    Pipe,
    /// Compact line-oriented DSL.
    Compact,
}

impl Dialect {
    /// Parse a dialect name (`pipe` or `compact`).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pipe" | "forma-pipe" | "default" => Ok(Self::Pipe),
            "compact" | "dsl" | "forma-dsl" => Ok(Self::Compact),
            other => Err(format!(
                "unknown dialect '{other}' (expected 'pipe' or 'compact')"
            )),
        }
    }
}

/// Evaluation options passed to [`Kernel::eval`] (contract §3).
#[derive(Clone, Debug)]
pub struct EvalOpts {
    /// Maximum script statements allowed.
    pub max_statements: usize,
    /// Maximum faces allowed per part.
    pub max_faces_per_part: usize,
    /// Initial coordinate unit for the scene.
    pub unit: Unit,
    /// Whether `unit` was explicitly specified by the caller (otherwise imported STEP units win).
    pub unit_explicit: bool,
    /// Refuse non-manifold / invalid solids when `true`.
    pub strict_manifold: bool,
    /// Optional base GLB bytes pre-registered as `"base.glb"` in the sandboxed asset table.
    pub base_glb: Option<Vec<u8>>,
    /// Optional base STEP (`.step`/`.stp`) bytes imported via `sculta-cad` into the initial scene.
    pub base_step: Option<Vec<u8>>,
    /// Optional wall-clock deadline for cooperative cancellation between evaluation stages.
    ///
    /// When `None`, [`FormaKernel`] derives a deadline from [`crate::limits::DEFAULT_EVAL_MS`].
    pub deadline: Option<Instant>,
}

impl Default for EvalOpts {
    fn default() -> Self {
        Self {
            max_statements: DEFAULT_MAX_STATEMENTS,
            max_faces_per_part: DEFAULT_MAX_FACES_PER_PART,
            unit: Unit::Metre,
            unit_explicit: false,
            strict_manifold: false,
            base_glb: None,
            base_step: None,
            deadline: None,
        }
    }
}

/// Export formats supported by [`Kernel::export`] (contract §3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Binary glTF 2.0 (`.glb`).
    Glb,
    /// Binary STL (`.stl`).
    Stl,
    /// 3D Manufacturing Format (`.3mf`).
    #[serde(rename = "3mf")]
    ThreeMf,
    /// ISO 10303-21 STEP AP214 (`.step`, analytic B-Rep lifting with planar-facet fallback).
    Step,
    /// Wavefront OBJ (`.obj`).
    Obj,
    /// Dimensioned orthographic + isometric SVG blueprint (`.svg`).
    #[serde(rename = "svg")]
    SvgBlueprint,
}

impl Format {
    /// Parse a format string (`glb`, `stl`, `3mf`, `step`, `obj`, `svg`).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "glb" => Ok(Self::Glb),
            "stl" => Ok(Self::Stl),
            "3mf" => Ok(Self::ThreeMf),
            "step" | "stp" => Ok(Self::Step),
            "obj" => Ok(Self::Obj),
            "svg" | "svg_blueprint" | "blueprint" => Ok(Self::SvgBlueprint),
            other => Err(format!(
                "unsupported export format '{other}' (valid: glb, stl, 3mf, step, obj, svg)"
            )),
        }
    }

    /// File extension without leading dot.
    pub fn ext(self) -> &'static str {
        match self {
            Self::Glb => "glb",
            Self::Stl => "stl",
            Self::ThreeMf => "3mf",
            Self::Step => "step",
            Self::Obj => "obj",
            Self::SvgBlueprint => "svg",
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.ext())
    }
}

/// Named camera views accepted by [`CpuRenderOpts`] and `model_render`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuView {
    /// 2×2 studio contact sheet (Front / Right / Top / ISO).
    #[default]
    Quad,
    /// Orthographic front view.
    Front,
    /// Orthographic back view.
    Back,
    /// Orthographic left view.
    Left,
    /// Orthographic right view.
    Right,
    /// Orthographic top view.
    Top,
    /// Orthographic isometric view.
    Iso,
}

impl CpuView {
    /// Parse a view string (`quad|front|back|left|right|top|iso|hero`).
    ///
    /// Note: `"hero"` maps to [`CpuView::Iso`] on the CPU fallback path.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "quad" | "all" => Ok(Self::Quad),
            "front" | "f" => Ok(Self::Front),
            "back" | "b" => Ok(Self::Back),
            "left" | "l" => Ok(Self::Left),
            "right" | "r" => Ok(Self::Right),
            "top" | "t" => Ok(Self::Top),
            "iso" | "hero" => Ok(Self::Iso),
            other => Err(format!(
                "unknown render view '{other}' (expected quad|front|back|left|right|top|iso|hero)"
            )),
        }
    }

    /// Canonical name passed to the CPU rasterizer.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quad => "quad",
            Self::Front => "front",
            Self::Back => "back",
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Iso => "iso",
        }
    }
}

/// Options for [`Kernel::render_cpu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuRenderOpts {
    /// Output image edge length in pixels (clamped to `128..=2048`).
    pub size: u32,
    /// Camera preset to render.
    pub view: CpuView,
}

impl Default for CpuRenderOpts {
    fn default() -> Self {
        Self {
            size: DEFAULT_PREVIEW_SIZE,
            view: CpuView::Quad,
        }
    }
}

/// Evaluated model plus kernel diagnostics/observation text.
#[derive(Clone, Debug)]
pub struct EvalOutput {
    /// Evaluated kernel-agnostic model.
    pub model: Model,
    /// Compact text observation from the kernel, if available.
    pub observation: Option<String>,
    /// Non-fatal warnings (e.g. non-manifold shells).
    pub warnings: Vec<String>,
}

/// Errors produced by a 3D kernel or bounded worker (contract §3).
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum KernelError {
    /// Request refused by a configured safety cap or sandbox policy.
    #[error("{0}")]
    Refused(String),
    /// Script syntax, geometry operation, export or render failure.
    #[error("{0}")]
    Failed(String),
    /// Kernel panicked inside `catch_unwind`.
    #[error("{0}")]
    Panic(String),
    /// Evaluation exceeded the wall-clock deadline and was abandoned.
    #[error("eval abandoned after deadline")]
    Abandoned,
}

/// Backend modeling kernel seam (contract §3).
pub trait Kernel: Send + Sync {
    /// Short backend identifier (e.g. `"forma"`).
    fn name(&self) -> &'static str;

    /// Evaluate `src` in `dialect` into a kernel-agnostic [`Model`].
    fn eval(&self, src: &str, dialect: Dialect, opts: &EvalOpts) -> Result<Model, KernelError>;

    /// Evaluate `src` and also return any kernel observation text and warnings.
    fn eval_observed(
        &self,
        src: &str,
        dialect: Dialect,
        opts: &EvalOpts,
    ) -> Result<EvalOutput, KernelError> {
        let model = self.eval(src, dialect, opts)?;
        Ok(EvalOutput {
            model,
            observation: None,
            warnings: Vec::new(),
        })
    }

    /// Export `model` into `format` bytes in memory.
    fn export(&self, model: &Model, format: Format) -> Result<Vec<u8>, KernelError>;

    /// Render an orthographic PNG of `model` purely on the CPU.
    fn render_cpu(&self, model: &Model, opts: &CpuRenderOpts) -> Result<Vec<u8>, KernelError>;

    /// Import an existing 3D mesh blob (e.g. `.glb`, `.stl`, `.obj`) into a [`Model`].
    fn import(&self, _bytes: &[u8], _ext: &str) -> Result<Model, KernelError> {
        Err(KernelError::Failed(format!(
            "kernel '{}' does not support mesh import",
            self.name()
        )))
    }
}
