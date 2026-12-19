//! Standalone `trellis` unit & headless invariant tests covering model/tree normalization,
//! layout minimums & water-filling, divider push-resize & equalize, drag-and-drop hit-testing
//! & live reflow slots, navigation/framing/maximize/history, tabs/menus/pop-out hooks,
//! persistence & `onMissingType`, keymap/gesture parsing, and theme/motion physics.
//! Owned by lane `trellis-persist-keys`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Key, KeyEvent, Mods};
use serde_json::json;

use crate::builder::{CreateDocumentOptions, FloatSpec, layout as spec};
use crate::dnd::{self, CLICK_SUPPRESS_MS, THRESHOLD};
use crate::document::{self, PanelLocation};
use crate::gestures::{
    ModifierFlags, default_gesture_keys, is_notched_wheel, matches_chord, parse_chord,
};
use crate::keymap::{
    Command, Keymap, default_keymap, format_combo, match_key_event, match_key_event_with_context,
    matches_key, merge_keymap, parse_combo,
};
use crate::layout::{LayoutMetrics, distribute, layout_rects};
use crate::menu::{MenuEntry, MenuItem, tidy_menu};
use crate::model::{
    Axis, Edge, FloatingLayer, FloatingPanel, LayoutDocument, LayoutNode, MissingTypePolicy,
    PanelNode, Params, Point, Rect, Size, SplitNode, StageNode, TabbarMode, ViewPlacement,
    ViewRecord, ViewState, ViewTypeDefinition, WorkspaceEvent, WorkspaceOptions,
};
use crate::motion::{
    LAYOUT_MS, LayoutTween, RectSpring, SPRING_EPSILON, cubic_bezier, dock_ease, ease_out_quint,
};
use crate::navigation::{NavigationMode, Navigator};
use crate::persist::{
    FileStorage, MemoryStorage, PERSIST_DEBOUNCE_MS, PersistConfig, PersistDebouncer,
    StorageBackend, clear_persisted, load_persisted, load_persisted_with_migrate, prepare_document,
    save_persisted, stable_json,
};
use crate::popout_hooks::request_popout;
use crate::resize::{
    FloatResizeDir, FloatResizeSession, apply_float_resize, drag_boundary, equalize_split,
};
use crate::sanitize::sanitize;
use crate::spatial::{
    drop_edge, drop_rects, focus_layout, frame_drop_target, leaf_ids, maximize_transition,
    same_rect, tile_drop_target,
};
use crate::style::{Theme, resolve_tokens, tokens_for_theme};
use crate::tabs::{BarMode, bar_mode, reveal_tab};
use crate::tree::{self, insert_beside, normalize, panels_of, remove_node};
use crate::view::ViewController;
use crate::workspace::Workspace;

fn panel_node(id: &str, views: &[&str], selected: &str) -> LayoutNode {
    LayoutNode::Panel(PanelNode {
        id: id.into(),
        views: views.iter().map(|v| (*v).to_string()).collect(),
        selected: selected.into(),
    })
}

fn split_node(id: &str, axis: Axis, weights: Vec<f64>, children: Vec<LayoutNode>) -> LayoutNode {
    LayoutNode::Split(SplitNode {
        id: id.into(),
        axis,
        weights,
        children,
    })
}

fn stage_node(id: &str, child: Option<LayoutNode>) -> LayoutNode {
    LayoutNode::Stage(StageNode {
        id: id.into(),
        child: child.map(Box::new),
    })
}

fn approx(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn make_view_types(ids: &[&str]) -> BTreeMap<String, ViewTypeDefinition> {
    let mut map = BTreeMap::new();
    for id in ids {
        map.insert((*id).to_string(), ViewTypeDefinition::new(*id));
    }
    map
}

fn sample_two_pane_doc() -> LayoutDocument {
    let mut views = BTreeMap::new();
    views.insert(
        "v1".into(),
        ViewRecord {
            view_type: "doc".into(),
            params: None,
            title: Some("First".into()),
        },
    );
    views.insert(
        "v2".into(),
        ViewRecord {
            view_type: "doc".into(),
            params: None,
            title: Some("Second".into()),
        },
    );
    LayoutDocument {
        schema: 1,
        version: None,
        root: Some(split_node(
            "s-root",
            Axis::X,
            vec![0.5, 0.5],
            vec![panel_node("p1", &["v1"], "v1"), panel_node("p2", &["v2"], "v2")],
        )),
        floating: Vec::new(),
        hidden: Vec::new(),
        views,
        navigation: None,
    }
}

// ---------------------------------------------------------------------------
// 1. Model / Tree / Builder / Sanitize
// ---------------------------------------------------------------------------

#[test]
fn normalize_flattens_same_axis_splits_and_preserves_stage() {
    // Nested same-axis X split inside X split should flatten with proportional weights,
    // empty panels should drop, and an empty stage must never collapse.
    let tree = split_node(
        "outer",
        Axis::X,
        vec![2.0, 2.0, 1.0],
        vec![
            split_node(
                "inner",
                Axis::X,
                vec![1.0, 3.0],
                vec![panel_node("p1", &["v1"], "v1"), panel_node("p2", &["v2"], "v2")],
            ),
            stage_node("stage", Some(panel_node("empty-in-stage", &[], ""))),
            panel_node("empty-panel", &[], ""),
        ],
    );

    let normalized = normalize(tree).expect("tree should survive normalization");
    match normalized {
        LayoutNode::Split(s) => {
            assert_eq!(s.axis, Axis::X);
            assert_eq!(s.children.len(), 3, "p1, p2, and empty stage should remain");
            assert_eq!(s.children[0].id(), "p1");
            assert_eq!(s.children[1].id(), "p2");
            assert_eq!(s.children[2].id(), "stage");
            // Weights: outer kept [2.0, 2.0] -> inner splits 2.0 into [0.5, 1.5], stage gets 2.0
            // Total = 4.0 -> [0.125, 0.375, 0.5].
            assert!(approx(s.weights.iter().sum(), 1.0, 1e-9));
            assert!(approx(s.weights[0], 0.125, 1e-9));
            assert!(approx(s.weights[1], 0.375, 1e-9));
            assert!(approx(s.weights[2], 0.5, 1e-9));
            match &s.children[2] {
                LayoutNode::Stage(st) => {
                    assert!(st.child.is_none(), "empty child inside stage should clear");
                }
                other => panic!("expected stage node, got {other:?}"),
            }
        }
        other => panic!("expected flattened split, got {other:?}"),
    }

    // Removing a stage is a no-op; removing a sibling redistributes its weight.
    let with_stage = split_node(
        "s",
        Axis::X,
        vec![0.3, 0.7],
        vec![panel_node("left", &["v1"], "v1"), stage_node("st", None)],
    );
    let kept = remove_node(Some(with_stage.clone()), "st").expect("stage cannot be removed");
    assert!(tree::find_stage(Some(&kept)).is_some());

    let after_rm = remove_node(Some(with_stage), "left").expect("stage survives sibling removal");
    assert_eq!(after_rm.id(), "st");

    // insert_beside clamps share into 0.1..=0.9 and flattens matching axis.
    let base = panel_node("p1", &["v1"], "v1");
    let inserted = insert_beside(
        Some(base),
        "p1",
        panel_node("p2", &["v2"], "v2"),
        Edge::Right,
        "s1".into(),
        0.01, // clamped to 0.1
    )
    .expect("inserted split");
    match inserted {
        LayoutNode::Split(s) => {
            assert_eq!(s.axis, Axis::X);
            assert_eq!(s.children.len(), 2);
            assert!(approx(s.weights[0], 0.9, 1e-9));
            assert!(approx(s.weights[1], 0.1, 1e-9));
        }
        other => panic!("expected split, got {other:?}"),
    }
}

#[test]
fn builder_and_sanitize_enforce_invariants() {
    // Valid declarative document compiles cleanly.
    let doc = crate::builder::create_document(
        Some(spec::row(
            vec![
                spec::view_with("editor", Some("v1".into()), None, Some("Main".into())),
                spec::stage(
                    Some(spec::panel(vec![spec::view("chat")])),
                    Some("main-stage".into()),
                ),
            ],
            Some(vec![1.0, 2.0]),
        )),
        CreateDocumentOptions {
            floating: vec![FloatSpec {
                panel: spec::view_with("notes", Some("v-float".into()), None, None),
                rect: Rect { x: 0.2, y: 0.2, w: 0.4, h: 0.4 },
                layer: Some(FloatingLayer::Overlay),
            }],
            version: Some(json!(2)),
        },
    )
    .expect("valid layout spec should compile");

    assert_eq!(doc.schema, 1);
    assert_eq!(doc.version, Some(json!(2)));
    assert!(doc.views.contains_key("v1"));
    assert!(doc.views.contains_key("v-float"));
    assert_eq!(doc.floating.len(), 1);
    assert!(tree::find_stage(doc.root.as_ref()).is_some());

    // Duplicate view IDs must fail.
    let dup = crate::builder::create_document(
        Some(spec::row(
            vec![
                spec::view_with("doc", Some("same".into()), None, None),
                spec::view_with("doc", Some("same".into()), None, None),
            ],
            None,
        )),
        CreateDocumentOptions::default(),
    );
    assert!(dup.is_err(), "duplicate view IDs must return Err");

    // Multiple stages must fail.
    let multi_stage = crate::builder::create_document(
        Some(spec::row(vec![spec::stage(None, None), spec::stage(None, None)], None)),
        CreateDocumentOptions::default(),
    );
    assert!(multi_stage.is_err(), "multiple stages must return Err");

    // Nested stages must fail.
    let nested_stage = crate::builder::create_document(
        Some(spec::stage(Some(spec::stage(None, None)), None)),
        CreateDocumentOptions::default(),
    );
    assert!(nested_stage.is_err(), "nested stages must return Err");

    // Sanitize: fixes invalid selected, drops orphan view records, drops unknown types when
    // predicate returns false, clamps out-of-bounds floating rects.
    let mut dirty = LayoutDocument::default();
    dirty.views.insert(
        "v1".into(),
        ViewRecord { view_type: "known".into(), params: None, title: None },
    );
    dirty.views.insert(
        "v-unknown".into(),
        ViewRecord { view_type: "mystery".into(), params: None, title: None },
    );
    dirty.views.insert(
        "v-orphan".into(),
        ViewRecord { view_type: "known".into(), params: None, title: None },
    );
    dirty.root = Some(panel_node("p1", &["v1", "v-unknown", "v-missing"], "nonexistent"));
    dirty.floating.push(FloatingPanel {
        panel: PanelNode {
            id: "pf".into(),
            views: vec!["v1".into()], // duplicate view reference already docked
            selected: "v1".into(),
        },
        rect: Rect { x: -5.0, y: 2.0, w: 0.001, h: 3.0 },
        z: 1,
        layer: FloatingLayer::Overlay,
    });

    let clean = sanitize(dirty, |ty| ty == "known");
    assert!(clean.views.contains_key("v1"));
    assert!(!clean.views.contains_key("v-unknown"));
    assert!(!clean.views.contains_key("v-orphan"));
    let panels = panels_of(clean.root.as_ref());
    assert_eq!(panels.len(), 1);
    assert_eq!(panels[0].views, vec!["v1".to_string()]);
    assert_eq!(panels[0].selected, "v1");
    assert!(clean.floating.is_empty(), "duplicate-only floating panel should collapse");
}

// ---------------------------------------------------------------------------
// 2. Layout Geometry & Minimums Water-Filling
// ---------------------------------------------------------------------------

#[test]
fn layout_rects_distributes_minimums_and_scales_cramped_groups() {
    // Direct water-filling distribution: total=1000, weights=[0.1, 0.9], mins=[250, 200]
    // Unconstrained would give [100, 900]; clamping child 0 to 250 leaves 750 for child 1.
    let extents = distribute(1000.0, &[0.1, 0.9], &[250.0, 200.0]);
    assert!(approx(extents[0], 250.0, 1e-6));
    assert!(approx(extents[1], 750.0, 1e-6));

    let root = split_node(
        "root",
        Axis::X,
        vec![0.1, 0.9],
        vec![panel_node("p1", &["v1"], "v1"), panel_node("p2", &["v2"], "v2")],
    );

    // Without metrics: pure weight proportions.
    let unweighted = layout_rects(Some(&root), None);
    assert!(approx(unweighted["p1"].rect.w, 0.1, 1e-9));
    assert!(approx(unweighted["p2"].rect.w, 0.9, 1e-9));

    // With metrics where viewport fits mins (1000px >= 250 + 200): p1 grows to 250/1000 = 0.25, scale=1.
    let min_fn = |node: &LayoutNode, axis: Axis| match (node.id(), axis) {
        ("p1", Axis::X) => 250.0,
        ("p2", Axis::X) => 200.0,
        _ => 100.0,
    };
    let roomy = LayoutMetrics { width: 1000.0, height: 600.0, min: &min_fn };
    let r_roomy = layout_rects(Some(&root), Some(&roomy));
    assert!(approx(r_roomy["p1"].rect.w, 0.25, 1e-6));
    assert!(approx(r_roomy["p2"].rect.w, 0.75, 1e-6));
    assert!(approx(r_roomy["p1"].scale.unwrap_or(1.0), 1.0, 1e-6));

    // Cramped viewport (300px < 250 + 200 = 450px): group scales down by s = 300 / 450 = 2/3.
    let cramped = LayoutMetrics { width: 300.0, height: 600.0, min: &min_fn };
    let r_cramped = layout_rects(Some(&root), Some(&cramped));
    let expected_scale = 300.0 / 450.0;
    assert!(approx(r_cramped["p1"].scale.unwrap_or(1.0), expected_scale, 1e-6));
    assert!(approx(r_cramped["p2"].scale.unwrap_or(1.0), expected_scale, 1e-6));
    assert!(approx(r_cramped["p1"].rect.w + r_cramped["p2"].rect.w, 1.0, 1e-6));
}

// ---------------------------------------------------------------------------
// 3. Resize Push Solver, Equalize & Floating Resize
// ---------------------------------------------------------------------------

#[test]
fn drag_boundary_pushes_nested_dividers_and_respects_keep_pushed() {
    // 3-pane horizontal split: [p1: 0.34, p2: 0.33, p3: 0.33] over 1000 px with 150 px min each.
    let root = split_node(
        "s-root",
        Axis::X,
        vec![0.34, 0.33, 0.33],
        vec![
            panel_node("p1", &["v1"], "v1"),
            panel_node("p2", &["v2"], "v2"),
            panel_node("p3", &["v3"], "v3"),
        ],
    );
    let min_fn = |_node: &LayoutNode, axis: Axis| match axis {
        Axis::X => 150.0,
        Axis::Y => 100.0,
    };
    let metrics = LayoutMetrics { width: 1000.0, height: 600.0, min: &min_fn };

    let drag = drag_boundary(&root, &metrics, "s-root", 0).expect("divider 0 should be draggable");
    assert_eq!(drag.axis, Axis::X);
    assert!(approx(drag.start, 0.34, 1e-6));
    // Max reach leaves room for p2 (0.15) + p3 (0.15) => 0.70.
    assert!(approx(drag.max, 0.70, 1e-5));
    // Min reach leaves room for p1 (0.15) => 0.15.
    assert!(approx(drag.min, 0.15, 1e-5));

    // Push divider 0 right to 0.65: p2 hits its 0.15 min and pushes divider 1 to 0.80, shrinking p3 to 0.20.
    let pushed = drag.solve_to(&root, &metrics, 0.65);
    let rects_pushed = layout_rects(Some(&pushed), Some(&metrics));
    assert!(approx(rects_pushed["p1"].rect.w, 0.65, 1e-5));
    assert!(approx(rects_pushed["p2"].rect.w, 0.15, 1e-5));
    assert!(approx(rects_pushed["p3"].rect.w, 0.20, 1e-5));

    // keep_pushed = false: solving back from origin_root to 0.34 restores p3 to 0.33.
    let from_origin = drag.solve_to(&drag.origin_root, &metrics, 0.34);
    let rects_origin = layout_rects(Some(&from_origin), Some(&metrics));
    assert!(approx(rects_origin["p3"].rect.w, 0.33, 1e-5));

    // keep_pushed = true: starting a new drag from the pushed layout back to 0.34 keeps p3 at 0.20.
    let drag_back = drag_boundary(&pushed, &metrics, "s-root", 0).expect("drag back");
    let kept_pushed = drag_back.solve_to(&pushed, &metrics, 0.34);
    let rects_kept = layout_rects(Some(&kept_pushed), Some(&metrics));
    assert!(approx(rects_kept["p1"].rect.w, 0.34, 1e-5));
    assert!(approx(rects_kept["p3"].rect.w, 0.20, 1e-5));

    // Double-click equalize_split equalizes the two adjacent weights [0.65, 0.15] -> [0.40, 0.40].
    let equalized = equalize_split(&pushed, "s-root", 0).expect("equalize should succeed");
    let rects_eq = layout_rects(Some(&equalized), None);
    assert!(approx(rects_eq["p1"].rect.w, 0.40, 1e-5));
    assert!(approx(rects_eq["p2"].rect.w, 0.40, 1e-5));
    assert!(approx(rects_eq["p3"].rect.w, 0.20, 1e-5));

    // Floating 8-dir resize obeys min_w = 160 and min_h = tabbar_height + 60.
    let float_session = FloatResizeSession {
        panel_id: "pf".into(),
        dir: FloatResizeDir::SE,
        start_rect_screen: Rect { x: 100.0, y: 100.0, w: 300.0, h: 200.0 },
        start_pointer: Point { x: 400.0, y: 300.0 },
    };
    let shrunk = apply_float_resize(&float_session, Point { x: 120.0, y: 110.0 }, 34.0);
    assert!(shrunk.w >= 160.0 - 1e-6);
    assert!(shrunk.h >= 94.0 - 1e-6);
}

// ---------------------------------------------------------------------------
// 4. Drag-and-Drop Hit-Testing, Live Reflow, Escape Cancel & Click Suppress
// ---------------------------------------------------------------------------

#[test]
fn dnd_hit_testing_prefers_tabbar_seams_and_outer_frame_band() {
    let rect = Rect { x: 0.0, y: 0.0, w: 400.0, h: 300.0 };
    // 28% band detection: left edge, right edge, top edge, bottom edge, center = None (tab merge).
    assert_eq!(drop_edge(Point { x: 20.0, y: 150.0 }, rect), Some(Edge::Left));
    assert_eq!(drop_edge(Point { x: 380.0, y: 150.0 }, rect), Some(Edge::Right));
    assert_eq!(drop_edge(Point { x: 200.0, y: 20.0 }, rect), Some(Edge::Top));
    assert_eq!(drop_edge(Point { x: 200.0, y: 280.0 }, rect), Some(Edge::Bottom));
    assert_eq!(drop_edge(Point { x: 200.0, y: 150.0 }, rect), None);

    // drop_rects splits rect cleanly in half on the target edge.
    let dr = drop_rects(rect, Edge::Right);
    assert!(same_rect(dr.slot, Rect { x: 200.0, y: 0.0, w: 200.0, h: 300.0 }));
    assert!(same_rect(dr.remaining, Rect { x: 0.0, y: 0.0, w: 200.0, h: 300.0 }));
    assert!(approx(dr.collapsed.w, 0.0, 1e-9));

    // Outer frame drop target within radius hits outer band; far inside returns None.
    let doc = sample_two_pane_doc();
    let root = doc.root.as_ref().unwrap();
    let outer = frame_drop_target(root, Point { x: 4.0, y: 300.0 }, 1000.0, 600.0, 12.0);
    assert!(outer.is_some(), "pointer within outer frame radius should hit frame target");
    assert!(
        frame_drop_target(root, Point { x: 500.0, y: 300.0 }, 1000.0, 600.0, 12.0).is_none(),
        "center point should not hit outer frame band"
    );

    // tile_drop_target on an axis-aligned neighbor produces a seam target on the parent split.
    let entries = layout_rects(Some(root), None);
    let tdt = tile_drop_target(&entries, "p1", Edge::Right);
    assert!(tdt.seam.is_some(), "right edge of p1 inside X split should target seam");
    assert_eq!(tdt.boundary, Some(1));

    // Full Workspace drag lifecycle: threshold deadband (< 6px stays inactive), live reflow,
    // Escape cancel restores origin untouched, and click suppression lasts CLICK_SUPPRESS_MS.
    let mut opts = WorkspaceOptions::default();
    opts.types = make_view_types(&["doc"]);
    let mut ws = Workspace::new(opts, Some(doc));
    ws.set_viewport(1000.0, 600.0);
    let origin_doc = ws.get_document();

    dnd::begin_drag(&mut ws, "p1", None, Point { x: 100.0, y: 16.0 }, None, 1000.0);
    assert!(!ws.dragger.active(), "drag must stay inactive before exceeding THRESHOLD");

    // Move within threshold (3 px < 6 px): still inactive.
    dnd::move_drag(&mut ws, Point { x: 103.0, y: 16.0 }, 1010.0);
    assert!(!ws.dragger.active());
    assert!(THRESHOLD >= 6.0);

    // Move past threshold into p2's center/right: drag activates without mutating committed doc.
    dnd::move_drag(&mut ws, Point { x: 750.0, y: 300.0 }, 1020.0);
    assert!(ws.dragger.active(), "drag should activate once pointer moves past 6 px");
    assert_eq!(ws.doc.root, origin_doc.root, "live reflow must not mutate committed doc mid-drag");

    // Cancel drag (Escape): restores cleanly and suppresses clicks for CLICK_SUPPRESS_MS (350 ms).
    dnd::end_drag(&mut ws, false, 1100.0);
    assert!(!ws.dragger.active());
    assert_eq!(ws.doc.root, origin_doc.root);
    assert!(ws.dragger.suppress_clicks(1100.0 + CLICK_SUPPRESS_MS - 1.0));
    assert!(!ws.dragger.suppress_clicks(1100.0 + CLICK_SUPPRESS_MS + 1.0));
}

// ---------------------------------------------------------------------------
// 5. Navigation, Maximize Toggle, History, Saved Framings, Stage & Hidden
// ---------------------------------------------------------------------------

#[test]
fn navigation_maximize_toggle_and_history_round_trip() {
    // 3-child split exposes virtual range entries in focus_layout.
    let three = split_node(
        "s3",
        Axis::X,
        vec![1.0, 1.0, 1.0],
        vec![
            panel_node("p1", &["v1"], "v1"),
            panel_node("p2", &["v2"], "v2"),
            panel_node("p3", &["v3"], "v3"),
        ],
    );
    let fl = focus_layout(Some(&three), None);
    assert!(fl.values().any(|e| e.is_virtual), "3-child split should generate virtual ranges");
    assert_eq!(leaf_ids(Some(&three)), vec!["p1", "p2", "p3"]);

    // Pure maximize_transition enters maximize and returns to previous focus on second toggle.
    let (dest1, sess1) = maximize_transition(&fl, "s3", "s3", "p2", None);
    assert_eq!(dest1, "p2");
    assert!(sess1.is_some());
    let (dest2, sess2) = maximize_transition(&fl, "s3", "p2", "p2", sess1);
    assert_eq!(dest2, "s3");
    assert!(sess2.is_none());

    // Navigator full flow: maximize toggle -> history back/forward -> overview -> saved framing.
    let doc = sample_two_pane_doc();
    let mut nav = Navigator::default();
    nav.mode = NavigationMode::Focus;
    let mut camera = RectSpring::new(Rect::UNIT);

    nav.sync(&doc, None, &mut camera, true);
    assert!(nav.framed.is_none());
    assert!(!nav.can_go_back());

    assert!(nav.toggle(&doc, "p1", &mut camera, true));
    assert_eq!(nav.framed.as_deref(), Some("p1"));
    assert!(nav.can_go_back());

    // Save framing rejects blank names, stores valid names.
    assert!(nav.save_framing(&doc, "   ").is_none());
    let saved = nav.save_framing(&doc, "Left focus").expect("non-blank framing name");
    assert_eq!(saved.name, "Left focus");

    // Back -> overview, Forward -> p1.
    nav.back(&doc, &mut camera, true);
    assert!(nav.framed.is_none());
    assert!(nav.can_go_forward());

    nav.forward(&doc, &mut camera, true);
    assert_eq!(nav.framed.as_deref(), Some("p1"));

    // Toggle again restores unframed view.
    assert!(nav.toggle(&doc, "p1", &mut camera, true));
    assert!(nav.framed.is_none());

    // Go back to saved framing & round-trip serialize/restore.
    nav.go_framing(&doc, &saved.id, &mut camera, true);
    assert_eq!(nav.framed.as_deref(), Some("p1"));
    let serialized = nav.serialize();

    let mut nav2 = Navigator::default();
    let mut cam2 = RectSpring::new(Rect::UNIT);
    nav2.sync(&doc, None, &mut cam2, true);
    nav2.restore(&doc, Some(&serialized), &mut cam2, true);
    assert_eq!(nav2.framed.as_deref(), Some("p1"));
    assert_eq!(nav2.framings.len(), 1);
    nav2.remove_framing(&saved.id);
    assert!(nav2.framings.is_empty());

    // Stage & Hidden dock/restore via document ops.
    let hidden_doc = document::hide_panel(&doc, "p2");
    assert_eq!(hidden_doc.hidden.len(), 1);
    assert!(matches!(
        document::locate_panel(&hidden_doc, "p2"),
        Some(PanelLocation::Hidden { .. })
    ));
    let restored_doc = document::restore_panel(&hidden_doc, "p2", FloatingLayer::Overlay);
    assert!(restored_doc.hidden.is_empty());
    assert!(matches!(
        document::locate_panel(&restored_doc, "p2"),
        Some(PanelLocation::Docked(_))
    ));
}

// ---------------------------------------------------------------------------
// 6. Tabs, Inactive-Tab Close Invariant, Menus, Popout Hooks & Close Guards
// ---------------------------------------------------------------------------

#[test]
fn tabs_inactive_close_invariant_menus_popout_and_close_guards() {
    // Inactive-tab close invariant: closing an inactive tab MUST NOT change `selected` or `focused_view`.
    let mut doc = LayoutDocument::default();
    for id in ["v1", "v2", "v3"] {
        doc.views.insert(
            id.into(),
            ViewRecord { view_type: "chat".into(), params: None, title: Some(id.into()) },
        );
    }
    doc.root = Some(panel_node("p1", &["v1", "v2", "v3"], "v1"));

    let mut opts = WorkspaceOptions::default();
    let mut chat_def = ViewTypeDefinition::new("chat");
    chat_def.rules.tabbar = TabbarMode::Auto;
    opts.types.insert("chat".into(), chat_def);

    let mut ws = Workspace::new(opts, Some(doc));
    ws.set_viewport(1000.0, 600.0);
    ws.focus("v1");
    assert_eq!(ws.focused_view.as_deref(), Some("v1"));

    // Multi-tab panel with TabbarMode::Auto shows normal tab bar.
    let p1_before = ws.find_panel("p1").expect("p1 exists");
    assert_eq!(bar_mode(&ws, &p1_before), BarMode::Normal);

    // Close inactive tab v3 -> v1 remains selected and focused!
    assert!(ws.close("v3", false));
    let p1_after = ws.find_panel("p1").expect("p1 survives");
    assert_eq!(p1_after.views, vec!["v1".to_string(), "v2".to_string()]);
    assert_eq!(p1_after.selected, "v1");
    assert_eq!(ws.focused_view.as_deref(), Some("v1"));

    // Close v2 -> single tab left, TabbarMode::Auto hides tab bar.
    assert!(ws.close("v2", false));
    let p1_single = ws.find_panel("p1").expect("p1 single");
    assert_eq!(bar_mode(&ws, &p1_single), BarMode::Hidden);

    // reveal_tab scrolls right when tab overflows strip, scrolls left when tab is clipped left.
    assert!(reveal_tab(0.0, 200.0, 220.0, 100.0) >= 120.0);
    assert!(reveal_tab(150.0, 200.0, 40.0, 100.0) <= 40.0);

    // tidy_menu strips leading, trailing, and repeated consecutive separators.
    let item = |label: &str| {
        MenuEntry::Item(MenuItem {
            id: None,
            label: label.into(),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: None,
            items: None,
        })
    };
    let tidied = tidy_menu(vec![
        MenuEntry::Separator,
        MenuEntry::Separator,
        item("A"),
        MenuEntry::Separator,
        MenuEntry::Separator,
        item("B"),
        MenuEntry::Separator,
    ]);
    assert_eq!(tidied.len(), 3);
    assert!(matches!(tidied[0], MenuEntry::Item(_)));
    assert!(matches!(tidied[1], MenuEntry::Separator));
    assert!(matches!(tidied[2], MenuEntry::Item(_)));

    // Popout hook fires and emits WorkspaceEvent::PopoutRequested.
    let popout_count = Arc::new(AtomicUsize::new(0));
    let popout_counter = Arc::clone(&popout_count);
    ws.popout_hook = Some(Arc::new(move |req| {
        assert_eq!(req.view_id, "v1");
        popout_counter.fetch_add(1, Ordering::SeqCst);
        false // keep in workspace for inspection
    }));
    let req = request_popout(&mut ws, "v1").expect("popout request should be produced");
    assert_eq!(req.view_id, "v1");
    assert_eq!(popout_count.load(Ordering::SeqCst), 1);
    let events = ws.drain_events();
    assert!(events.iter().any(|e| matches!(e, WorkspaceEvent::PopoutRequested(r) if r.view_id == "v1")));

    // ViewController close guard vetoes close until removed.
    let mut vc = ViewController::new(
        "v1".into(),
        "chat".into(),
        ViewState {
            visible: true,
            focused: true,
            selected: true,
            placement: ViewPlacement::Docked,
            interactive: true,
            size: Size { width: 400.0, height: 300.0 },
            scale: 1.0,
            title: "Chat".into(),
            badge: None,
            panel_id: "p1".into(),
            params: Params::new(),
        },
    );
    assert!(vc.can_close());
    let token = vc.add_close_guard(Arc::new(|| false));
    assert!(!vc.can_close());
    vc.remove_close_guard(token);
    assert!(vc.can_close());
}

// ---------------------------------------------------------------------------
// 7. Persistence, Debouncer, FileStorage, onMissingType & stable_json
// ---------------------------------------------------------------------------

#[test]
fn persist_version_mismatch_and_missing_type_policies() {
    let mut mem = MemoryStorage::new();
    let cfg_v1 = PersistConfig::new("trellis.test").with_version(1);
    let doc = sample_two_pane_doc();

    // Round-trip save & load with matching version.
    save_persisted(&mut mem, &cfg_v1, &doc);
    let loaded = load_persisted(&mem, &cfg_v1).expect("matching version should load");
    assert_eq!(loaded.schema, 1);
    assert_eq!(loaded.version, Some(json!(1)));
    assert_eq!(loaded.root, doc.root);
    assert_eq!(loaded.views, doc.views);

    // Numeric float equivalence matching JS `===` (1 vs 1.0) and string mismatch ("1" != 1).
    let cfg_v1_str = PersistConfig::new("trellis.test").with_version("1");
    assert!(load_persisted(&mem, &cfg_v1_str).is_none());

    // Version mismatch returns None.
    let cfg_v2 = PersistConfig::new("trellis.test").with_version(2);
    assert!(load_persisted(&mem, &cfg_v2).is_none());

    // Missing version when stored doc has version returns None.
    let cfg_none = PersistConfig::new("trellis.test");
    assert!(load_persisted(&mem, &cfg_none).is_none());

    // Migration hook rescues a version-mismatched persisted document.
    let migrated = load_persisted_with_migrate(&mem, &cfg_v2, |mut raw| {
        raw["version"] = json!(2);
        serde_json::from_value::<LayoutDocument>(raw).ok()
    })
    .expect("migration hook should upgrade v1 -> v2");
    assert_eq!(migrated.version, Some(json!(2)));
    assert_eq!(migrated.root, doc.root);

    // Invalid schema (!= 1) and corrupt JSON return None.
    mem.set_item("trellis.bad-schema", r#"{"schema":2,"root":null,"views":{}}"#);
    assert!(load_persisted(&mem, &PersistConfig::new("trellis.bad-schema")).is_none());
    mem.set_item("trellis.corrupt", "{not valid json");
    assert!(load_persisted(&mem, &PersistConfig::new("trellis.corrupt")).is_none());

    // Clear persisted removes key.
    clear_persisted(&mut mem, &cfg_v1);
    assert!(load_persisted(&mem, &cfg_v1).is_none());

    // PersistDebouncer waits PERSIST_DEBOUNCE_MS (120 ms) before flushing.
    let mut debouncer = PersistDebouncer::default();
    assert!(approx(debouncer.debounce_ms, PERSIST_DEBOUNCE_MS, 1e-9));
    debouncer.schedule(doc.clone(), 1000.0);
    assert!(debouncer.is_pending());
    assert!(!debouncer.poll(1050.0, &mut mem, &cfg_v1));
    assert!(load_persisted(&mem, &cfg_v1).is_none());
    assert!(debouncer.poll(1120.0, &mut mem, &cfg_v1));
    assert!(!debouncer.is_pending());
    assert!(load_persisted(&mem, &cfg_v1).is_some());

    // prepare_document: MissingTypePolicy::Placeholder vs MissingTypePolicy::Drop.
    let mut mixed = sample_two_pane_doc();
    mixed.views.get_mut("v2").unwrap().view_type = "obsolete".into();
    let known = make_view_types(&["doc"]);

    let kept = prepare_document(mixed.clone(), &known, MissingTypePolicy::Placeholder);
    assert!(kept.views.contains_key("v1"));
    assert!(kept.views.contains_key("v2"), "Placeholder policy must retain unknown view");

    let dropped = prepare_document(mixed, &known, MissingTypePolicy::Drop);
    assert!(dropped.views.contains_key("v1"));
    assert!(!dropped.views.contains_key("v2"), "Drop policy must close unknown view");
    assert_eq!(panels_of(dropped.root.as_ref()).len(), 1);

    // stable_json produces identical output regardless of insertion order.
    let a = json!({ "z": 1, "a": { "d": true, "b": [3, 2, 1] }, "m": null });
    let b = json!({ "m": null, "a": { "b": [3, 2, 1], "d": true }, "z": 1 });
    assert_eq!(stable_json(&a), stable_json(&b));
    assert_eq!(
        stable_json(&a),
        r#"{"a":{"b":[3,2,1],"d":true},"m":null,"z":1}"#
    );

    // FileStorage atomic round-trip + traversal-safe path encoding in a unique temp directory.
    let dir = std::env::temp_dir().join(format!(
        "trellis-file-storage-test-{}",
        std::process::id()
    ));
    let mut fs_store = FileStorage::new(dir.clone());
    // Ensure path traversal key stays strictly inside `dir`.
    let escaped = fs_store.path_for("../evil/key");
    assert_eq!(escaped.parent(), Some(dir.as_path()));
    assert_ne!(fs_store.path_for("a/b"), fs_store.path_for("a_b"));

    if !rune::is_headless() {
        save_persisted(&mut fs_store, &cfg_v1, &doc);
        let disk_loaded = load_persisted(&fs_store, &cfg_v1).expect("FileStorage should round-trip");
        assert_eq!(disk_loaded.root, doc.root);
        clear_persisted(&mut fs_store, &cfg_v1);
        assert!(load_persisted(&fs_store, &cfg_v1).is_none());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 8. Keymap Defaults, Overrides, Matching, Editable Guard & Gestures
// ---------------------------------------------------------------------------

#[test]
fn keymap_defaults_and_platform_formatting() {
    let km = default_keymap();
    assert_eq!(km.len(), Command::ALL.len());
    assert_eq!(km[&Command::FrameToggle].as_deref(), Some("Mod+Shift+Enter"));
    assert_eq!(km[&Command::NavigationBack].as_deref(), Some("Mod+Alt+ArrowLeft"));
    assert_eq!(km[&Command::NavigationForward].as_deref(), Some("Mod+Alt+ArrowRight"));
    assert_eq!(km[&Command::NavigationOverview].as_deref(), Some("Mod+Alt+ArrowUp"));
    assert_eq!(km[&Command::NavigationStepOut].as_deref(), Some("Escape"));
    assert_eq!(km[&Command::PanelNext].as_deref(), Some("F6"));
    assert_eq!(km[&Command::PanelPrevious].as_deref(), Some("Shift+F6"));
    assert_eq!(km[&Command::TabNext].as_deref(), Some("Mod+Alt+]"));
    assert_eq!(km[&Command::TabPrevious].as_deref(), Some("Mod+Alt+["));
    assert_eq!(km[&Command::ViewClose].as_deref(), Some("Mod+Alt+W"));
    assert_eq!(km[&Command::PanelFloat], None);
    assert_eq!(km[&Command::PanelHide], None);

    // Round-trip Command string IDs.
    for cmd in Command::ALL {
        assert_eq!(Command::from_str_id(cmd.as_str()), Some(cmd));
    }

    // Host overrides (theuth overrides frame.toggle -> Mod+Alt+Enter and can unbind commands).
    let mut overrides = Keymap::new();
    overrides.insert(Command::FrameToggle, Some("Mod+Alt+Enter".into()));
    overrides.insert(Command::ViewClose, None);
    let merged = merge_keymap(&overrides);
    assert_eq!(merged[&Command::FrameToggle].as_deref(), Some("Mod+Alt+Enter"));
    assert_eq!(merged[&Command::ViewClose], None);
    assert_eq!(merged[&Command::PanelNext].as_deref(), Some("F6"));

    // parse_combo edge cases.
    let parsed_w = parse_combo("Mod+Alt+W");
    assert!(parsed_w.mod_key && parsed_w.alt && !parsed_w.shift && !parsed_w.ctrl);
    assert_eq!(parsed_w.code.as_deref(), Some("KeyW"));

    let parsed_bracket = parse_combo("Mod+Alt+]");
    assert_eq!(parsed_bracket.code.as_deref(), Some("BracketRight"));

    let parsed_plus = parse_combo("Mod++");
    assert!(parsed_plus.mod_key);
    assert_eq!(parsed_plus.key, "+");

    // Platform formatting matching `src/runtime/keymap.ts` 1:1.
    assert_eq!(format_combo("Mod+Shift+Enter", true), "\u{21E7}\u{2318}\u{21A9}");
    assert_eq!(format_combo("Mod+Alt+Enter", true), "\u{2325}\u{2318}\u{21A9}");
    assert_eq!(format_combo("Mod+Alt+ArrowLeft", true), "\u{2325}\u{2318}\u{2190}");
    assert_eq!(format_combo("Mod+Alt+W", true), "\u{2325}\u{2318}W");
    assert_eq!(format_combo("Mod+Shift+Enter", false), "Ctrl+Shift+Enter");
    assert_eq!(format_combo("Mod+Alt+ArrowLeft", false), "Ctrl+Alt+\u{2190}");
    assert_eq!(format_combo("Shift+F6", false), "Shift+F6");

    // Key matching on macOS vs Linux/Windows.
    let mac_close = KeyEvent {
        key: Key::Command('w'),
        mods: Mods { cmd: true, logo: true, alt: true, ..Mods::NONE },
    };
    assert!(matches_key(&mac_close, "Mod+Alt+W", true));
    assert!(!matches_key(&mac_close, "Mod+Alt+W", false));

    let win_close = KeyEvent {
        key: Key::Command('w'),
        mods: Mods { cmd: true, ctrl: true, alt: true, ..Mods::NONE },
    };
    assert!(matches_key(&win_close, "Mod+Alt+W", false));
    assert!(!matches_key(&win_close, "Mod+Alt+W", true));

    let f6_shift = KeyEvent {
        key: Key::Function(6),
        mods: Mods::SHIFT,
    };
    assert!(matches_key(&f6_shift, "Shift+F6", true));
    assert!(!matches_key(&f6_shift, "F6", true));

    // Editable-element guard: plain keys (Escape, F6, Shift+F6) MUST NOT be swallowed in text input,
    // while combos with Mod/Ctrl/Alt still match.
    let esc = KeyEvent { key: Key::Escape, mods: Mods::NONE };
    assert_eq!(match_key_event(&esc, &km, false, true), Some(Command::NavigationStepOut));
    assert_eq!(match_key_event(&esc, &km, true, true), None);
    assert_eq!(match_key_event(&f6_shift, &km, false, true), Some(Command::PanelPrevious));
    assert_eq!(match_key_event(&f6_shift, &km, true, true), None);
    assert_eq!(match_key_event(&mac_close, &km, true, true), Some(Command::ViewClose));

    // Context guard: navigation.stepOut only matches when framed && !in_content.
    assert_eq!(
        match_key_event_with_context(&esc, &km, false, false, false, true),
        None
    );
    assert_eq!(
        match_key_event_with_context(&esc, &km, false, true, true, true),
        None
    );
    assert_eq!(
        match_key_event_with_context(&esc, &km, false, true, false, true),
        Some(Command::NavigationStepOut)
    );

    // Gestures: default chords, chord parsing, matching, and notched wheel detection.
    let mac_g = default_gesture_keys(true);
    let win_g = default_gesture_keys(false);
    assert_eq!(mac_g.scale.len(), 2);
    assert_eq!(win_g.scale.len(), 1);

    let parsed_scale = parse_chord("Mod+Alt+V", true);
    assert!(parsed_scale.meta && parsed_scale.alt && !parsed_scale.ctrl);
    assert_eq!(parsed_scale.keys, vec!["KeyV".to_string()]);

    let mut held = HashSet::new();
    held.insert("KeyV".to_string());
    let mods_mac_alt_meta = ModifierFlags { ctrl: false, meta: true, alt: true, shift: false };
    assert!(matches_chord(mods_mac_alt_meta, &mac_g.scale, &held, true));
    assert!(!matches_chord(mods_mac_alt_meta, &mac_g.scale, &HashSet::new(), true));

    // Mod+Ctrl on macOS matches scale without any extra held letter key.
    let mods_mac_ctrl_meta = ModifierFlags { ctrl: true, meta: true, alt: false, shift: false };
    assert!(matches_chord(mods_mac_ctrl_meta, &mac_g.scale, &HashSet::new(), true));

    // Notched wheel vs smooth trackpad.
    assert!(is_notched_wheel(0.0, 120.0, false));
    assert!(is_notched_wheel(0.0, -40.0, false));
    assert!(is_notched_wheel(0.0, 3.0, true));
    assert!(!is_notched_wheel(0.0, 12.0, false));
    assert!(!is_notched_wheel(0.0, 40.5, false));
    assert!(!is_notched_wheel(0.0, f64::NAN, false));
}

// ---------------------------------------------------------------------------
// 9. Theme Token Resolution & Motion Physics Convergence
// ---------------------------------------------------------------------------

#[test]
fn theme_tokens_and_motion_physics_converge() {
    // Stock themes resolve distinct surfaces and System follows system_dark.
    let light = tokens_for_theme(Theme::Light, false);
    let dark = tokens_for_theme(Theme::Dark, true);
    let sys_light = tokens_for_theme(Theme::System, false);
    let sys_dark = tokens_for_theme(Theme::System, true);
    assert_eq!(sys_light, light);
    assert_eq!(sys_dark, dark);
    assert_ne!(light.bg, dark.bg);
    assert!(approx(f64::from(light.tabbar_height), 34.0, 1e-4));

    // resolve_tokens applies custom overrides and forced_colors flag.
    let mut custom = light;
    custom.gap = 1.0;
    custom.radius = 0.0;
    let resolved = resolve_tokens(Theme::Light, false, Some(&custom), true);
    assert!(approx(f64::from(resolved.gap), 1.0, 1e-6));
    assert!(approx(f64::from(resolved.radius), 0.0, 1e-6));
    assert!(resolved.forced_colors);

    // RectSpring converges smoothly to target and stops within SPRING_EPSILON.
    let mut spring = RectSpring::new(Rect::UNIT);
    assert!(!spring.moving());
    spring.target = Rect { x: 0.25, y: 0.1, w: 0.5, h: 0.75 };
    assert!(spring.moving());

    let mut settled = false;
    for _ in 0..300 {
        if !spring.step(1.0 / 60.0) {
            settled = true;
            break;
        }
    }
    assert!(settled, "RectSpring must settle within 5 seconds at 60 Hz");
    assert!(!spring.moving());
    assert!(approx(spring.value.x, 0.25, SPRING_EPSILON));
    assert!(approx(spring.value.y, 0.1, SPRING_EPSILON));
    assert!(approx(spring.value.w, 0.5, SPRING_EPSILON));
    assert!(approx(spring.value.h, 0.75, SPRING_EPSILON));

    // LayoutTween interpolates via easeOutQuint over LAYOUT_MS (460 ms) and stops cleanly.
    let mut tween = LayoutTween::default();
    assert!(!tween.active());
    let mut from = HashMap::new();
    from.insert("p1".to_string(), Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
    tween.begin(from, 1000.0);
    assert!(tween.active());

    let target = Rect { x: 0.0, y: 0.0, w: 0.5, h: 1.0 };
    assert!(tween.step(1000.0 + LAYOUT_MS * 0.5, LAYOUT_MS));
    let mid = tween.apply("p1", target);
    assert!(mid.w < 1.0 && mid.w > 0.5, "mid-tween width should lie strictly between start and target");

    assert!(!tween.step(1000.0 + LAYOUT_MS, LAYOUT_MS));
    assert!(!tween.active());
    assert!(same_rect(tween.apply("p1", target), target));

    // Easing curves obey endpoint & monotonicity invariants.
    assert!(approx(ease_out_quint(0.0), 0.0, 1e-9));
    assert!(approx(ease_out_quint(1.0), 1.0, 1e-9));
    assert!(ease_out_quint(0.5) > 0.9);
    assert!(approx(dock_ease(0.0), 0.0, 1e-9));
    assert!(approx(dock_ease(1.0), 1.0, 1e-9));
    assert!(dock_ease(0.5) > 0.5);
    assert!(approx(cubic_bezier(0.22, 1.0, 0.36, 1.0, 0.0), 0.0, 1e-9));
    assert!(approx(cubic_bezier(0.22, 1.0, 0.36, 1.0, 1.0), 1.0, 1e-9));
}
