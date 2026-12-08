//! Hard `.scene3d` caps and string/tick limits (design doc 236 §11, contract §2).

/// Target-specific `.scene3d` primitive and grid caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneLimitTable {
    /// Maximum number of points in a `points` layer.
    pub max_points: usize,
    /// Maximum number of segments in a `lines` layer.
    pub max_segments: usize,
    /// Maximum number of triangles in a `mesh` layer.
    pub max_triangles: usize,
    /// Maximum grid dimension per axis (`nx`, `ny`) in a `surface` layer.
    pub max_surface: usize,
    /// Maximum number of nodes in a `graph` layer.
    pub max_nodes: usize,
    /// Maximum number of edges in a `graph` layer.
    pub max_edges: usize,
    /// Maximum number of bars in a `bars` layer.
    pub max_bars: usize,
}

/// Desktop `.scene3d` primitive and grid caps.
pub const DESKTOP_SCENE_LIMITS: SceneLimitTable = SceneLimitTable {
    max_points: 20_000,
    max_segments: 20_000,
    max_triangles: 50_000,
    max_surface: 256,
    max_nodes: 2_000,
    max_edges: 8_000,
    max_bars: 5_000,
};

/// iOS `.scene3d` primitive and grid caps sized to stay well inside mobile RAM budgets.
pub const IOS_SCENE_LIMITS: SceneLimitTable = SceneLimitTable {
    max_points: 10_000,
    max_segments: 10_000,
    max_triangles: 20_000,
    max_surface: 128,
    max_nodes: 1_000,
    max_edges: 4_000,
    max_bars: 2_500,
};

#[cfg(target_os = "ios")]
const ACTIVE_SCENE_LIMITS: SceneLimitTable = IOS_SCENE_LIMITS;
#[cfg(not(target_os = "ios"))]
const ACTIVE_SCENE_LIMITS: SceneLimitTable = DESKTOP_SCENE_LIMITS;

const _: () = {
    assert!(IOS_SCENE_LIMITS.max_points <= DESKTOP_SCENE_LIMITS.max_points);
    assert!(IOS_SCENE_LIMITS.max_segments <= DESKTOP_SCENE_LIMITS.max_segments);
    assert!(IOS_SCENE_LIMITS.max_triangles <= DESKTOP_SCENE_LIMITS.max_triangles);
    assert!(IOS_SCENE_LIMITS.max_surface <= DESKTOP_SCENE_LIMITS.max_surface);
    assert!(IOS_SCENE_LIMITS.max_nodes <= DESKTOP_SCENE_LIMITS.max_nodes);
    assert!(IOS_SCENE_LIMITS.max_edges <= DESKTOP_SCENE_LIMITS.max_edges);
    assert!(IOS_SCENE_LIMITS.max_bars <= DESKTOP_SCENE_LIMITS.max_bars);
};

/// Maximum number of layers in a `.scene3d` document.
pub const MAX_LAYERS: usize = 8;
/// Maximum number of points in a `points` layer.
pub const MAX_POINTS: usize = ACTIVE_SCENE_LIMITS.max_points;
/// Maximum number of segments in a `lines` layer.
pub const MAX_SEGMENTS: usize = ACTIVE_SCENE_LIMITS.max_segments;
/// Maximum number of triangles in a `mesh` layer.
pub const MAX_TRIANGLES: usize = ACTIVE_SCENE_LIMITS.max_triangles;
/// Maximum grid dimension per axis (`nx`, `ny`) in a `surface` layer.
pub const MAX_SURFACE: usize = ACTIVE_SCENE_LIMITS.max_surface;
/// Maximum number of nodes in a `graph` layer.
pub const MAX_NODES: usize = ACTIVE_SCENE_LIMITS.max_nodes;
/// Maximum number of edges in a `graph` layer.
pub const MAX_EDGES: usize = ACTIVE_SCENE_LIMITS.max_edges;
/// Maximum number of bars in a `bars` layer.
pub const MAX_BARS: usize = ACTIVE_SCENE_LIMITS.max_bars;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ios_scene_limits_are_no_looser_than_desktop() {
        const {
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
