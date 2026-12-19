//! Port of `crates/desktop/ui/src/components/chat/ArtifactCard.tsx`.
//!
//! Renders inline transcript artifact cards with kind glyph, 56×72 preview slot,
//! version switcher, Preview/Source segmented toggle, Copy, Export, More menu,
//! "Open in pane" (`show_artifact` -> `TileKind::Artifact` or side sheet), and
//! running/compiling/error/inline states.
//!
//! Owned by lane `session-artifacts`.

#![allow(dead_code)]

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::Markdown;
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::session::artifact_panel::{
    ArtifactMeta, extract_artifact_meta, find_artifact_versions, kind_icon, show_artifact,
};
use crate::session::diagram_frame::{
    b64_decode, format_bytes, save_bytes_dialog, svg_preview_el,
};
use crate::session::{
    CardCtx, Entry, EntryKind, ToolStatus, mermaid_card, model3d_card, typst_card,
};
use crate::theme::{Tok, radius, sp, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit;
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry,
    DropdownMenuItemProps, badge, button_with, dropdown_menu, dropdown_menu_item, tooltip,
};
use crate::web::{WebEvent, WebHeight, WebSandbox, WebSource, WebSpec, web_post, web_view};
use crate::wire::methods;

// ---------------------------------------------------------------------------
// HtmlPage parity constants, cap math, console error ring, and async caches
// (Port of `crates/desktop/ui/src/components/chat/HtmlPage.tsx`)
// ---------------------------------------------------------------------------

/// Minimum height of an inline HTML page frame (`HtmlPage.tsx:MIN_HEIGHT`).
pub const HTML_MIN_HEIGHT: f32 = 80.0;
/// Maximum height cap for inline HTML cards (`HtmlPage.tsx:MAX_HEIGHT`).
pub const HTML_MAX_HEIGHT: f32 = 2000.0;
/// Default placeholder height while the document has not yet measured (`HtmlPage.tsx:RESERVE_HEIGHT`).
pub const HTML_RESERVE_HEIGHT: f32 = 240.0;
const HTML_MAX_ERRORS: usize = 20;
const HTML_MAX_ERROR_CHARS: usize = 500;
const HTML_HEIGHT_CACHE_LIMIT: usize = 128;

/// Vertical cap policy for [`view_html_page`], matching `HtmlPage.tsx:Cap`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HtmlCap {
    /// No upper height cap (used inside the Artifact Panel / Tile).
    Uncapped,
    /// Clamp content height to `[HTML_MIN_HEIGHT, max]` and let the page scroll inside.
    Capped(f32),
}

impl HtmlCap {
    pub fn max_height(self) -> Option<f32> {
        match self {
            Self::Uncapped => None,
            Self::Capped(h) => Some(h.clamp(HTML_MIN_HEIGHT, HTML_MAX_HEIGHT)),
        }
    }
}

/// Extract the height cap from `show` tool arguments (`HtmlPage.tsx:capFromArgs`).
pub fn cap_from_args(args: &Value) -> HtmlCap {
    if let Some(h) = args.get("height").and_then(Value::as_f64) {
        if h.is_finite() {
            return HtmlCap::Capped((h as f32).clamp(HTML_MIN_HEIGHT, HTML_MAX_HEIGHT));
        }
    }
    HtmlCap::Capped(HTML_MAX_HEIGHT)
}

/// Compute the rendered frame height for a reported document height and cap (`HtmlPage.tsx:frameHeight`).
pub fn frame_height(reported: Option<f32>, cap: HtmlCap) -> f32 {
    let raw = match reported {
        Some(h) if h.is_finite() && h > 0.0 => h.max(HTML_MIN_HEIGHT),
        _ => HTML_RESERVE_HEIGHT,
    };
    match cap.max_height() {
        Some(max) => raw.min(max),
        None => raw,
    }
}

/// Append a console error entry matching `HtmlPage.tsx:errorsAfter` (only `"error"` level,
/// truncated to 500 chars, capped at 20 entries).
pub fn errors_after(prev: &[String], level: &str, text_msg: &str) -> Option<Vec<String>> {
    if level != "error" || prev.len() >= HTML_MAX_ERRORS {
        return None;
    }
    let clipped: String = text_msg.chars().take(HTML_MAX_ERROR_CHARS).collect();
    let mut next = prev.to_vec();
    next.push(clipped);
    Some(next)
}

fn is_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

#[derive(Clone, Debug, Default)]
struct HtmlRuntime {
    loading: bool,
    errors: Vec<String>,
}

#[derive(Clone, Debug)]
enum HtmlBytesState {
    Loading,
    Ready(Arc<str>),
    Error(String),
}

fn html_heights() -> &'static Mutex<HashMap<String, f32>> {
    static MAP: OnceLock<Mutex<HashMap<String, f32>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn html_runtime() -> &'static Mutex<HashMap<String, HtmlRuntime>> {
    static MAP: OnceLock<Mutex<HashMap<String, HtmlRuntime>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn html_bytes_cache() -> &'static Mutex<HashMap<String, HtmlBytesState>> {
    static MAP: OnceLock<Mutex<HashMap<String, HtmlBytesState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn recall_html_height(key: &str) -> Option<f32> {
    html_heights().lock().ok()?.get(key).copied()
}

fn store_html_height(key: &str, height: f32) -> bool {
    if !height.is_finite() || height <= 0.0 {
        return false;
    }
    let clamped = height.max(HTML_MIN_HEIGHT);
    let Ok(mut map) = html_heights().lock() else {
        return false;
    };
    if let Some(&prev) = map.get(key) {
        if (prev - clamped).abs() < 1.0 {
            return false;
        }
    }
    if map.len() >= HTML_HEIGHT_CACHE_LIMIT {
        map.clear();
    }
    map.insert(key.to_owned(), clamped);
    true
}

fn get_html_runtime(key: &str) -> HtmlRuntime {
    html_runtime()
        .lock()
        .ok()
        .and_then(|m| m.get(key).cloned())
        .unwrap_or_default()
}

fn set_html_loading(key: &str, loading: bool) -> bool {
    let Ok(mut map) = html_runtime().lock() else {
        return false;
    };
    if map.len() >= HTML_HEIGHT_CACHE_LIMIT {
        map.clear();
    }
    let entry = map.entry(key.to_owned()).or_default();
    if entry.loading == loading {
        return false;
    }
    entry.loading = loading;
    true
}

fn push_html_error(key: &str, level: &str, msg: &str) -> bool {
    let Ok(mut map) = html_runtime().lock() else {
        return false;
    };
    if map.len() >= HTML_HEIGHT_CACHE_LIMIT {
        map.clear();
    }
    let entry = map.entry(key.to_owned()).or_default();
    let Some(next) = errors_after(&entry.errors, level, msg) else {
        return false;
    };
    entry.errors = next;
    true
}

fn resolve_html_bytes(
    s: &State,
    session_id: &str,
    artifact_id: &str,
    rev_key: &str,
) -> HtmlBytesState {
    if artifact_id.trim().is_empty() {
        return HtmlBytesState::Error("Missing artifact id".into());
    }
    let cache_key = format!("{session_id}:{artifact_id}");
    if let Ok(map) = html_bytes_cache().lock() {
        if let Some(st) = map.get(&cache_key) {
            return st.clone();
        }
    }
    if let Ok(mut map) = html_bytes_cache().lock() {
        if map.len() > 64 {
            map.clear();
        }
        map.insert(cache_key.clone(), HtmlBytesState::Loading);
    }

    let ck = cache_key;
    let rk = rev_key.to_owned();
    let sid = if session_id.is_empty() {
        None
    } else {
        Some(session_id.to_owned())
    };
    s.rpc
        .call::<methods::ArtifactBytes>((artifact_id.to_owned(), sid), move |st, res, _tx| {
            let next = match res {
                Ok(payload) => match b64_decode(&payload.bytes) {
                    Some(raw) => match String::from_utf8(raw) {
                        Ok(html) => HtmlBytesState::Ready(Arc::from(html)),
                        Err(_) => HtmlBytesState::Error("HTML artifact is not valid UTF-8".into()),
                    },
                    None => HtmlBytesState::Error("Failed to decode HTML artifact payload".into()),
                },
                Err(e) => HtmlBytesState::Error(e.message),
            };
            if let Ok(mut map) = html_bytes_cache().lock() {
                map.insert(ck, next);
            }
            let rev = st.ui.highlighted_index(&rk);
            st.ui.set_highlighted_index(&rk, rev.wrapping_add(1));
        });
    HtmlBytesState::Loading
}

fn clear_html_bytes_cache(session_id: &str, artifact_id: &str) {
    let cache_key = format!("{session_id}:{artifact_id}");
    if let Ok(mut map) = html_bytes_cache().lock() {
        map.remove(&cache_key);
    }
}

/// Open an HTML artifact in the system browser without blocking the UI thread.
fn open_html_in_browser(path: Option<&str>, html: Option<&str>, name: &str, tx: &mut Tx) {
    if let Some(p) = path.filter(|s| !s.trim().is_empty()) {
        let _ = tx.open_path(Path::new(p));
        return;
    }
    let Some(content) = html.map(str::to_owned) else {
        return;
    };
    let safe_stem: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    let stem = safe_stem.strip_suffix("-html").unwrap_or(&safe_stem);
    let file_name = if stem.is_empty() {
        "theuth-page.html".to_owned()
    } else {
        format!("{stem}.html")
    };
    // Write temp HTML and invoke the OS opener on a background thread so the UI thread never blocks.
    std::thread::spawn(move || {
        let dir = std::env::temp_dir().join("theuth-html-preview");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let dest = dir.join(file_name);
        if std::fs::write(&dest, content.as_bytes()).is_err() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(&dest).spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(&dest).spawn();
        }
        #[cfg(target_os = "windows")]
        {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", ""])
                .arg(&dest)
                .spawn();
        }
    });
}

/// Frozen seam (`CONTRACT.md`): inline artifact card inside the session transcript.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
) -> El {
    let t = tok(cx);
    let Some(base_art) = extract_artifact_meta(entry) else {
        return el().key(format!("artcard:noop:{}", entry.id));
    };

    let card_key = format!("artcard:{}:{}", ctx.session_id, entry.id);
    let ver_key = format!("artcard:ver:{card_key}");
    let slice = s.session.slices.get(ctx.session_id);
    let versions = slice
        .map(|sl| find_artifact_versions(sl, &base_art.name))
        .unwrap_or_default();

    // Respect user-selected version from the card's version switcher when present.
    let art: ArtifactMeta = s
        .ui
        .highlighted(&ver_key)
        .and_then(|cid| versions.iter().find(|v| v.call_id == cid).cloned())
        .unwrap_or(base_art);

    // 1. Running / Compiling state
    if art.status == ToolStatus::Running {
        return render_running_card(t, &card_key, &art);
    }

    // 2. Error state
    if art.status == ToolStatus::Error {
        return render_error_card(s, cx, t, &card_key, &art);
    }

    // 3. Inline rich renderers
    if !ctx.compact {
        if art.kind == "html" {
            let cap = match &entry.kind {
                EntryKind::Tool { input, .. } => cap_from_args(input),
                _ => HtmlCap::Capped(HTML_MAX_HEIGHT),
            };
            return render_inline_html_card(
                s,
                cx,
                t,
                &card_key,
                &ver_key,
                &art,
                &versions,
                ctx.session_id,
                cap,
            );
        }
        if let Some(ref content) = art.inline_content {
            match art.kind.as_str() {
                "mermaid" => {
                    return mermaid_card::view(s, cx, &card_key, content, ctx.session_id);
                }
                "typst" => {
                    return typst_card::view(s, cx, &card_key, content, ctx.session_id);
                }
                "scene" => {
                    return model3d_card::view(s, cx, &card_key, content, ctx.session_id);
                }
                _ => {}
            }
        }
    }

    // 4. Standard ArtifactCard (56×72 Preview slot + title/meta + toolbar + optional inline drawer)
    let drawer_mode_key = format!("artcard:mode:{card_key}");
    let copied_key = format!("artcard:copied:{card_key}");
    let more_key = format!("artcard:more:{card_key}");
    let mode = s.ui.highlighted(&drawer_mode_key).unwrap_or("");
    let copied = s.ui.is_open(&copied_key);

    let header = build_card_header(
        s,
        cx,
        t,
        &card_key,
        &ver_key,
        &drawer_mode_key,
        &copied_key,
        &more_key,
        &art,
        &versions,
        mode,
        copied,
        ctx.session_id,
    );

    let preview_slot = build_preview_slot(s, cx, t, &card_key, &art);

    let mut meta_parts = vec![art.name.clone(), art.kind.to_ascii_uppercase()];
    if let Some(pages) = art.pages {
        meta_parts.push(format!(
            "{pages} {}",
            if pages == 1 { "page" } else { "pages" }
        ));
    }
    if art.bytes > 0 {
        meta_parts.push(format_bytes(art.bytes));
    }
    if art.status == ToolStatus::Interrupted {
        meta_parts.push("interrupted".into());
    }

    let mut info_col = col()
        .key(format!("artcard:info:{card_key}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(sp(1.0))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(sp(1.5))
                .child(
                    text(&art.title)
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(if art.version > 1 && versions.len() <= 1 {
                    badge(cx, format!("v{}", art.version), BadgeVariant::Secondary)
                } else {
                    el()
                }),
        )
        .child(
            text(meta_parts.join(" · "))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .truncate(),
        );

    if let Some(ref origin) = art.origin {
        info_col = info_col.child(
            row()
                .items_center()
                .gap(sp(1.0))
                .child(icons::folder(11.0, t.fg_tertiary))
                .child(
                    text(origin)
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate(),
                ),
        );
    }

    let sid_open = ctx.session_id.to_owned();
    let cid_open = art.call_id.clone();
    let title_open = art.title.clone();

    let body_row = row()
        .key(format!("artcard:body:{card_key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(3.0))
        .padding(sp(3.0))
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .label(format!("Open artifact {}", art.title))
        .child(preview_slot)
        .child(info_col)
        .child(icons::chevron_right(14.0, t.fg_tertiary))
        .on_press(move |st: &mut State, tx: &mut Tx| {
            show_artifact(st, &sid_open, &cid_open, &title_open, tx);
        });

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .my(sp(1.5))
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.bg_layer_1)
        .child(header)
        .child(body_row);

    // Optional inline Preview / Source disclosure drawer
    if !mode.is_empty() {
        if let Some(ref content) = art.inline_content {
            card = card.child(render_inline_drawer(cx, t, &card_key, &art, content, mode));
        }
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn build_card_header(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    card_key: &str,
    ver_key: &str,
    drawer_mode_key: &str,
    copied_key: &str,
    more_key: &str,
    art: &ArtifactMeta,
    versions: &[ArtifactMeta],
    mode: &str,
    copied: bool,
    session_id: &str,
) -> El {
    let mut hdr = row()
        .key(format!("artcard:hdr:{card_key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(1.5))
        .px(sp(2.5))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::wrench(12.0, t.fg_tertiary))
        .child(
            text(&art.tool_name)
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        );

    // Version switcher when multiple versions exist
    if versions.len() > 1 {
        let vm_key = format!("artcard:vmenu:{card_key}");
        let trig = button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::chevron_down(11.0, t.fg_secondary),
                text: format!("v{}", art.version),
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{vm_key}:trig"))
                .has_svg(true),
        )
        .press_on_return();
        let entries: Vec<DropdownEntry> = versions
            .iter()
            .rev()
            .map(|v| {
                let vk = ver_key.to_owned();
                let cid = v.call_id.clone();
                let is_cur = v.call_id == art.call_id;
                DropdownEntry::Item(dropdown_menu_item(
                    cx,
                    &vm_key,
                    format!("v{}", v.version),
                    format!("v{} · {}", v.version, format_bytes(v.bytes)),
                    DropdownMenuItemProps::default().icon(if is_cur {
                        icons::check(12.0, t.fg_accent)
                    } else {
                        icons::file(12.0, t.fg_tertiary)
                    }),
                    move |st, _tx| {
                        st.ui.set_highlighted(&vk, cid.clone());
                    },
                ))
            })
            .collect();
        hdr = hdr.child(dropdown_menu(s, cx, &vm_key, trig, entries));
    }

    hdr = hdr.child(spacer());

    // Inline Preview / Source segmented toggle when inline content is available
    if art.inline_content.is_some() && art.is_text_kind() {
        let mk_prev = drawer_mode_key.to_owned();
        let mk_src = drawer_mode_key.to_owned();
        let prev_active = mode == "preview";
        let src_active = mode == "source";
        hdr = hdr.child(
            row()
                .key(format!("artcard:seg:{card_key}"))
                .items_center()
                .gap(2.0)
                .padding(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_3)
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Preview".into()),
                        ButtonProps::new(
                            if prev_active {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("artcard:segp:{card_key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        if st.ui.highlighted(&mk_prev) == Some("preview") {
                            st.ui.clear_highlighted(&mk_prev);
                        } else {
                            st.ui.set_highlighted(&mk_prev, "preview");
                        }
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Source".into()),
                        ButtonProps::new(
                            if src_active {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("artcard:segs:{card_key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        if st.ui.highlighted(&mk_src) == Some("source") {
                            st.ui.clear_highlighted(&mk_src);
                        } else {
                            st.ui.set_highlighted(&mk_src, "source");
                        }
                    }),
                ),
        );
    }

    // Copy button
    let copy_payload = art
        .inline_content
        .clone()
        .or_else(|| art.path.clone())
        .unwrap_or_else(|| art.name.clone());
    let ck = copied_key.to_owned();
    hdr = hdr.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(if copied {
                icons::check(12.0, t.status_success_fg)
            } else {
                icons::copy(12.0, t.fg_secondary)
            }),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("artcard:copy:{card_key}"))
                .a11y_label("Copy artifact"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, tx: &mut Tx| {
            tx.copy(copy_payload.clone());
            st.ui.open(&ck);
        }),
        if copied { "Copied" } else { "Copy" },
    ));

    // Export button
    let dl_name = art.name.clone();
    let dl_ext = art.ext().to_owned();
    let dl_inline = art.inline_content.clone();
    let dl_aid = art.id.clone();
    let dl_sid = session_id.to_owned();
    hdr = hdr.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::download(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("artcard:dl:{card_key}"))
                .a11y_label("Export artifact"),
        )
        .press_on_return()
        .on_press(move |_st: &mut State, tx: &mut Tx| {
            if let Some(ref text_src) = dl_inline {
                save_bytes_dialog(tx, &dl_name, "Artifact", &dl_ext, text_src.as_bytes().to_vec());
            } else {
                let mut opts = rune::FileDialogOptions::default();
                opts.title = format!("Export {dl_name}");
                opts.file_name = Some(dl_name.clone());
                let aid = dl_aid.clone();
                let sid = if dl_sid.is_empty() {
                    None
                } else {
                    Some(dl_sid.clone())
                };
                tx.save_file::<State>(opts, move |st2, res, _tx2| {
                    if let Ok(Some(dest)) = res {
                        st2.rpc.fire::<methods::ExportArtifact>((
                            aid.clone(),
                            dest.to_string_lossy().into_owned(),
                            sid.clone(),
                        ));
                    }
                });
            }
        }),
        "Export…",
    ));

    // Open in pane button
    let sid_pane = session_id.to_owned();
    let cid_pane = art.call_id.clone();
    let ttl_pane = art.title.clone();
    hdr = hdr.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::panel_right(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("artcard:pane:{card_key}"))
                .a11y_label("Open in pane"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, tx: &mut Tx| {
            let _ = crate::panes::open_tile(
                st,
                TileKind::Artifact,
                sid_pane.clone(),
                Some(format!("artifact:{sid_pane}")),
                ttl_pane.clone(),
                serde_json::json!({ "callId": cid_pane }),
                Some(DropEdge::Right),
                tx,
            );
        }),
        "Open in pane",
    ));

    // Overflow `⋯` menu (Open in pane, Open in side panel, Copy path)
    let sid_m1 = session_id.to_owned();
    let cid_m1 = art.call_id.clone();
    let ttl_m1 = art.title.clone();
    let sid_m2 = session_id.to_owned();
    let cid_m2 = art.call_id.clone();
    let path_copy = art.path.clone().or_else(|| art.origin.clone());

    let more_trig = button_with(
        cx,
        ButtonContent::Icon(icons::more_horizontal(12.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("{more_key}:trig"))
            .a11y_label("More artifact actions"),
    )
    .press_on_return();

    let mut more_items = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            more_key,
            "open_pane",
            "Open in pane",
            DropdownMenuItemProps::default().icon(icons::panel_right(13.0, t.fg_secondary)),
            move |st, tx| {
                let _ = crate::panes::open_tile(
                    st,
                    TileKind::Artifact,
                    sid_m1.clone(),
                    Some(format!("artifact:{sid_m1}")),
                    ttl_m1.clone(),
                    serde_json::json!({ "callId": cid_m1 }),
                    Some(DropEdge::Right),
                    tx,
                );
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            more_key,
            "open_sheet",
            "Open in side panel",
            DropdownMenuItemProps::default().icon(icons::eye(13.0, t.fg_secondary)),
            move |st, _tx| {
                if let Some(sl) = st.session.slices.get_mut(&sid_m2) {
                    sl.artifact_panel_call_id = Some(cid_m2.clone());
                }
            },
        )),
    ];
    if let Some(p) = path_copy {
        more_items.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            more_key,
            "copy_path",
            "Copy file path",
            DropdownMenuItemProps::default().icon(icons::copy(13.0, t.fg_secondary)),
            move |_st, tx| {
                tx.copy(p.clone());
            },
        )));
    }
    hdr = hdr.child(dropdown_menu(s, cx, more_key, more_trig, more_items));

    hdr
}

/// 56×72 preview thumbnail slot matching `ArtifactCard.tsx`'s `Preview`.
fn build_preview_slot(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    card_key: &str,
    art: &ArtifactMeta,
) -> El {
    let inner = if art.kind == "typst" {
        typst_card::typst_thumb(s, cx, &art.id)
            .unwrap_or_else(|| kind_icon("typst", 20.0, t.fg_tertiary))
    } else if art.kind == "svg" {
        if let Some(ref svg) = art.inline_content {
            svg_preview_el(t, &format!("artcard:svgth:{card_key}"), svg, 144)
        } else {
            kind_icon("svg", 20.0, t.fg_tertiary)
        }
    } else if art.is_text_kind() {
        if let Some(ref snippet_src) = art.inline_content {
            let preview_lines: String = snippet_src
                .lines()
                .take(6)
                .map(|l| l.chars().take(18).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            el().padding(4.0).child(
                text(preview_lines)
                    .font(text_px(6.5, 9.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            )
        } else {
            kind_icon(&art.kind, 20.0, t.fg_tertiary)
        }
    } else {
        kind_icon(&art.kind, 20.0, t.fg_tertiary)
    };

    col()
        .key(format!("artcard:prev:{card_key}"))
        .size(56.0, 72.0)
        .center()
        .radius(radius::SM)
        .clip_rounded(radius::SM)
        .border(1.0, t.border_subtle)
        .fill(t.bg_page)
        .child(inner)
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn render_inline_drawer(
    cx: &Cx<State>,
    t: &Tok,
    card_key: &str,
    art: &ArtifactMeta,
    content: &str,
    mode: &str,
) -> El {
    let dark = cx.system_dark();
    let content_hash = hash_str(content);
    let kind = art.kind.as_str();
    let lang_hint = art.lang_hint();
    let memo_id = format!("artcard:drawer:{card_key}");

    rune::memo(
        memo_id,
        (content_hash, content.len(), kind, lang_hint, dark, mode),
        || {
            let kit = theme_kit::kit(cx);
            let inner = if mode == "source" || kind == "text" {
                let fenced = format!("```{lang_hint}\n{content}\n```");
                Markdown::new(fenced).selectable(true).build(&kit)
            } else if kind == "markdown" {
                Markdown::new(content.to_owned()).selectable(true).build(&kit)
            } else if kind == "svg" {
                svg_preview_el(t, &format!("artcard:inlinesvg:{card_key}"), content, 800)
            } else {
                text(content)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_primary)
                    .wrap()
            };

            col()
                .w_full()
                .min_w(0.0)
                .padding(sp(3.0))
                .fill(t.bg_page)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .scroll(ScrollSpec::default())
                .max_h(340.0)
                .child(inner)
        },
    )
}

/// Render a live inline HTML page using `crate::web::web_view` with Page/Source toggle,
/// console error indicator + expandable drawer, Copy, Export, and Open in browser.
///
/// Signature matches `artifact_panel::view_html_page` so panel/tile callers can delegate directly.
pub fn view_html_page(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    title: &str,
    html: &str,
    session_id: &str,
    max_height: f32,
) -> El {
    let cap = if max_height.is_finite() && max_height > 0.0 {
        HtmlCap::Capped(max_height.clamp(HTML_MIN_HEIGHT, HTML_MAX_HEIGHT))
    } else {
        HtmlCap::Uncapped
    };
    view_html_page_with_chrome(s, cx, key, title, html, None, session_id, cap)
}

/// Uncapped inline HTML page renderer for the Artifact Panel / Tile (`Viewer.tsx` parity).
pub fn view_html_page_uncapped(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    title: &str,
    html: &str,
    path: Option<&str>,
    session_id: &str,
) -> El {
    view_html_page_with_chrome(s, cx, key, title, html, path, session_id, HtmlCap::Uncapped)
}

#[allow(clippy::too_many_arguments)]
fn view_html_page_with_chrome(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    title: &str,
    html: &str,
    path: Option<&str>,
    _session_id: &str,
    cap: HtmlCap,
) -> El {
    let t = tok(cx);
    let src_key = format!("html:src:{key}");
    let show_src = s.ui.is_open(&src_key);
    let err_open_key = format!("html:erropen:{key}");
    let err_open = s.ui.is_open(&err_open_key);
    let rev_key = format!("html:rev:{key}");
    let _rev = s.ui.highlighted_index(&rev_key);

    let rt = get_html_runtime(key);
    let sk_page = src_key.clone();
    let sk_src = src_key.clone();
    let html_copy = html.to_owned();
    let html_dl = html.to_owned();
    let html_ext = html.to_owned();
    let path_ext = path.map(str::to_owned);
    let title_ext = title.to_owned();
    let dl_stem: String = title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();

    let mut bar = row()
        .key(format!("html:bar:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(1.5))
        .px(sp(3.0))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::globe(13.0, t.fg_accent))
        .child(
            text(title)
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if rt.loading && !show_src {
        bar = bar.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_3)
                .child(icons::loader_circle(11.0, t.fg_secondary))
                .child(
                    text("Loading")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

    if !rt.errors.is_empty() {
        bar = bar.child(render_console_error_chip(
            cx,
            t,
            &format!("html:errchip:{key}"),
            &err_open_key,
            rt.errors.len(),
            err_open,
        ));
    }

    bar = bar
        .child(
            row()
                .items_center()
                .gap(2.0)
                .padding(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_3)
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Preview".into()),
                        ButtonProps::new(
                            if !show_src {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("html:segp:{key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.close(&sk_page);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Source".into()),
                        ButtonProps::new(
                            if show_src {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("html:segs:{key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.open(&sk_src);
                    }),
                ),
        )
        .child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::external_link(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("html:ext:{key}"))
                    .a11y_label("Open in browser"),
            )
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                open_html_in_browser(path_ext.as_deref(), Some(&html_ext), &title_ext, tx);
            }),
            "Open in browser",
        ))
        .child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::copy(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("html:copy:{key}"))
                    .a11y_label("Copy HTML"),
            )
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                tx.copy(html_copy.clone());
            }),
            "Copy HTML",
        ))
        .child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::download(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("html:dl:{key}"))
                    .a11y_label("Download HTML"),
            )
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                save_bytes_dialog(
                    tx,
                    &format!("{dl_stem}.html"),
                    "HTML document",
                    "html",
                    html_dl.as_bytes().to_vec(),
                );
            }),
            "Export HTML",
        ));

    let body = if show_src {
        render_html_source_view(cx, t, key, html)
    } else {
        render_live_html_frame(s, cx, t, key, key, title, html, cap, &rev_key)
    };

    let mut wrap = col()
        .key(format!("html:wrap:{key}"))
        .w_full()
        .min_w(0.0)
        .fill(t.bg_page)
        .child(bar)
        .child(body);

    if err_open && !rt.errors.is_empty() {
        wrap = wrap.child(render_console_error_drawer(t, key, &rt.errors));
    }

    wrap
}

#[allow(clippy::too_many_arguments)]
fn render_inline_html_card(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    card_key: &str,
    ver_key: &str,
    art: &ArtifactMeta,
    versions: &[ArtifactMeta],
    session_id: &str,
    cap: HtmlCap,
) -> El {
    let instance_key = format!("{card_key}:{}", art.call_id);
    let drawer_mode_key = format!("artcard:mode:{card_key}");
    let copied_key = format!("artcard:copied:{card_key}");
    let more_key = format!("artcard:more:{card_key}");
    let err_open_key = format!("artcard:htmlerr:{instance_key}");
    let rev_key = format!("artcard:htmlrev:{instance_key}");
    let _rev = s.ui.highlighted_index(&rev_key);

    // Default to live preview for HTML cards; only switch to Source when explicitly toggled.
    let mode = s.ui.highlighted(&drawer_mode_key).unwrap_or("preview");
    let show_src = mode == "source";
    let copied = s.ui.is_open(&copied_key);
    let err_open = s.ui.is_open(&err_open_key);

    let html_state = if let Some(ref inline) = art.inline_content {
        HtmlBytesState::Ready(Arc::from(inline.as_str()))
    } else {
        resolve_html_bytes(s, session_id, &art.id, &rev_key)
    };
    let resolved_html: Option<Arc<str>> = match &html_state {
        HtmlBytesState::Ready(h) => Some(Arc::clone(h)),
        _ => None,
    };

    let rt = get_html_runtime(&instance_key);
    let height_key = if art.call_id.is_empty() {
        instance_key.clone()
    } else {
        art.call_id.clone()
    };

    // Build header with exact ArtifactCard chrome (tool name, version switcher, Preview/Source,
    // console error chip, Open in browser, Copy, Export, Open in pane, overflow `⋯` menu).
    let mut hdr = row()
        .key(format!("artcard:hdr:{card_key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(1.5))
        .px(sp(2.5))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::globe(12.0, t.fg_accent))
        .child(
            text(&art.title)
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate()
                .min_w(0.0),
        );

    if versions.len() > 1 {
        let vm_key = format!("artcard:vmenu:{card_key}");
        let trig = button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::chevron_down(11.0, t.fg_secondary),
                text: format!("v{}", art.version),
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{vm_key}:trig"))
                .has_svg(true),
        )
        .press_on_return();
        let entries: Vec<DropdownEntry> = versions
            .iter()
            .rev()
            .map(|v| {
                let vk = ver_key.to_owned();
                let cid = v.call_id.clone();
                let is_cur = v.call_id == art.call_id;
                DropdownEntry::Item(dropdown_menu_item(
                    cx,
                    &vm_key,
                    format!("v{}", v.version),
                    format!("v{} · {}", v.version, format_bytes(v.bytes)),
                    DropdownMenuItemProps::default().icon(if is_cur {
                        icons::check(12.0, t.fg_accent)
                    } else {
                        icons::file(12.0, t.fg_tertiary)
                    }),
                    move |st, _tx| {
                        st.ui.set_highlighted(&vk, cid.clone());
                    },
                ))
            })
            .collect();
        hdr = hdr.child(dropdown_menu(s, cx, &vm_key, trig, entries));
    } else if art.version > 1 {
        hdr = hdr.child(badge(cx, format!("v{}", art.version), BadgeVariant::Secondary));
    }

    hdr = hdr.child(spacer());

    if rt.loading && !show_src && resolved_html.is_some() {
        hdr = hdr.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_3)
                .child(icons::loader_circle(11.0, t.fg_secondary))
                .child(
                    text("Loading")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

    if !rt.errors.is_empty() {
        hdr = hdr.child(render_console_error_chip(
            cx,
            t,
            &format!("artcard:htmlerrbtn:{instance_key}"),
            &err_open_key,
            rt.errors.len(),
            err_open,
        ));
    }

    // Preview / Source segmented toggle (defaults to Preview)
    {
        let mk_prev = drawer_mode_key.clone();
        let mk_src = drawer_mode_key.clone();
        hdr = hdr.child(
            row()
                .key(format!("artcard:seg:{card_key}"))
                .items_center()
                .gap(2.0)
                .padding(2.0)
                .radius(radius::SM)
                .fill(t.bg_layer_3)
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Preview".into()),
                        ButtonProps::new(
                            if !show_src {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("artcard:segp:{card_key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.set_highlighted(&mk_prev, "preview");
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Source".into()),
                        ButtonProps::new(
                            if show_src {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("artcard:segs:{card_key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.set_highlighted(&mk_src, "source");
                    }),
                ),
        );
    }

    // Open in browser button
    {
        let ext_path = art.path.clone();
        let ext_html = resolved_html.clone();
        let ext_name = art.name.clone();
        hdr = hdr.child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::external_link(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("artcard:htmlext:{card_key}"))
                    .a11y_label("Open in browser"),
            )
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                open_html_in_browser(ext_path.as_deref(), ext_html.as_deref(), &ext_name, tx);
            }),
            "Open in browser",
        ));
    }

    // Copy button
    {
        let copy_payload = resolved_html
            .as_deref()
            .map(str::to_owned)
            .or_else(|| art.path.clone())
            .unwrap_or_else(|| art.name.clone());
        let ck = copied_key.clone();
        hdr = hdr.child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(if copied {
                    icons::check(12.0, t.status_success_fg)
                } else {
                    icons::copy(12.0, t.fg_secondary)
                }),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("artcard:copy:{card_key}"))
                    .a11y_label("Copy HTML"),
            )
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                tx.copy(copy_payload.clone());
                st.ui.open(&ck);
            }),
            if copied { "Copied" } else { "Copy" },
        ));
    }

    // Export button
    {
        let dl_name = art.name.clone();
        let dl_ext = {
            let e = art.ext();
            if e.is_empty() { "html".to_owned() } else { e.to_owned() }
        };
        let dl_html = resolved_html.clone();
        let dl_aid = art.id.clone();
        let dl_sid = session_id.to_owned();
        hdr = hdr.child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::download(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("artcard:dl:{card_key}"))
                    .a11y_label("Export HTML"),
            )
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                if let Some(ref text_src) = dl_html {
                    save_bytes_dialog(
                        tx,
                        &dl_name,
                        "HTML document",
                        &dl_ext,
                        text_src.as_bytes().to_vec(),
                    );
                } else {
                    let mut opts = rune::FileDialogOptions::default();
                    opts.title = format!("Export {dl_name}");
                    opts.file_name = Some(dl_name.clone());
                    let aid = dl_aid.clone();
                    let sid = if dl_sid.is_empty() {
                        None
                    } else {
                        Some(dl_sid.clone())
                    };
                    tx.save_file::<State>(opts, move |st2, res, _tx2| {
                        if let Ok(Some(dest)) = res {
                            st2.rpc.fire::<methods::ExportArtifact>((
                                aid.clone(),
                                dest.to_string_lossy().into_owned(),
                                sid.clone(),
                            ));
                        }
                    });
                }
            }),
            "Export…",
        ));
    }

    // Open in pane button
    {
        let sid_pane = session_id.to_owned();
        let cid_pane = art.call_id.clone();
        let ttl_pane = art.title.clone();
        hdr = hdr.child(tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::panel_right(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("artcard:pane:{card_key}"))
                    .a11y_label("Open in pane"),
            )
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                show_artifact(st, &sid_pane, &cid_pane, &ttl_pane, tx);
            }),
            "Open in pane",
        ));
    }

    // Overflow `⋯` menu
    {
        let sid_m1 = session_id.to_owned();
        let cid_m1 = art.call_id.clone();
        let ttl_m1 = art.title.clone();
        let sid_m2 = session_id.to_owned();
        let cid_m2 = art.call_id.clone();
        let ext_path = art.path.clone();
        let ext_html = resolved_html.clone();
        let ext_name = art.name.clone();
        let path_copy = art.path.clone().or_else(|| art.origin.clone());

        let more_trig = button_with(
            cx,
            ButtonContent::Icon(icons::more_horizontal(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{more_key}:trig"))
                .a11y_label("More artifact actions"),
        )
        .press_on_return();

        let mut more_items = vec![
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &more_key,
                "open_pane",
                "Open in pane",
                DropdownMenuItemProps::default().icon(icons::panel_right(13.0, t.fg_secondary)),
                move |st, tx| {
                    show_artifact(st, &sid_m1, &cid_m1, &ttl_m1, tx);
                },
            )),
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &more_key,
                "open_sheet",
                "Open in side panel",
                DropdownMenuItemProps::default().icon(icons::eye(13.0, t.fg_secondary)),
                move |st, _tx| {
                    if let Some(sl) = st.session.slices.get_mut(&sid_m2) {
                        sl.artifact_panel_call_id = Some(cid_m2.clone());
                    }
                },
            )),
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &more_key,
                "open_browser",
                "Open in browser",
                DropdownMenuItemProps::default().icon(icons::external_link(13.0, t.fg_secondary)),
                move |_st, tx| {
                    open_html_in_browser(ext_path.as_deref(), ext_html.as_deref(), &ext_name, tx);
                },
            )),
        ];
        if let Some(p) = path_copy {
            more_items.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &more_key,
                "copy_path",
                "Copy file path",
                DropdownMenuItemProps::default().icon(icons::copy(13.0, t.fg_secondary)),
                move |_st, tx| {
                    tx.copy(p.clone());
                },
            )));
        }
        hdr = hdr.child(dropdown_menu(s, cx, &more_key, more_trig, more_items));
    }

    // Body: Loading / Error / Source / Live WebView
    let body = match &html_state {
        HtmlBytesState::Loading => {
            let reserve = frame_height(recall_html_height(&height_key), cap);
            col()
                .key(format!("artcard:htmlload:{instance_key}"))
                .w_full()
                .h(reserve)
                .center()
                .gap(sp(2.0))
                .fill(t.bg_page)
                .child(icons::loader_circle(18.0, t.fg_tertiary))
                .child(
                    text(format!("Loading {}…", art.title))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
        }
        HtmlBytesState::Error(msg) => {
            let retry_sid = session_id.to_owned();
            let retry_aid = art.id.clone();
            let retry_rev = rev_key.clone();
            col()
                .key(format!("artcard:htmlfail:{instance_key}"))
                .w_full()
                .min_h(HTML_MIN_HEIGHT)
                .center()
                .padding(sp(4.0))
                .gap(sp(2.0))
                .fill(t.bg_page)
                .child(icons::alert_triangle(18.0, t.fg_tertiary))
                .child(
                    text(format!("Unable to load {}", art.title))
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    text(msg)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Retry".into()),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("artcard:htmlretry:{instance_key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        clear_html_bytes_cache(&retry_sid, &retry_aid);
                        let rev = st.ui.highlighted_index(&retry_rev);
                        st.ui.set_highlighted_index(&retry_rev, rev.wrapping_add(1));
                    }),
                )
        }
        HtmlBytesState::Ready(html) => {
            if show_src {
                render_html_source_view(cx, t, &instance_key, html)
            } else {
                render_live_html_frame(
                    s,
                    cx,
                    t,
                    &instance_key,
                    &height_key,
                    &art.title,
                    html,
                    cap,
                    &rev_key,
                )
            }
        }
    };

    let mut card = col()
        .key(format!("artcard:html:{card_key}"))
        .w_full()
        .min_w(0.0)
        .my(sp(2.0))
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.border_default)
        .fill(t.bg_layer_1)
        .child(hdr)
        .child(body);

    if err_open && !rt.errors.is_empty() {
        card = card.child(render_console_error_drawer(t, &instance_key, &rt.errors));
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn render_live_html_frame(
    _s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    instance_key: &str,
    height_key: &str,
    title: &str,
    html: &str,
    cap: HtmlCap,
    rev_key: &str,
) -> El {
    if html.trim().is_empty() {
        return col()
            .key(format!("html:empty:{instance_key}"))
            .w_full()
            .min_h(HTML_MIN_HEIGHT)
            .center()
            .padding(sp(4.0))
            .fill(t.bg_page)
            .child(
                text(format!("Unable to load {title}"))
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    let web_key = format!("html:{instance_key}");
    let spec = WebSpec {
        key: web_key.clone(),
        source: WebSource::Html {
            html: html.to_owned(),
            base_url: None,
        },
        height: WebHeight::Content {
            min: HTML_MIN_HEIGHT,
            max: cap.max_height(),
        },
        themed: true,
        sandbox: WebSandbox::Artifact,
        transparent: true,
    };

    let hk = height_key.to_owned();
    let ik = instance_key.to_owned();
    let rk = rev_key.to_owned();
    let post_key = web_key.clone();

    let view = web_view(&spec, cx, move |st: &mut State, ev: WebEvent, tx: &mut Tx| {
        let mut changed = false;
        match ev {
            WebEvent::ContentHeight(h) => {
                if store_html_height(&hk, h) {
                    changed = true;
                }
            }
            WebEvent::Loading(loading) => {
                if set_html_loading(&ik, loading) {
                    changed = true;
                }
            }
            WebEvent::Console { level, text: msg } => {
                if push_html_error(&ik, &level, &msg) {
                    changed = true;
                }
            }
            WebEvent::LinkClicked(url) => {
                if is_http_url(&url) {
                    let _ = tx.open_url(&url);
                }
            }
            WebEvent::Message(msg) => {
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                if method == "theuth/notifications/console" {
                    let params = msg.get("params");
                    let level = params
                        .and_then(|p| p.get("level"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let text_msg = params
                        .and_then(|p| p.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if push_html_error(&ik, level, text_msg) {
                        changed = true;
                    }
                } else if method == "ui/open-link" {
                    let id = msg.get("id").cloned();
                    let url = msg
                        .get("params")
                        .and_then(|p| p.get("url"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let reply = if is_http_url(url) {
                        let _ = tx.open_url(url);
                        json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32602, "message": "Only http(s) links are allowed" }
                        })
                    };
                    if msg.get("id").is_some() {
                        web_post(&post_key, &reply);
                    }
                }
            }
            WebEvent::TitleChanged(_) | WebEvent::UrlChanged(_) => {}
        }
        if changed {
            let rev = st.ui.highlighted_index(&rk);
            st.ui.set_highlighted_index(&rk, rev.wrapping_add(1));
        }
    });

    let mut host = col()
        .key(format!("html:frame:{instance_key}"))
        .w_full()
        .min_w(0.0)
        .min_h(HTML_MIN_HEIGHT)
        .fill(t.bg_page)
        .child(view);

    if let Some(max_h) = cap.max_height() {
        host = host.max_h(max_h);
    }

    host
}

fn render_html_source_view(cx: &Cx<State>, t: &Tok, key: &str, html: &str) -> El {
    let kit = theme_kit::kit(cx);
    let fenced = format!("```html\n{html}\n```");
    col()
        .key(format!("html:srcview:{key}"))
        .w_full()
        .min_w(0.0)
        .padding(sp(3.0))
        .fill(t.bg_page)
        .scroll(ScrollSpec::default())
        .max_h(420.0)
        .child(Markdown::new(fenced).selectable(true).build(&kit))
}

fn render_console_error_chip(
    _cx: &Cx<State>,
    t: &Tok,
    btn_key: &str,
    err_open_key: &str,
    count: usize,
    open: bool,
) -> El {
    let ek = err_open_key.to_owned();
    let label = format!(
        "{count} {}",
        if count == 1 { "error" } else { "errors" }
    );
    tooltip(
        el().key(btn_key)
            .role("button")
            .label(if open {
                "Hide page console errors"
            } else {
                "Show page console errors"
            })
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .px(sp(2.0))
            .py(2.0)
            .radius(radius::SM)
            .fill(t.status_danger_bg)
            .border(1.0, t.status_danger_border)
            .hover_fill(t.status_danger_bg)
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.ui.toggle(&ek);
            })
            .child(
                row()
                    .items_center()
                    .gap(4.0)
                    .child(icons::alert_triangle(11.0, t.status_danger_fg))
                    .child(
                        text(label)
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.status_danger_fg),
                    ),
            ),
        if open {
            "Hide page errors"
        } else {
            "Show page errors"
        },
    )
}

fn render_console_error_drawer(t: &Tok, key: &str, errors: &[String]) -> El {
    let mut list = col()
        .key(format!("html:errdrawer:{key}"))
        .w_full()
        .min_w(0.0)
        .padding(sp(2.5))
        .gap(sp(1.0))
        .fill(t.status_danger_bg)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.status_danger_border)
        .scroll(ScrollSpec::default())
        .max_h(224.0);

    for (i, err) in errors.iter().enumerate() {
        list = list.child(
            text(err)
                .key(format!("html:errline:{key}:{i}"))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.status_danger_fg)
                .w_full()
                .wrap()
                .selectable(true),
        );
    }

    list
}

fn render_running_card(t: &Tok, card_key: &str, art: &ArtifactMeta) -> El {
    let verb = if art.kind == "typst" {
        "Compiling"
    } else {
        "Creating"
    };
    col()
        .key(format!("artcard:run:{card_key}"))
        .w_full()
        .min_w(0.0)
        .my(sp(1.5))
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(sp(2.0))
                .px(sp(3.0))
                .py(sp(2.5))
                .child(icons::loader_circle(14.0, t.fg_accent))
                .child(
                    text(format!("{verb} {}…", art.title))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(spacer())
                .child(
                    text(&art.tool_name)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        )
        .child(
            el().w_full()
                .h(2.0)
                .fill(t.fg_accent.alpha(0.35)),
        )
}

fn render_error_card(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    card_key: &str,
    art: &ArtifactMeta,
) -> El {
    let err_key = format!("artcard:errdet:{card_key}");
    let open = s.ui.is_open(&err_key);
    let ek = err_key.clone();
    let msg = art
        .error_text
        .as_deref()
        .unwrap_or("Artifact tool failed");

    let mut card = col()
        .key(format!("artcard:err:{card_key}"))
        .w_full()
        .min_w(0.0)
        .my(sp(1.5))
        .items_start()
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.status_danger_border)
        .fill(t.bg_layer_1)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(sp(2.0))
                .px(sp(3.0))
                .py(sp(2.0))
                .fill(t.status_danger_bg)
                .child(icons::alert_triangle(14.0, t.status_danger_fg))
                .child(
                    text(format!("{} failed", art.title))
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.status_danger_fg)
                        .truncate(),
                )
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(if open { "Hide".into() } else { "Details".into() }),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("artcard:errbtn:{card_key}")),
                    )
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.ui.toggle(&ek);
                    }),
                ),
        );

    if open {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(sp(3.0))
                .child(
                    text(msg)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        );
    }

    card
}
