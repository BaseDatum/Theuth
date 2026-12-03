//! Hard `.scene3d` caps and string/tick limits (design doc 236 §11, contract §2).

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
