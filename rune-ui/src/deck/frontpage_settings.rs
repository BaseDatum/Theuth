//! Front Page settings panel & modal (`components/decks/FrontPageSettingsPanel.tsx`).
//!
//! Owned by lane `deck-view`.

use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Cx, El, FileDialogOptions, GridTrack, InputMode, ScrollSpec, Side,
    TextEdit, Tx, col, el, row, spacer, text,
};

use crate::app::State;
use crate::deck::deck_view::{new_request_id, push_toast_info};
use crate::deck::interval_picker;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogProps, DropdownEntry,
    DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps, InputProps, SwitchProps,
    SwitchSize, TextareaProps, button_with as ui_button_with, dialog_with, dropdown_menu_item,
    dropdown_menu_with, input_with, switch_with, textarea_with, tooltip,
};
use crate::wire::methods;
use crate::wire::types::RuntimeSummaryState;

fn button_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    content: impl Into<ButtonContent>,
    props: ButtonProps,
) -> El {
    ui_button_with(cx, content, props.key(key))
}

fn btn_icon_label(icon: El, label: impl Into<String>) -> ButtonContent {
    ButtonContent::IconText {
        icon,
        text: label.into(),
    }
}

const DEFAULT_VISIBLE_FEEDS: usize = 10;

#[derive(Clone, Debug, Default)]
pub struct FrontPageFeed {
    pub id: String,
    pub url: String,
    pub title: String,
    pub muted: bool,
    pub weight: String, // "less" | "normal" | "more"
    pub status: String, // "ok" | "not_modified" | "rate_limited" | "retrying" | "dead" | ...
    pub summary_only: bool,
    pub items_24h: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct FrontPageModelOption {
    pub id: String,
    pub label: String,
    pub input_per_m: Option<f64>,
    pub output_per_m: Option<f64>,
    pub est_edition_usd: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct FrontPageLimits {
    pub min_gap_mins: u32,
    pub window_hours: u32,
    pub max_usd_per_edition: f64,
    pub max_usd_per_day: f64,
    pub max_editions_per_day: u32,
}

#[derive(Clone, Debug, Default)]
pub struct FrontPageSpendToday {
    pub usd: f64,
    pub editions: u32,
}

#[derive(Clone, Debug, Default)]
pub struct FrontPageConfig {
    pub feeds: Vec<FrontPageFeed>,
    pub brief: String,
    pub model: String,
    pub available_models: Vec<FrontPageModelOption>,
    pub limits: FrontPageLimits,
    pub spend_today: FrontPageSpendToday,
}

/// Extract Front Page configuration from a Deck's live frame or last snapshot JSON payload
/// (mirrors `extractFrontPageConfig` in `FrontPageSettingsPanel.tsx`).
pub fn extract_frontpage_config(data: Option<&serde_json::Value>) -> Option<FrontPageConfig> {
    let root = data?.as_object()?;
    let fp = root
        .get("frontpage")
        .or_else(|| root.get("config"))
        .and_then(|v| v.as_object())
        .or_else(|| {
            if root.contains_key("feeds") && (root.contains_key("edition") || root.contains_key("brief") || root.contains_key("limits")) {
                Some(root)
            } else {
                None
            }
        })?;

    let mut feeds = Vec::new();
    if let Some(arr) = fp.get("feeds").and_then(|v| v.as_array()) {
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let url = obj
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let id = obj
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("feed-{idx}"));
            let title = obj
                .get("title")
                .or_else(|| obj.get("name"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| compact_url_host(&url));
            let muted = obj.get("muted").and_then(|v| v.as_bool()).unwrap_or(false);
            let weight = obj
                .get("weight")
                .and_then(|v| v.as_str())
                .unwrap_or("normal")
                .to_lowercase();
            let status = obj
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("ok")
                .to_string();
            let summary_only = obj
                .get("summary_only")
                .or_else(|| obj.get("summaryOnly"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let items_24h = obj
                .get("items_24h")
                .or_else(|| obj.get("items24h"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let last_error = obj
                .get("last_error")
                .or_else(|| obj.get("lastError"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            feeds.push(FrontPageFeed {
                id,
                url,
                title,
                muted,
                weight,
                status,
                summary_only,
                items_24h,
                last_error,
            });
        }
    }

    let brief = fp
        .get("brief")
        .or_else(|| fp.get("editorial_brief"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let model = fp
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let mut available_models = Vec::new();
    if let Some(arr) = fp
        .get("available_models")
        .or_else(|| fp.get("models"))
        .and_then(|v| v.as_array())
    {
        for item in arr {
            if let Some(s) = item.as_str() {
                available_models.push(FrontPageModelOption {
                    id: s.to_string(),
                    label: s.to_string(),
                    input_per_m: None,
                    output_per_m: None,
                    est_edition_usd: None,
                });
            } else if let Some(obj) = item.as_object() {
                let id = obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if id.is_empty() {
                    continue;
                }
                let label = obj
                    .get("label")
                    .or_else(|| obj.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&id)
                    .to_string();
                available_models.push(FrontPageModelOption {
                    id,
                    label,
                    input_per_m: obj.get("input_per_m").and_then(|v| v.as_f64()),
                    output_per_m: obj.get("output_per_m").and_then(|v| v.as_f64()),
                    est_edition_usd: obj.get("est_edition_usd").and_then(|v| v.as_f64()),
                });
            }
        }
    }

    let lim = fp.get("limits").and_then(|v| v.as_object());
    let limits = FrontPageLimits {
        min_gap_mins: lim
            .and_then(|o| o.get("min_gap_mins").or_else(|| o.get("minGapMins")))
            .and_then(|v| v.as_u64())
            .unwrap_or(60) as u32,
        window_hours: lim
            .and_then(|o| o.get("window_hours").or_else(|| o.get("windowHours")))
            .and_then(|v| v.as_u64())
            .unwrap_or(24) as u32,
        max_usd_per_edition: lim
            .and_then(|o| {
                o.get("max_usd_per_edition")
                    .or_else(|| o.get("maxUsdPerEdition"))
            })
            .and_then(|v| v.as_f64())
            .unwrap_or(0.25),
        max_usd_per_day: lim
            .and_then(|o| o.get("max_usd_per_day").or_else(|| o.get("maxUsdPerDay")))
            .and_then(|v| v.as_f64())
            .unwrap_or(1.50),
        max_editions_per_day: lim
            .and_then(|o| {
                o.get("max_editions_per_day")
                    .or_else(|| o.get("maxEditionsPerDay"))
            })
            .and_then(|v| v.as_u64())
            .unwrap_or(6) as u32,
    };

    let spend = fp
        .get("spend_today")
        .or_else(|| fp.get("spendToday"))
        .and_then(|v| v.as_object());
    let spend_today = FrontPageSpendToday {
        usd: spend
            .and_then(|o| o.get("usd"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
        editions: spend
            .and_then(|o| o.get("editions"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32,
    };

    Some(FrontPageConfig {
        feeds,
        brief,
        model,
        available_models,
        limits,
        spend_today,
    })
}

/// Seed settings draft inputs when opening FrontPageSettingsPanel for `deck_id`.
pub fn seed_for_deck(s: &mut State, deck_id: &str, cfg: &FrontPageConfig) {
    s.deck.view.fp_loaded_deck_id = Some(deck_id.to_string());
    s.deck.view.fp_brief_draft = TextEdit::new(cfg.brief.clone());
    s.deck.view.fp_brief_dirty = false;
    s.deck.view.fp_min_gap_draft = TextEdit::new(cfg.limits.min_gap_mins.to_string());
    s.deck.view.fp_max_per_edition_draft =
        TextEdit::new(format!("{:.2}", cfg.limits.max_usd_per_edition));
    s.deck.view.fp_max_per_day_draft =
        TextEdit::new(format!("{:.2}", cfg.limits.max_usd_per_day));
    s.deck.view.fp_max_editions_per_day_draft =
        TextEdit::new(cfg.limits.max_editions_per_day.to_string());
    s.deck.view.fp_limits_dirty = false;
    s.deck.view.fp_error = None;
}

fn compact_url_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let without_www = without_scheme
        .strip_prefix("www.")
        .unwrap_or(without_scheme);
    if without_www.len() > 42 {
        format!("{}…", &without_www[..41])
    } else {
        without_www.to_string()
    }
}

fn estimate_edition_cost_usd(m: &FrontPageModelOption) -> Option<f64> {
    if let Some(est) = m.est_edition_usd {
        return Some(est);
    }
    let (inp, out) = (m.input_per_m?, m.output_per_m?);
    // ~25k input tokens + ~4k output tokens per edition (matches FrontPageSettingsPanel.tsx)
    Some((25_000.0 / 1_000_000.0) * inp + (4_000.0 / 1_000_000.0) * out)
}

fn format_est_cost(usd: f64) -> String {
    if usd < 0.01 {
        format!("~${:.3}/ed", usd)
    } else {
        format!("~${:.2}/ed", usd)
    }
}

/// Build an OPML 2.0 XML document from the active feeds list.
pub fn build_opml_xml(title: &str, feeds: &[FrontPageFeed]) -> String {
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<opml version=\"2.0\">\n  <head>\n    <title>");
    xml.push_str(&esc(title));
    xml.push_str("</title>\n  </head>\n  <body>\n");
    for f in feeds {
        xml.push_str("    <outline type=\"rss\" text=\"");
        xml.push_str(&esc(&f.title));
        xml.push_str("\" title=\"");
        xml.push_str(&esc(&f.title));
        xml.push_str("\" xmlUrl=\"");
        xml.push_str(&esc(&f.url));
        xml.push_str("\" />\n");
    }
    xml.push_str("  </body>\n</opml>\n");
    xml
}

/// Parse feed `(url, title)` pairs out of an OPML XML string.
fn parse_opml_feeds(xml: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let lower = xml.to_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<outline") {
        let start = pos + rel;
        let Some(end_rel) = xml[start..].find('>') else {
            break;
        };
        let tag = &xml[start..start + end_rel + 1];
        if let Some(url) = extract_xml_attr(tag, "xmlUrl")
            .or_else(|| extract_xml_attr(tag, "xmlurl"))
        {
            let title = extract_xml_attr(tag, "title")
                .or_else(|| extract_xml_attr(tag, "text"))
                .filter(|t| !t.trim().is_empty());
            if !url.trim().is_empty() {
                out.push((url.trim().to_string(), title));
            }
        }
        pos = start + end_rel + 1;
    }
    out
}

fn extract_xml_attr(tag: &str, name: &str) -> Option<String> {
    let pattern = format!("{name}=");
    let idx = tag.find(&pattern)?;
    let rest = &tag[idx + pattern.len()..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &rest[1..];
    let end = inner.find(quote)?;
    Some(
        inner[..end]
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'"),
    )
}

fn send_fp_interact(
    s: &mut State,
    deck_id: String,
    action: &str,
    args: serde_json::Value,
    on_done: impl FnOnce(&mut State, Result<crate::wire::types::InteractResponse, String>, &mut Tx)
        + Send
        + 'static,
) {
    let req_id = new_request_id();
    s.rpc.call::<methods::DeckInteract>(
        (deck_id, action.to_string(), args, req_id, None, Some(30_000)),
        move |st, res, tx| match res {
            Ok(resp) => on_done(st, Ok(resp), tx),
            Err(err) => on_done(st, Err(err.to_string()), tx),
        },
    );
}

fn feed_status_badge(cx: &Cx<State>, feed: &FrontPageFeed) -> El {
    let t = tok(cx);
    let (label, fg, bg, icon_el): (&str, Color, Color, Option<El>) =
        match feed.status.to_lowercase().as_str() {
            "ok" if feed.summary_only => (
                "ok · summary only",
                t.fg_secondary,
                t.bg_layer_2,
                Some(icons::lock(10.0, t.fg_tertiary)),
            ),
            "ok" => ("ok", t.status_success_fg, t.status_success_fg.alpha(0.12), None),
            "not_modified" | "304" => ("not modified", t.fg_tertiary, t.bg_layer_2, None),
            "rate_limited" | "429" => ("rate limited", t.share_amber, t.share_amber.alpha(0.12), None),
            "retrying" => ("retrying", t.share_amber, t.share_amber.alpha(0.12), None),
            "dead" | "error" => ("dead", t.status_danger_fg, t.status_danger_fg.alpha(0.12), None),
            _ => ("ok", t.fg_secondary, t.bg_layer_2, None),
        };

    let mut pill = row()
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(1.5)
        .radius(radius::FULL)
        .fill(bg);
    if let Some(ic) = icon_el {
        pill = pill.child(ic);
    }
    pill = pill.child(
        text(label)
            .font(text_px(10.0, 13.0, weight::MEDIUM))
            .color(fg),
    );

    if let Some(ref err) = feed.last_error {
        tooltip(pill, err.clone())
    } else {
        pill
    }
}

/// Renders the full FrontPageSettingsPanel body (used both inline in `DeckView` and inside a modal
/// from `/frontpage`).
pub fn view_inline(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    cfg: &FrontPageConfig,
    read_only: bool,
    on_close: Rc<dyn Fn(&mut State, &mut Tx)>,
) -> El {
    let t = tok(cx);
    let win_w = cx.window_size().0;
    let wide = win_w >= 860.0;

    let total_feeds = cfg.feeds.len();
    let muted_feeds = cfg.feeds.iter().filter(|f| f.muted).count();
    let dead_feeds = cfg
        .feeds
        .iter()
        .filter(|f| matches!(f.status.to_lowercase().as_str(), "dead" | "error"))
        .count();

    let summary_text = {
        let mut parts = vec![format!(
            "{total_feeds} {}",
            if total_feeds == 1 { "feed" } else { "feeds" }
        )];
        if muted_feeds > 0 {
            parts.push(format!("{muted_feeds} muted"));
        }
        if dead_feeds > 0 {
            parts.push(format!("{dead_feeds} dead"));
        }
        parts.join(" · ")
    };

    let entry = s.deck.open.get(deck_id);
    let runtime_summary = entry
        .and_then(|e| e.detail.as_ref())
        .map(|d| &d.runtime_summary);
    let active_rev = entry
        .and_then(|e| e.detail.as_ref())
        .and_then(|d| d.active_script.as_ref())
        .map(|sc| sc.rev);
    let deck_title = entry
        .and_then(|e| e.detail.as_ref())
        .map(|d| d.doc.title.clone())
        .unwrap_or_else(|| "Front page".to_string());

    // Header
    let on_close_btn = Rc::clone(&on_close);
    let mut header = row()
        .key(format!("deck/fp-settings/header/{deck_id}"))
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .px(16.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::settings_2(15.0, t.fg_primary))
        .child(
            text("Front page settings")
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(
            text(summary_text)
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2),
        );

    if read_only {
        header = header.child(
            text("Read-only viewer")
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.share_amber)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.12))
                .border(1.0, t.share_amber.alpha(0.30)),
        );
    }

    header = header.child(spacer()).child(
        button_with(
            cx,
            format!("deck/fp-settings/close/{deck_id}"),
            btn_icon_label(icons::x(12.0, t.fg_secondary), "Close"),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
        )
        .on_press(move |st: &mut State, tx: &mut Tx| {
            on_close_btn(st, tx);
        }),
    );

    // Left column: Feeds
    let mut feeds_col = col()
        .key(format!("deck/fp-settings/feeds-col/{deck_id}"))
        .w_full()
        .min_w(0.0)
        .gap(10.0);

    feeds_col = feeds_col.child(
        col()
            .w_full()
            .gap(3.0)
            .child(
                text("Feeds")
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(
                text("Subscribe to RSS, Atom, or JSON feeds. Muted feeds stay subscribed without entering editions.")
                    .font(text_px(11.5, 16.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            ),
    );

    // Add feed form
    let adding = s.deck.view.fp_adding_feed;
    let did_add_sub = deck_id.to_string();
    let did_add_btn = deck_id.to_string();
    let add_feed_input = input_with(
        cx,
        format!("deck/fp-settings/add-url/{deck_id}"),
        &s.deck.view.fp_new_feed_url,
        InputProps::default()
            .placeholder("https://example.com/feed.xml")
            .disabled(read_only || adding)
            .a11y_label("Feed URL"),
    )
    .h(30.0)
    .grow(1.0)
    .on_edit(|st: &mut State| &mut st.deck.view.fp_new_feed_url)
    .on_submit(move |st: &mut State, _tx: &mut Tx| {
        let url = st.deck.view.fp_new_feed_url.text.trim().to_string();
        if url.is_empty() || st.deck.view.fp_adding_feed {
            return;
        }
        st.deck.view.fp_adding_feed = true;
        st.deck.view.fp_error = None;
        send_fp_interact(
            st,
            did_add_sub.clone(),
            "add_feed",
            serde_json::json!({ "url": url }),
            |st2, res, _tx2| {
                st2.deck.view.fp_adding_feed = false;
                match res {
                    Ok(_) => {
                        st2.deck.view.fp_new_feed_url = TextEdit::new("");
                    }
                    Err(e) => st2.deck.view.fp_error = Some(e),
                }
            },
        );
    });

    let add_feed_btn = button_with(
        cx,
        format!("deck/fp-settings/add-btn/{deck_id}"),
        btn_icon_label(
            icons::plus(12.0, t.primary_foreground),
            if adding { "Adding…" } else { "Add feed" },
        ),
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs).disabled(read_only || adding),
    )
    .h(30.0)
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        let url = st.deck.view.fp_new_feed_url.text.trim().to_string();
        if url.is_empty() || st.deck.view.fp_adding_feed {
            return;
        }
        st.deck.view.fp_adding_feed = true;
        st.deck.view.fp_error = None;
        send_fp_interact(
            st,
            did_add_btn.clone(),
            "add_feed",
            serde_json::json!({ "url": url }),
            |st2, res, _tx2| {
                st2.deck.view.fp_adding_feed = false;
                match res {
                    Ok(_) => {
                        st2.deck.view.fp_new_feed_url = TextEdit::new("");
                    }
                    Err(e) => st2.deck.view.fp_error = Some(e),
                }
            },
        );
    });

    // OPML import / export row
    let importing = s.deck.view.fp_importing_opml;
    let did_opml = deck_id.to_string();
    let import_btn = button_with(
        cx,
        format!("deck/fp-settings/opml-import/{deck_id}"),
        btn_icon_label(
            icons::arrow_up_to_line(12.0, t.fg_secondary),
            if importing { "Importing…" } else { "Import OPML…" },
        ),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(read_only || importing),
    )
    .on_press(move |st: &mut State, tx: &mut Tx| {
        let mut opts = FileDialogOptions::default();
        opts.title = "Import OPML feed list".to_string();
        opts.filters = vec![("OPML".to_owned(), vec!["opml".to_owned(), "xml".to_owned()])];
        let did_cb = did_opml.clone();
        tx.open_files::<State>(opts, move |st2, res, tx2| {
            let paths = match res {
                Ok(Some(ps)) if !ps.is_empty() => ps,
                Ok(_) => return,
                Err(err) => {
                    st2.deck.view.fp_error = Some(format!("OPML import cancelled: {err:?}"));
                    return;
                }
            };
            let path = &paths[0];
            match std::fs::read_to_string(path) {
                Ok(xml) => {
                    let parsed = parse_opml_feeds(&xml);
                    if parsed.is_empty() {
                        st2.deck.view.fp_error =
                            Some("No RSS/Atom feed outlines found in that OPML file.".to_string());
                        return;
                    }
                    let count = parsed.len();
                    let payload_feeds: Vec<serde_json::Value> = parsed
                        .into_iter()
                        .map(|(url, title)| {
                            serde_json::json!({
                                "url": url,
                                "title": title,
                            })
                        })
                        .collect();
                    st2.deck.view.fp_importing_opml = true;
                    st2.deck.view.fp_error = None;
                    // Also forward XML to sibling frontpage_opml hook if deck is standalone
                    if did_cb == "frontpage" {
                        crate::deck::frontpage_opml::import_opml(st2, &xml, tx2);
                        st2.deck.view.fp_importing_opml = false;
                        st2.deck.view.fp_last_import_summary =
                            Some(format!("Imported {count} feeds from OPML."));
                    } else {
                        send_fp_interact(
                            st2,
                            did_cb.clone(),
                            "import_opml",
                            serde_json::json!({ "feeds": payload_feeds, "xml": xml }),
                            move |st3, res2, _tx3| {
                                st3.deck.view.fp_importing_opml = false;
                                match res2 {
                                    Ok(_) => {
                                        st3.deck.view.fp_last_import_summary =
                                            Some(format!("Imported {count} feeds from OPML."));
                                    }
                                    Err(e) => st3.deck.view.fp_error = Some(e),
                                }
                            },
                        );
                    }
                }
                Err(err) => {
                    st2.deck.view.fp_error = Some(format!("Could not read OPML file: {err}"));
                }
            }
        });
        let _ = st;
    });

    let feeds_for_export = cfg.feeds.clone();
    let title_for_export = deck_title.clone();
    let export_btn = button_with(
        cx,
        format!("deck/fp-settings/opml-export/{deck_id}"),
        btn_icon_label(icons::download(12.0, t.fg_secondary), "Export OPML"),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .disabled(cfg.feeds.is_empty()),
    )
    .on_press(move |_st: &mut State, tx: &mut Tx| {
        let xml = build_opml_xml(&title_for_export, &feeds_for_export);
        let mut opts = FileDialogOptions::default();
        opts.title = "Export OPML feeds".to_string();
        opts.file_name = Some("frontpage-feeds.opml".to_string());
        opts.filters = vec![("OPML".to_owned(), vec!["opml".to_owned(), "xml".to_owned()])];
        tx.save_file::<State>(opts, move |st2, res, _tx2| match res {
            Ok(Some(path)) => match std::fs::write(&path, xml.as_bytes()) {
                Ok(()) => push_toast_info(st2, "Exported OPML feeds"),
                Err(e) => st2.deck.view.fp_error = Some(format!("Export failed: {e}")),
            },
            Ok(None) => {}
            Err(e) => st2.deck.view.fp_error = Some(format!("Save dialog error: {e:?}")),
        });
    });

    feeds_col = feeds_col
        .child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(add_feed_input)
                .child(add_feed_btn),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(import_btn)
                .child(export_btn),
        );

    if let Some(ref msg) = s.deck.view.fp_last_import_summary {
        feeds_col = feeds_col.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .px(10.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.status_success_fg.alpha(0.10))
                .border(1.0, t.status_success_fg.alpha(0.28))
                .child(
                    text(msg.clone())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_success_fg),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/fp-settings/import-dismiss/{deck_id}"),
                        ButtonContent::Icon(icons::x(11.0, t.status_success_fg)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                    )
                    .on_press(|st: &mut State, _tx: &mut Tx| {
                        st.deck.view.fp_last_import_summary = None;
                    }),
                ),
        );
    }

    // Feeds list / table
    if cfg.feeds.is_empty() {
        feeds_col = feeds_col.child(
            col()
                .w_full()
                .items_center()
                .justify_center()
                .gap(6.0)
                .py(28.0)
                .px(16.0)
                .radius(radius::MD)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(icons::rss(18.0, t.fg_tertiary))
                .child(
                    text("No feeds subscribed yet")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .child(
                    text("Add a feed URL above or import an OPML file to start building editions.")
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    } else {
        let show_all = s.deck.view.fp_show_all_feeds;
        let visible_count = if show_all {
            cfg.feeds.len()
        } else {
            cfg.feeds.len().min(DEFAULT_VISIBLE_FEEDS)
        };
        let mut table = col()
            .w_full()
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle);

        // Table header
        table = table.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(6.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text("Source")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text("24 h")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .w(34.0),
                )
                .child(
                    text("Weight")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .w(126.0),
                )
                .child(
                    text("On")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .w(32.0),
                )
                .child(el().w(24.0)),
        );

        for (i, feed) in cfg.feeds.iter().take(visible_count).enumerate() {
            let feed_busy = s.deck.view.fp_busy_feed_id.as_deref() == Some(feed.id.as_str());
            let row_disabled = read_only || feed_busy;
            let host_str = compact_url_host(&feed.url);

            // Weight segmented control: Less | Normal | More
            let mut weight_seg = row()
                .items_center()
                .radius(radius::SM)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .padding(1.5)
                .w(126.0);
            for &(wval, wlabel) in &[("less", "Less"), ("normal", "Norm"), ("more", "More")] {
                let active = feed.weight == wval;
                let did_w = deck_id.to_string();
                let fid_w = feed.id.clone();
                let w_owned = wval.to_string();
                weight_seg = weight_seg.child(
                    row()
                        .key(format!("deck/fp-w/{deck_id}/{}/{wval}", feed.id))
                        .grow(1.0)
                        .h(20.0)
                        .items_center()
                        .justify_center()
                        .radius(4.0)
                        .fill(if active { t.bg_page } else { Color::TRANSPARENT })
                        .cursor(if row_disabled {
                            Cursor::NotAllowed
                        } else {
                            Cursor::Pointer
                        })
                        .focusable(true)
                        .press_on_return()
                        .child(
                            text(wlabel)
                                .font(text_px(10.0, 12.0, weight::MEDIUM))
                                .color(if active {
                                    t.fg_primary
                                } else {
                                    t.fg_tertiary
                                }),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            if row_disabled {
                                return;
                            }
                            st.deck.view.fp_busy_feed_id = Some(fid_w.clone());
                            send_fp_interact(
                                st,
                                did_w.clone(),
                                "set_feed",
                                serde_json::json!({ "id": fid_w, "weight": w_owned }),
                                |st2, res, _tx2| {
                                    st2.deck.view.fp_busy_feed_id = None;
                                    if let Err(e) = res {
                                        st2.deck.view.fp_error = Some(e);
                                    }
                                },
                            );
                        }),
                );
            }

            // Mute/enable switch
            let did_sw = deck_id.to_string();
            let fid_sw = feed.id.clone();
            let next_muted = !feed.muted;
            let mute_sw = switch_with(
                cx,
                format!("deck/fp-mute/{deck_id}/{}", feed.id),
                !feed.muted,
                SwitchProps::default()
                    .size(SwitchSize::Sm)
                    .disabled(row_disabled)
                    .a11y_label(format!("Toggle {}", feed.title)),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                if row_disabled {
                    return;
                }
                st.deck.view.fp_busy_feed_id = Some(fid_sw.clone());
                send_fp_interact(
                    st,
                    did_sw.clone(),
                    "set_feed",
                    serde_json::json!({ "id": fid_sw, "muted": next_muted }),
                    |st2, res, _tx2| {
                        st2.deck.view.fp_busy_feed_id = None;
                        if let Err(e) = res {
                            st2.deck.view.fp_error = Some(e);
                        }
                    },
                );
            });

            // Row overflow menu (Retry now / Remove)
            let fmenu_key = format!("deck/fp-feed-menu/{deck_id}/{}", feed.id);
            let fmenu_open = s.ui.is_open(&fmenu_key);
            let did_retry = deck_id.to_string();
            let fid_retry = feed.id.clone();
            let did_rem = deck_id.to_string();
            let fid_rem = feed.id.clone();

            let fmenu_entries: Vec<DropdownEntry> = vec![
                dropdown_menu_item(
                    cx,
                    &fmenu_key,
                    "retry",
                    "Retry now",
                    DropdownMenuItemProps::default()
                        .disabled(row_disabled)
                        .icon(icons::refresh_cw(12.0, t.fg_secondary)),
                    move |st, _tx| {
                        st.deck.view.fp_busy_feed_id = Some(fid_retry.clone());
                        send_fp_interact(
                            st,
                            did_retry.clone(),
                            "retry_feed",
                            serde_json::json!({ "id": fid_retry }),
                            |st2, res, _tx2| {
                                st2.deck.view.fp_busy_feed_id = None;
                                if let Err(e) = res {
                                    st2.deck.view.fp_error = Some(e);
                                }
                            },
                        );
                    },
                )
                .into(),
                dropdown_menu_item(
                    cx,
                    &fmenu_key,
                    "remove",
                    "Remove",
                    DropdownMenuItemProps::default()
                        .variant(DropdownItemVariant::Destructive)
                        .disabled(row_disabled)
                        .icon(icons::trash_2(12.0, t.status_danger_fg)),
                    move |st, _tx| {
                        st.deck.view.fp_busy_feed_id = Some(fid_rem.clone());
                        send_fp_interact(
                            st,
                            did_rem.clone(),
                            "remove_feed",
                            serde_json::json!({ "id": fid_rem }),
                            |st2, res, _tx2| {
                                st2.deck.view.fp_busy_feed_id = None;
                                if let Err(e) = res {
                                    st2.deck.view.fp_error = Some(e);
                                }
                            },
                        );
                    },
                )
                .into(),
            ];

            let fmenu_trigger = button_with(
                cx,
                format!("deck/fp-feed-more/{deck_id}/{}", feed.id),
                ButtonContent::Icon(icons::more_horizontal(13.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs).disabled(row_disabled),
            );
            let fmenu = dropdown_menu_with(
                cx,
                &fmenu_key,
                fmenu_open,
                fmenu_trigger,
                fmenu_entries,
                DropdownMenuProps::default()
                    .side(Side::Bottom)
                    .align(Align::End)
                    .min_width(140.0),
            );

            let mut feed_row = row()
                .key(format!("deck/fp-feed-row/{deck_id}/{}", feed.id))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(8.0);
            if i + 1 < visible_count {
                feed_row = feed_row.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
            }
            if feed.muted {
                feed_row = feed_row.dim(0.6);
            }

            feed_row = feed_row
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .items_center()
                        .gap(8.0)
                        .child(icons::rss(13.0, t.fg_tertiary))
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(2.0)
                                .child(
                                    row()
                                        .w_full()
                                        .min_w(0.0)
                                        .items_center()
                                        .gap(6.0)
                                        .child(
                                            text(feed.title.clone())
                                                .font(text_xs(weight::MEDIUM))
                                                .color(t.fg_primary)
                                                .truncate()
                                                .min_w(0.0),
                                        )
                                        .child(feed_status_badge(cx, feed)),
                                )
                                .child(
                                    text(host_str)
                                        .font(text_px(10.5, 13.0, weight::NORMAL))
                                        .color(t.fg_tertiary)
                                        .truncate()
                                        .min_w(0.0),
                                ),
                        ),
                )
                .child(
                    text(format!("{}", feed.items_24h))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w(34.0),
                )
                .child(weight_seg)
                .child(row().w(32.0).items_center().child(mute_sw))
                .child(fmenu);

            table = table.child(feed_row);
        }

        feeds_col = feeds_col.child(table);

        if cfg.feeds.len() > DEFAULT_VISIBLE_FEEDS {
            let remaining = cfg.feeds.len() - DEFAULT_VISIBLE_FEEDS;
            feeds_col = feeds_col.child(
                button_with(
                    cx,
                    format!("deck/fp-settings/show-all/{deck_id}"),
                    ButtonContent::from(if show_all {
                        "Show fewer feeds".to_string()
                    } else {
                        format!("+ {remaining} more feeds · show all")
                    }),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                )
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.deck.view.fp_show_all_feeds = !st.deck.view.fp_show_all_feeds;
                }),
            );
        }
    }

    // Right column: Editorial brief, Model, Cadence, Budget
    let mut right_col = col()
        .key(format!("deck/fp-settings/right-col/{deck_id}"))
        .w_full()
        .min_w(0.0)
        .gap(14.0);

    // 1. Editorial brief
    let brief_len = s.deck.view.fp_brief_draft.text.chars().count();
    let saving_brief = s.deck.view.fp_saving_brief;
    let did_brief = deck_id.to_string();
    let brief_area = textarea_with(
        cx,
        format!("deck/fp-settings/brief/{deck_id}"),
        &s.deck.view.fp_brief_draft,
        TextareaProps::default()
            .placeholder("What matters to you? Topics, beats, tone, things to skip…")
            .min_height(84.0)
            .max_height(160.0)
            .max_len(1000)
            .disabled(read_only || saving_brief)
            .a11y_label("Editorial brief"),
    )
    .on_edit(|st: &mut State| &mut st.deck.view.fp_brief_draft)
    .on_input_change(|st: &mut State, _tx: &mut Tx| {
        st.deck.view.fp_brief_dirty = true;
    });

    let save_brief_btn = button_with(
        cx,
        format!("deck/fp-settings/save-brief/{deck_id}"),
        ButtonContent::from(if saving_brief { "Saving…" } else { "Save brief" }),
        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
            .disabled(read_only || saving_brief || !s.deck.view.fp_brief_dirty),
    )
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        let text_val = st.deck.view.fp_brief_draft.text.trim().to_string();
        st.deck.view.fp_saving_brief = true;
        st.deck.view.fp_error = None;
        send_fp_interact(
            st,
            did_brief.clone(),
            "set_brief",
            serde_json::json!({ "brief": text_val }),
            |st2, res, _tx2| {
                st2.deck.view.fp_saving_brief = false;
                match res {
                    Ok(_) => {
                        st2.deck.view.fp_brief_dirty = false;
                        push_toast_info(st2, "Editorial brief saved");
                    }
                    Err(e) => st2.deck.view.fp_error = Some(e),
                }
            },
        );
    });

    right_col = right_col.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        text("Editorial brief")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(
                        text(format!("{brief_len} / 1000"))
                            .font(text_px(10.5, 13.0, weight::NORMAL))
                            .color(if brief_len >= 950 {
                                t.share_amber
                            } else {
                                t.fg_tertiary
                            }),
                    ),
            )
            .child(brief_area)
            .child(row().w_full().justify_end().child(save_brief_btn)),
    );

    // 2. Model radiogroup
    let default_models = [
        FrontPageModelOption {
            id: "claude-sonnet-4-6".to_string(),
            label: "Claude Sonnet 4.6".to_string(),
            input_per_m: Some(3.0),
            output_per_m: Some(15.0),
            est_edition_usd: None,
        },
        FrontPageModelOption {
            id: "claude-haiku-4-5".to_string(),
            label: "Claude Haiku 4.5".to_string(),
            input_per_m: Some(0.8),
            output_per_m: Some(4.0),
            est_edition_usd: None,
        },
    ];
    let models_slice: &[FrontPageModelOption] = if cfg.available_models.is_empty() {
        &default_models
    } else {
        &cfg.available_models
    };
    let saving_model = s.deck.view.fp_saving_model;
    let mut model_list = col().w_full().gap(5.0);
    for m in models_slice {
        let selected = cfg.model == m.id;
        let est = estimate_edition_cost_usd(m).map(format_est_cost);
        let did_m = deck_id.to_string();
        let mid = m.id.clone();
        model_list = model_list.child(
            row()
                .key(format!("deck/fp-model/{deck_id}/{}", m.id))
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(if selected {
                    t.fg_accent.alpha(0.12)
                } else {
                    t.bg_layer_1
                })
                .border(
                    1.0,
                    if selected {
                        t.fg_accent.alpha(0.50)
                    } else {
                        t.border_subtle
                    },
                )
                .hover_fill(if selected {
                    t.fg_accent.alpha(0.16)
                } else {
                    t.bg_layer_2
                })
                .cursor(if read_only || saving_model {
                    Cursor::NotAllowed
                } else {
                    Cursor::Pointer
                })
                .focusable(true)
                .press_on_return()
                .child(
                    row()
                        .items_center()
                        .gap(7.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            el().w(12.0)
                                .h(12.0)
                                .radius(radius::FULL)
                                .fill(if selected { t.fg_accent } else { Color::TRANSPARENT })
                                .border(
                                    1.5,
                                    if selected { t.fg_accent } else { t.border_strong },
                                ),
                        )
                        .child(
                            text(m.label.clone())
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(if let Some(cost_lbl) = est {
                    text(cost_lbl)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                } else {
                    el().w(1.0)
                })
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if read_only || st.deck.view.fp_saving_model {
                        return;
                    }
                    st.deck.view.fp_saving_model = true;
                    st.deck.view.fp_error = None;
                    send_fp_interact(
                        st,
                        did_m.clone(),
                        "set_model",
                        serde_json::json!({ "model": mid }),
                        |st2, res, _tx2| {
                            st2.deck.view.fp_saving_model = false;
                            if let Err(e) = res {
                                st2.deck.view.fp_error = Some(e);
                            }
                        },
                    );
                }),
        );
    }

    right_col = right_col.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                text("Model")
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(model_list),
    );

    // 3. Cadence & Window
    let did_cad = deck_id.to_string();
    let cadence_cb: Rc<dyn Fn(&mut State, Option<u64>, &mut Tx)> = Rc::new(move |st, secs, _tx| {
        st.deck.view.fp_saving_cadence = true;
        st.deck.view.fp_error = None;
        let did_cb = did_cad.clone();
        st.rpc.call::<methods::DeckScheduleSet>(
            (did_cad.clone(), secs, None),
            move |st2, res, _tx2| {
                st2.deck.view.fp_saving_cadence = false;
                match res {
                    Ok(summary) => {
                        if let Some(entry) = st2.deck.open.get_mut(&did_cb) {
                            if let Some(ref mut detail) = entry.detail {
                                detail.runtime_summary = summary;
                            }
                        }
                    }
                    Err(err) => st2.deck.view.fp_error = Some(err.to_string()),
                }
            },
        );
    });

    let cadence_picker = interval_picker::view_with(
        s,
        cx,
        &format!("deck/fp-cadence/{deck_id}"),
        runtime_summary.and_then(|r| r.interval_secs),
        runtime_summary.and_then(|r| r.cron.as_deref()),
        read_only || s.deck.view.fp_saving_cadence,
        cadence_cb,
    );

    let min_gap_input = input_with(
        cx,
        format!("deck/fp-settings/min-gap/{deck_id}"),
        &s.deck.view.fp_min_gap_draft,
        InputProps::default()
            .placeholder("60")
            .input_mode(InputMode::Numeric)
            .disabled(read_only || s.deck.view.fp_saving_limits),
    )
    .h(28.0)
    .w(78.0)
    .on_edit(|st: &mut State| &mut st.deck.view.fp_min_gap_draft)
    .on_input_change(|st: &mut State, _tx: &mut Tx| {
        st.deck.view.fp_limits_dirty = true;
    });

    right_col = right_col.child(
        col()
            .w_full()
            .gap(8.0)
            .padding(12.0)
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        text("Cadence")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(
                        text(format!("{} h window", cfg.limits.window_hours))
                            .font(text_px(10.5, 13.0, weight::MEDIUM))
                            .color(t.fg_secondary)
                            .px(6.0)
                            .py(1.5)
                            .radius(radius::FULL)
                            .fill(t.bg_layer_2),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text("Check interval")
                            .font(text_px(11.5, 14.0, weight::NORMAL))
                            .color(t.fg_secondary),
                    )
                    .child(cadence_picker),
            )
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text("Minimum gap between editions (min)")
                            .font(text_px(11.5, 14.0, weight::NORMAL))
                            .color(t.fg_secondary),
                    )
                    .child(min_gap_input),
            ),
    );

    // 4. Budget & today's spend progress bar
    let saving_limits = s.deck.view.fp_saving_limits;
    let per_ed_in = input_with(
        cx,
        format!("deck/fp-settings/max-ed/{deck_id}"),
        &s.deck.view.fp_max_per_edition_draft,
        InputProps::default()
            .placeholder("0.25")
            .input_mode(InputMode::Decimal)
            .disabled(read_only || saving_limits),
    )
    .h(28.0)
    .on_edit(|st: &mut State| &mut st.deck.view.fp_max_per_edition_draft)
    .on_input_change(|st: &mut State, _tx: &mut Tx| {
        st.deck.view.fp_limits_dirty = true;
    });

    let per_day_in = input_with(
        cx,
        format!("deck/fp-settings/max-day/{deck_id}"),
        &s.deck.view.fp_max_per_day_draft,
        InputProps::default()
            .placeholder("1.50")
            .input_mode(InputMode::Decimal)
            .disabled(read_only || saving_limits),
    )
    .h(28.0)
    .on_edit(|st: &mut State| &mut st.deck.view.fp_max_per_day_draft)
    .on_input_change(|st: &mut State, _tx: &mut Tx| {
        st.deck.view.fp_limits_dirty = true;
    });

    let eds_day_in = input_with(
        cx,
        format!("deck/fp-settings/max-eds/{deck_id}"),
        &s.deck.view.fp_max_editions_per_day_draft,
        InputProps::default()
            .placeholder("6")
            .input_mode(InputMode::Numeric)
            .disabled(read_only || saving_limits),
    )
    .h(28.0)
    .on_edit(|st: &mut State| &mut st.deck.view.fp_max_editions_per_day_draft)
    .on_input_change(|st: &mut State, _tx: &mut Tx| {
        st.deck.view.fp_limits_dirty = true;
    });

    let did_lim = deck_id.to_string();
    let save_limits_btn = button_with(
        cx,
        format!("deck/fp-settings/save-limits/{deck_id}"),
        ButtonContent::from(if saving_limits {
            "Saving…"
        } else {
            "Save limits"
        }),
        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
            .disabled(read_only || saving_limits || !s.deck.view.fp_limits_dirty),
    )
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        let min_gap = st
            .deck
            .view
            .fp_min_gap_draft
            .text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| (15..=1440).contains(v));
        let max_ed = st
            .deck
            .view
            .fp_max_per_edition_draft
            .text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0);
        let max_day = st
            .deck
            .view
            .fp_max_per_day_draft
            .text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0);
        let max_eds = st
            .deck
            .view
            .fp_max_editions_per_day_draft
            .text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| *v >= 1);

        let (Some(min_gap), Some(max_ed), Some(max_day), Some(max_eds)) =
            (min_gap, max_ed, max_day, max_eds)
        else {
            st.deck.view.fp_error = Some(
                "Check budget values: min gap must be 15–1440 min and spend caps positive."
                    .to_string(),
            );
            return;
        };

        st.deck.view.fp_saving_limits = true;
        st.deck.view.fp_error = None;
        let did_host = did_lim.clone();
        st.rpc.call::<methods::DeckLimitsSet>(
            (did_host, Some(max_day), Some(max_eds)),
            |st2, res, _tx2| {
                if let Err(err) = res {
                    st2.deck.view.fp_error = Some(err.to_string());
                }
            },
        );
        send_fp_interact(
            st,
            did_lim.clone(),
            "set_limits",
            serde_json::json!({
                "min_gap_mins": min_gap,
                "max_usd_per_edition": max_ed,
                "max_usd_per_day": max_day,
                "max_editions_per_day": max_eds,
            }),
            |st2, res, _tx2| {
                st2.deck.view.fp_saving_limits = false;
                match res {
                    Ok(_) => {
                        st2.deck.view.fp_limits_dirty = false;
                        push_toast_info(st2, "Front page budget saved");
                    }
                    Err(e) => st2.deck.view.fp_error = Some(e),
                }
            },
        );
    });

    let spend_ratio = if cfg.limits.max_usd_per_day > 0.0 {
        (cfg.spend_today.usd / cfg.limits.max_usd_per_day).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar_color = if spend_ratio >= 0.95 {
        t.status_danger_fg
    } else if spend_ratio >= 0.75 {
        t.share_amber
    } else {
        t.status_success_fg
    };

    let budget_tracks = [GridTrack::fr(1.0), GridTrack::fr(1.0), GridTrack::fr(1.0)];
    right_col = right_col.child(
        col()
            .w_full()
            .gap(10.0)
            .padding(12.0)
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        text("Budget")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(save_limits_btn),
            )
            .child(
                col()
                    .w_full()
                    .grid_columns(&budget_tracks)
                    .gap(8.0)
                    .child(
                        col()
                            .gap(4.0)
                            .child(
                                text("Per edition ($)")
                                    .font(text_px(10.5, 13.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            )
                            .child(per_ed_in),
                    )
                    .child(
                        col()
                            .gap(4.0)
                            .child(
                                text("Per day ($)")
                                    .font(text_px(10.5, 13.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            )
                            .child(per_day_in),
                    )
                    .child(
                        col()
                            .gap(4.0)
                            .child(
                                text("Editions / day")
                                    .font(text_px(10.5, 13.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            )
                            .child(eds_day_in),
                    ),
            )
            .child(
                col()
                    .w_full()
                    .gap(5.0)
                    .child(
                        row()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                text("Today")
                                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                text(format!(
                                    "${:.2} / ${:.2} · {} / {} editions",
                                    cfg.spend_today.usd,
                                    cfg.limits.max_usd_per_day,
                                    cfg.spend_today.editions,
                                    cfg.limits.max_editions_per_day,
                                ))
                                .font(text_xs_mono(weight::NORMAL))
                                .color(t.fg_primary),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .h(5.0)
                            .radius(radius::FULL)
                            .fill(t.bg_layer_2)
                            .child(
                                el().h(5.0)
                                    .grow((spend_ratio as f32).max(0.001))
                                    .radius(radius::FULL)
                                    .fill(bar_color),
                            )
                            .child(el().h(5.0).grow(((1.0 - spend_ratio) as f32).max(0.001))),
                    ),
            ),
    );

    // 2-col body
    let body_tracks: &[GridTrack] = if wide {
        &[GridTrack::fr(1.35), GridTrack::fr(1.0)]
    } else {
        &[GridTrack::fr(1.0)]
    };
    let body_grid = col()
        .w_full()
        .grid_columns(body_tracks)
        .gap(16.0)
        .padding(16.0)
        .child(feeds_col)
        .child(right_col);

    // Footer: script status + rev + capability note + Write now
    let (st_label, st_color) = match runtime_summary.map(|r| r.state) {
        Some(RuntimeSummaryState::Live) => ("Live", t.status_success_fg),
        Some(RuntimeSummaryState::Paused) => ("Paused", t.share_amber),
        Some(RuntimeSummaryState::Error) => ("Error", t.status_danger_fg),
        Some(RuntimeSummaryState::PendingReview) => ("Pending review", t.share_amber),
        Some(RuntimeSummaryState::Idle) => ("Scheduled", t.fg_accent),
        _ => ("Stopped", t.fg_tertiary),
    };
    let rev_note = match active_rev {
        Some(r) => format!("Script rev {r} · Host-enforced spend caps"),
        None => "Host-enforced spend caps".to_string(),
    };

    let writing = s.deck.view.fp_writing_now;
    let did_write = deck_id.to_string();
    let write_now_btn = button_with(
        cx,
        format!("deck/fp-settings/write-now/{deck_id}"),
        btn_icon_label(
            icons::sparkles(12.0, t.primary_foreground),
            if writing { "Writing…" } else { "Write now" },
        ),
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm).disabled(read_only || writing),
    )
    .on_press(move |st: &mut State, _tx: &mut Tx| {
        st.deck.view.fp_writing_now = true;
        st.deck.view.fp_error = None;
        send_fp_interact(
            st,
            did_write.clone(),
            "write_now",
            serde_json::json!({}),
            |st2, res, _tx2| {
                st2.deck.view.fp_writing_now = false;
                match res {
                    Ok(_) => push_toast_info(st2, "Front page edition requested"),
                    Err(e) => st2.deck.view.fp_error = Some(e),
                }
            },
        );
    });

    let footer = row()
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(10.0)
        .px(16.0)
        .py(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.6))
        .child(
            row()
                .items_center()
                .gap(5.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(st_color.alpha(0.12))
                .child(el().w(6.0).h(6.0).radius(radius::FULL).fill(st_color))
                .child(
                    text(st_label)
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(st_color),
                ),
        )
        .child(
            text(rev_note)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(spacer())
        .child(write_now_btn);

    let mut panel = col()
        .key(format!("deck/fp-settings/panel/{deck_id}"))
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .fill(t.bg_page)
        .border(1.0, t.border_subtle)
        .child(header);

    if let Some(ref err) = s.deck.view.fp_error {
        panel = panel.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(16.0)
                .py(8.0)
                .fill(t.status_danger_fg.alpha(0.10))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_fg.alpha(0.25))
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::alert_circle(13.0, t.status_danger_fg))
                        .child(
                            text(err.clone())
                                .font(text_xs(weight::NORMAL))
                                .color(t.status_danger_fg)
                                .wrap(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/fp-settings/err-dismiss/{deck_id}"),
                        ButtonContent::Icon(icons::x(11.0, t.status_danger_fg)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                    )
                    .on_press(|st: &mut State, _tx: &mut Tx| {
                        st.deck.view.fp_error = None;
                    }),
                ),
        );
    }

    panel.child(body_grid).child(footer)
}

/// Frozen seam: renders FrontPageSettingsPanel as a modal dialog when
/// `s.deck.frontpage_settings_open` is `true` (used by `/frontpage`).
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if !s.deck.frontpage_settings_open {
        return None;
    }

    // Locate any open frontpage deck's live config, falling back to an empty editable config.
    let found = s.deck.open.iter().find_map(|(id, entry)| {
        let data = entry
            .live_data
            .as_ref()
            .or_else(|| entry.detail.as_ref().and_then(|d| d.last_snapshot.as_ref()).map(|sn| &sn.data));
        let cfg = extract_frontpage_config(data)?;
        let read_only = entry
            .detail
            .as_ref()
            .and_then(|d| d.runtime.mesh.as_ref())
            .is_some_and(|m| !m.is_home);
        Some((id.clone(), cfg, read_only))
    });

    let (deck_id, cfg, read_only) = found.unwrap_or_else(|| {
        (
            "frontpage".to_string(),
            FrontPageConfig {
                limits: FrontPageLimits {
                    min_gap_mins: 60,
                    window_hours: 24,
                    max_usd_per_edition: 0.25,
                    max_usd_per_day: 1.50,
                    max_editions_per_day: 6,
                },
                ..Default::default()
            },
            false,
        )
    });

    let on_close: Rc<dyn Fn(&mut State, &mut Tx)> = Rc::new(|st, _tx| {
        st.deck.frontpage_settings_open = false;
        st.ui.close("deck/frontpage-settings-modal");
    });

    let inner = col()
        .w_full()
        .max_h((cx.window_size().1 - 80.0).max(320.0))
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(view_inline(s, cx, &deck_id, &cfg, read_only, Rc::clone(&on_close)));

    Some(dialog_with(
        cx,
        "deck/frontpage-settings-modal",
        true,
        inner,
        DialogProps::default()
            .max_width(920.0)
            .padding(0.0)
            .show_close_button(false)
            .a11y_label("Front page settings")
            .on_close(move |st, tx| {
                on_close(st, tx);
            }),
    ))
}
