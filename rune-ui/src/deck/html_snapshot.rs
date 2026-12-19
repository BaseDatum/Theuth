//! HTML section snapshot capture (guest-side JS helper + host-side coordinator).
//!
//! Ported from `crates/desktop/ui/src/components/decks/deck-html-snapshot.ts`.
//!
//! Supports two complementary capture paths:
//! 1. **Mounted webview capture**: sends a `{ channel: "theuth-deck", nonce, kind: "snapshot", requestId, ... }`
//!    message to the already-mounted `WebSurface` keyed by `(deck_id, section_id)`. The guest
//!    bridge runs [`CAPTURE_FRAME_SNAPSHOT_JS`] (SVG serialization / Canvas / HTML foreignObject
//!    rasterization bounded to [`MAX_SNAPSHOT_PNG_BASE64`]) and replies with a `snapshot` message.
//! 2. **Offscreen fallback capture**: when the section is not currently mounted in a visible
//!    `WebSurface` (or when `deck_render` arrives for a background/closed deck), falls back to
//!    `crate::web::web_snapshot` to render an offscreen PNG without blocking the UI thread.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use rune::Tx;
use serde_json::Value;

use crate::app::State;
use crate::deck::html_bridge::{
    DECK_BRIDGE_CHANNEL, DECK_HTML_DEFAULT_HEIGHT, DeckHtmlStatusPayload, build_deck_html_document,
    clamp_deck_html_height, theme_vars_for_tok,
};
use crate::web::{WebHeight, WebSandbox, WebSource, WebSpec, web_post, web_snapshot};
use crate::wire::methods;
use crate::wire::types::{
    BindStatus, Client, DeckRenderAnswer, DeckRenderId, DeckRenderSectionAnswer, SectionKind,
};

/// Maximum base64 PNG string length accepted from a guest snapshot (~1.2 MiB base64 ≈ 900 KiB PNG).
pub const MAX_SNAPSHOT_PNG_BASE64: usize = 1_200_000;
/// Target base64 PNG budget before progressive downscaling.
pub const TARGET_SNAPSHOT_PNG_BASE64: usize = 700_000;
/// Maximum standalone SVG snapshot length.
pub const MAX_SNAPSHOT_SVG_CHARS: usize = 400_000;
/// Default device pixel scale for snapshot capture.
pub const DEFAULT_SNAPSHOT_SCALE: f32 = 2.0;
/// Default maximum side (px) for snapshot capture.
pub const DEFAULT_SNAPSHOT_MAX_SIDE: u32 = 1400;
/// Per-section snapshot timeout in milliseconds.
pub const DECK_HTML_SNAPSHOT_TIMEOUT_MS: u64 = 12_000;

/// Self-contained guest-side snapshot capture script embedded by [`crate::deck::html_bridge`].
///
/// Mirrors `deck-html-snapshot.ts` (`captureFrameSnapshot`):
/// - Waits for layout settle + fonts ready.
/// - Handles canvas-dominant sections by compositing `<canvas>` bitmaps cleanly.
/// - Handles SVG-dominant sections by inlining computed CSS custom properties and rasterizing
///   to PNG via an offscreen canvas (while returning bounded `svg` if canvas export fails).
/// - Handles general DOM sections via SVG `foreignObject` with inlined computed styles +
///   `<canvas>` snapshots, progressively scaling down to stay under `MAX_SNAPSHOT_PNG_BASE64`.
pub const CAPTURE_FRAME_SNAPSHOT_JS: &str = r#"
function captureFrameSnapshot(opts) {
  var MAX_PNG_B64 = 1200000;
  var TARGET_PNG_B64 = 700000;
  var MAX_SVG_CHARS = 400000;
  var scale = (opts && typeof opts.scale === 'number' && opts.scale > 0) ? Math.min(opts.scale, 3) : 2;
  var maxSide = (opts && typeof opts.maxSide === 'number' && opts.maxSide > 0) ? Math.min(opts.maxSide, 2400) : 1400;
  var bg = (opts && typeof opts.background === 'string' && opts.background) ? opts.background : null;

  function resolveBg() {
    if (bg) return bg;
    try {
      var cs = getComputedStyle(document.documentElement);
      var v = cs.getPropertyValue('--card').trim() || cs.getPropertyValue('--background').trim();
      if (v) return v;
    } catch (_e) {}
    return document.documentElement.classList.contains('dark') ? '#141416' : '#ffffff';
  }

  function encodeCanvas(canvas) {
    var dataUrl = canvas.toDataURL('image/png');
    var prefix = 'data:image/png;base64,';
    if (dataUrl.indexOf(prefix) === 0) {
      return dataUrl.slice(prefix.length);
    }
    return '';
  }

  function downscaleIfNeeded(canvas, w, h) {
    var b64 = encodeCanvas(canvas);
    if (b64.length <= TARGET_PNG_B64) {
      return { pngBase64: b64, width: w, height: h };
    }
    var cur = canvas;
    var cw = canvas.width;
    var ch = canvas.height;
    for (var attempt = 0; attempt < 4 && b64.length > MAX_PNG_B64; attempt++) {
      var factor = Math.max(0.5, Math.sqrt(TARGET_PNG_B64 / Math.max(1, b64.length)) * 0.9);
      cw = Math.max(64, Math.floor(cw * factor));
      ch = Math.max(64, Math.floor(ch * factor));
      var next = document.createElement('canvas');
      next.width = cw;
      next.height = ch;
      var nctx = next.getContext('2d');
      if (!nctx) break;
      nctx.drawImage(cur, 0, 0, cw, ch);
      cur = next;
      b64 = encodeCanvas(cur);
    }
    if (b64.length > MAX_PNG_B64) {
      return { error: 'Snapshot PNG exceeds maximum size budget' };
    }
    return { pngBase64: b64, width: w, height: h };
  }

  function inlineStyles(srcEl, dstEl) {
    try {
      var cs = getComputedStyle(srcEl);
      var cssText = cs.cssText;
      if (cssText && cssText.length > 0) {
        dstEl.setAttribute('style', cssText);
      } else {
        var props = [
          'display','position','top','right','bottom','left','width','height',
          'min-width','max-width','min-height','max-height','margin','padding',
          'box-sizing','border','border-radius','background','background-color',
          'color','font-family','font-size','font-weight','line-height','letter-spacing',
          'text-align','white-space','overflow','opacity','flex','flex-direction',
          'flex-wrap','align-items','justify-content','gap','grid-template-columns',
          'grid-template-rows','grid-gap','box-shadow','fill','stroke','stroke-width'
        ];
        var buf = '';
        for (var i = 0; i < props.length; i++) {
          var val = cs.getPropertyValue(props[i]);
          if (val) buf += props[i] + ':' + val + ';';
        }
        if (buf) dstEl.setAttribute('style', buf);
      }
    } catch (_e) {}
    var srcKids = srcEl.children || [];
    var dstKids = dstEl.children || [];
    for (var k = 0; k < srcKids.length && k < dstKids.length; k++) {
      if (srcKids[k].tagName === 'CANVAS') {
        try {
          var img = document.createElement('img');
          img.src = srcKids[k].toDataURL('image/png');
          img.width = srcKids[k].clientWidth || srcKids[k].width;
          img.height = srcKids[k].clientHeight || srcKids[k].height;
          img.style.display = 'block';
          dstKids[k].parentNode.replaceChild(img, dstKids[k]);
          continue;
        } catch (_e) {}
      }
      inlineStyles(srcKids[k], dstKids[k]);
    }
  }

  var fontsReady = (document.fonts && document.fonts.ready) ? document.fonts.ready.catch(function(){}) : Promise.resolve();
  return fontsReady.then(function() {
    var body = document.body;
    if (!body) return { error: 'Document body not ready' };
    var rect = body.getBoundingClientRect();
    var cssW = Math.max(120, Math.ceil(Math.max(rect.width, body.scrollWidth, document.documentElement.clientWidth || 320)));
    var cssH = Math.max(80, Math.ceil(Math.max(rect.height, body.scrollHeight, document.documentElement.scrollHeight || 120)));

    var effScale = scale;
    if (cssW * effScale > maxSide) effScale = maxSide / cssW;
    if (cssH * effScale > maxSide) effScale = Math.min(effScale, maxSide / cssH);
    effScale = Math.max(0.5, effScale);

    // Fast path: single dominant <canvas>
    var canvases = body.querySelectorAll('canvas');
    if (canvases.length === 1 && body.innerText.trim().length === 0) {
      try {
        var c0 = canvases[0];
        var outC = document.createElement('canvas');
        outC.width = Math.max(1, Math.round(cssW * effScale));
        outC.height = Math.max(1, Math.round(cssH * effScale));
        var ctx0 = outC.getContext('2d');
        if (ctx0) {
          ctx0.fillStyle = resolveBg();
          ctx0.fillRect(0, 0, outC.width, outC.height);
          ctx0.drawImage(c0, 0, 0, outC.width, outC.height);
          return downscaleIfNeeded(outC, cssW, cssH);
        }
      } catch (_e) {}
    }

    var clone = body.cloneNode(true);
    var scripts = clone.querySelectorAll('script');
    for (var s = 0; s < scripts.length; s++) {
      if (scripts[s].parentNode) scripts[s].parentNode.removeChild(scripts[s]);
    }
    inlineStyles(body, clone);

    var serializer = new XMLSerializer();
    var xhtml = serializer.serializeToString(clone);
    var bgFill = resolveBg();
    var svgDoc = '<svg xmlns="http://www.w3.org/2000/svg" width="' + cssW + '" height="' + cssH + '" viewBox="0 0 ' + cssW + ' ' + cssH + '">'
      + '<rect width="100%" height="100%" fill="' + bgFill.replace(/"/g, '&quot;') + '"/>'
      + '<foreignObject width="100%" height="100%">'
      + '<div xmlns="http://www.w3.org/1999/xhtml" style="margin:0;padding:0;width:' + cssW + 'px;height:' + cssH + 'px;overflow:hidden;">'
      + xhtml
      + '</div></foreignObject></svg>';

    return new Promise(function(resolve) {
      var img = new Image();
      var done = false;
      var finish = function(result) {
        if (done) return;
        done = true;
        resolve(result);
      };
      var timer = setTimeout(function() {
        finish({
          svg: svgDoc.length <= MAX_SVG_CHARS ? svgDoc : null,
          width: cssW,
          height: cssH,
          error: 'SVG rasterization timed out'
        });
      }, 4000);
      img.onload = function() {
        clearTimeout(timer);
        try {
          var canvas = document.createElement('canvas');
          canvas.width = Math.max(1, Math.round(cssW * effScale));
          canvas.height = Math.max(1, Math.round(cssH * effScale));
          var ctx = canvas.getContext('2d');
          if (!ctx) {
            finish({ svg: svgDoc.length <= MAX_SVG_CHARS ? svgDoc : null, width: cssW, height: cssH });
            return;
          }
          ctx.fillStyle = bgFill;
          ctx.fillRect(0, 0, canvas.width, canvas.height);
          ctx.scale(effScale, effScale);
          ctx.drawImage(img, 0, 0, cssW, cssH);
          var packed = downscaleIfNeeded(canvas, cssW, cssH);
          if (packed.error && svgDoc.length <= MAX_SVG_CHARS) {
            packed.svg = svgDoc;
          }
          finish(packed);
        } catch (err) {
          finish({
            svg: svgDoc.length <= MAX_SVG_CHARS ? svgDoc : null,
            width: cssW,
            height: cssH,
            error: String(err && err.message ? err.message : err)
          });
        }
      };
      img.onerror = function() {
        clearTimeout(timer);
        finish({
          svg: svgDoc.length <= MAX_SVG_CHARS ? svgDoc : null,
          width: cssW,
          height: cssH,
          error: 'Failed to rasterize section SVG'
        });
      };
      img.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svgDoc);
    });
  });
}
"#;

/// Captured snapshot outcome for a single Deck HTML section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeckHtmlSnapshotResult {
    pub deck_id: String,
    pub section_id: String,
    pub request_id: String,
    pub png_base64: Option<String>,
    pub svg: Option<String>,
    pub width: u32,
    pub height: u32,
    pub error: Option<String>,
}

/// Optional correlation back to a pending `DeckRenderRequested` RPC answer.
#[derive(Clone, Debug)]
pub struct PendingRenderCorrelation {
    pub render_id: DeckRenderId,
    pub section_title: String,
    pub bind_status: BindStatus,
    pub session_id: Option<crate::wire::types::SessionId>,
}

#[derive(Clone, Debug)]
struct PendingSnapshotEntry {
    deck_id: String,
    section_id: String,
    request_id: String,
    correlation: Option<PendingRenderCorrelation>,
}

#[derive(Default)]
struct SnapshotRegistry {
    /// Active requests keyed by `request_id`.
    pending: BTreeMap<String, PendingSnapshotEntry>,
    /// Latest completed snapshot per `(deck_id, section_id)`.
    latest: BTreeMap<(String, String), DeckHtmlSnapshotResult>,
    /// Queued snapshots for mounted views that haven't reported `ready` yet.
    deferred: BTreeMap<(String, String), Vec<String>>,
}

static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static SNAPSHOTS: RefCell<SnapshotRegistry> = RefCell::new(SnapshotRegistry::default());
}

fn next_snapshot_request_id(deck_id: &str, section_id: &str) -> String {
    let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("snap_{seq}_{}_{}", short_token(deck_id), short_token(section_id))
}

fn short_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(12)
        .collect()
}

/// Frozen seam (`CONTRACT.md`): request a PNG/SVG snapshot for a Deck HTML section.
///
/// If the section's `WebSurface` is currently mounted and ready, sends a `snapshot` message
/// through the bridge immediately. If it is mounted but still initializing, queues the request
/// until `ready` fires. If it is not mounted, renders an offscreen `WebSurface` snapshot via
/// `crate::web::web_snapshot` and stores the result (and answers `AnswerDeckRender` when
/// correlated).
pub fn request_snapshot(s: &mut State, deck_id: &str, section_id: &str, tx: &mut Tx) {
    let _ = request_snapshot_with_correlation(s, deck_id, section_id, None, tx);
}

/// Extended snapshot request that optionally correlates the completion with an active
/// `DeckRenderRequested` call so [`methods::AnswerDeckRender`] is sent automatically.
pub fn request_snapshot_with_correlation(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    correlation: Option<PendingRenderCorrelation>,
    _tx: &mut Tx,
) -> String {
    let request_id = next_snapshot_request_id(deck_id, section_id);
    let key_pair = (deck_id.to_owned(), section_id.to_owned());

    SNAPSHOTS.with(|reg| {
        let mut r = reg.borrow_mut();
        r.pending.insert(
            request_id.clone(),
            PendingSnapshotEntry {
                deck_id: deck_id.to_owned(),
                section_id: section_id.to_owned(),
                request_id: request_id.clone(),
                correlation: correlation.clone(),
            },
        );
    });

    // Path 1: Mounted WebSurface exists -> dispatch over bridge postMessage.
    if let Some((web_key, nonce, ready)) =
        crate::deck::html_section::mounted_webview_info(deck_id, section_id)
    {
        if ready {
            post_snapshot_request(&web_key, &nonce, &request_id);
        } else {
            SNAPSHOTS.with(|reg| {
                reg.borrow_mut()
                    .deferred
                    .entry(key_pair)
                    .or_default()
                    .push(request_id.clone());
            });
        }
        return request_id;
    }

    // Path 2: Section not currently mounted -> render offscreen via `crate::web::web_snapshot`.
    let section_opt = s
        .deck
        .open
        .get(deck_id)
        .and_then(|entry| entry.detail.as_ref())
        .and_then(|detail| {
            let sec = detail
                .doc
                .sections
                .iter()
                .find(|sec| sec.id == section_id)
                .cloned()?;
            let data = entry
                .live_data
                .as_ref()
                .or_else(|| detail.live_frame.as_ref().map(|f| &f.data))
                .or_else(|| detail.last_snapshot.as_ref().map(|sn| &sn.data))
                .cloned();
            let status = DeckHtmlStatusPayload {
                state: format!("{:?}", detail.runtime.state).to_ascii_lowercase(),
                stale: detail.runtime.stale,
                run_epoch: detail.runtime.run_epoch,
                last_ok_at: detail.runtime.last_ok_at.clone(),
                interactive: false,
                pinned: entry.selected_snapshot_id.is_some(),
            };
            Some((sec, data, status))
        });

    let Some((section, data, status)) = section_opt else {
        record_snapshot_result(
            s,
            DeckHtmlSnapshotResult {
                deck_id: deck_id.to_owned(),
                section_id: section_id.to_owned(),
                request_id: request_id.clone(),
                png_base64: None,
                svg: None,
                width: 0,
                height: DECK_HTML_DEFAULT_HEIGHT as u32,
                error: Some("HTML section not loaded in deck state".to_owned()),
            },
        );
        return request_id;
    };

    let sliced_data = slice_data_key(data.as_ref(), section.data_key.as_deref());
    let theme = theme_vars_for_tok(crate::theme::dark(), true);
    let nonce = format!("offscreen_{request_id}");
    let html = build_deck_html_document(
        &section.content,
        &nonce,
        sliced_data.as_ref(),
        &status,
        &theme,
    );
    let target_h = clamp_deck_html_height(section.height.map(f64::from), None);
    let spec = WebSpec {
        key: format!("deck-html-snap:{deck_id}:{section_id}:{request_id}"),
        source: WebSource::Html {
            html,
            base_url: None,
        },
        height: WebHeight::Fixed(target_h),
        themed: true,
        sandbox: WebSandbox::McpApp,
        transparent: false,
    };

    let req_clone = request_id.clone();
    let dk = deck_id.to_owned();
    let sk = section_id.to_owned();
    let h_u32 = target_h as u32;
    web_snapshot(&spec, 720.0, DEFAULT_SNAPSHOT_SCALE, move |res| {
        let outcome = match res {
            Ok(png_bytes) => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
                if encoded.len() > MAX_SNAPSHOT_PNG_BASE64 {
                    DeckHtmlSnapshotResult {
                        deck_id: dk,
                        section_id: sk,
                        request_id: req_clone,
                        png_base64: None,
                        svg: None,
                        width: 720,
                        height: h_u32,
                        error: Some("Offscreen snapshot PNG exceeded size budget".to_owned()),
                    }
                } else {
                    DeckHtmlSnapshotResult {
                        deck_id: dk,
                        section_id: sk,
                        request_id: req_clone,
                        png_base64: Some(encoded),
                        svg: None,
                        width: 720,
                        height: h_u32,
                        error: None,
                    }
                }
            }
            Err(err) => DeckHtmlSnapshotResult {
                deck_id: dk,
                section_id: sk,
                request_id: req_clone,
                png_base64: None,
                svg: None,
                width: 720,
                height: h_u32,
                error: Some(err),
            },
        };
        // Offscreen callback runs on a worker thread; stash for UI-thread pickup.
        store_offscreen_completion(outcome);
    });

    request_id
}

/// Flush any deferred snapshot requests once a mounted `WebSurface` reports `ready`.
pub fn flush_deferred_snapshots(deck_id: &str, section_id: &str, web_key: &str, nonce: &str) {
    let queued = SNAPSHOTS.with(|reg| {
        reg.borrow_mut()
            .deferred
            .remove(&(deck_id.to_owned(), section_id.to_owned()))
            .unwrap_or_default()
    });
    for request_id in queued {
        post_snapshot_request(web_key, nonce, &request_id);
    }
}

fn post_snapshot_request(web_key: &str, nonce: &str, request_id: &str) {
    web_post(
        web_key,
        &serde_json::json!({
            "channel": DECK_BRIDGE_CHANNEL,
            "nonce": nonce,
            "kind": "snapshot",
            "requestId": request_id,
            "scale": DEFAULT_SNAPSHOT_SCALE,
            "maxSide": DEFAULT_SNAPSHOT_MAX_SIDE,
        }),
    );
}

/// Called by [`crate::deck::html_section`] when a guest replies with `DeckGuestIntent::Snapshot`.
pub fn fulfill_snapshot(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    request_id: String,
    png_base64: Option<String>,
    svg: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    error: Option<String>,
) {
    let png_base64 = png_base64.filter(|p| p.len() <= MAX_SNAPSHOT_PNG_BASE64);
    let svg = svg.filter(|v| v.len() <= MAX_SNAPSHOT_SVG_CHARS);
    let result = DeckHtmlSnapshotResult {
        deck_id: deck_id.to_owned(),
        section_id: section_id.to_owned(),
        request_id,
        png_base64,
        svg,
        width: width.unwrap_or(0),
        height: height.unwrap_or(DECK_HTML_DEFAULT_HEIGHT as u32),
        error,
    };
    record_snapshot_result(s, result);
}

/// Record a completed snapshot result and dispatch `AnswerDeckRender` if correlated.
fn record_snapshot_result(s: &mut State, result: DeckHtmlSnapshotResult) {
    let pending = SNAPSHOTS.with(|reg| {
        let mut r = reg.borrow_mut();
        let entry = r.pending.remove(&result.request_id);
        r.latest
            .insert((result.deck_id.clone(), result.section_id.clone()), result.clone());
        entry
    });

    if let Some(entry) = pending
        && let Some(corr) = entry.correlation
    {
        let errors = result.error.clone().map(|e| vec![e]);
        let section_answer = DeckRenderSectionAnswer {
            bind_status: corr.bind_status,
            errors,
            height: result.height.max(80),
            kind: SectionKind::Html,
            png_base64: result.png_base64,
            section_id: result.section_id,
            title: corr.section_title,
        };
        let answer = DeckRenderAnswer::Done {
            client: Client::Desktop,
            sections: vec![section_answer],
        };
        s.rpc
            .call::<methods::AnswerDeckRender>((corr.render_id, answer, corr.session_id), |_, _, _| {});
    }
}

/// Retrieve the most recent snapshot captured for `(deck_id, section_id)`.
pub fn latest_snapshot(deck_id: &str, section_id: &str) -> Option<DeckHtmlSnapshotResult> {
    SNAPSHOTS.with(|reg| {
        reg.borrow()
            .latest
            .get(&(deck_id.to_owned(), section_id.to_owned()))
            .cloned()
    })
}

/// Drain any offscreen `web_snapshot` results completed on background worker threads.
/// Call from `render_client::poll` (see `notes/library/deck-sections.md`).
pub fn drain_offscreen_completions(s: &mut State) -> bool {
    let finished = take_offscreen_completions();
    if finished.is_empty() {
        return false;
    }
    for res in finished {
        record_snapshot_result(s, res);
    }
    true
}

fn offscreen_queue() -> &'static std::sync::Mutex<Vec<DeckHtmlSnapshotResult>> {
    static Q: std::sync::OnceLock<std::sync::Mutex<Vec<DeckHtmlSnapshotResult>>> =
        std::sync::OnceLock::new();
    Q.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn store_offscreen_completion(res: DeckHtmlSnapshotResult) {
    if let Ok(mut q) = offscreen_queue().lock() {
        q.push(res);
    }
}

fn take_offscreen_completions() -> Vec<DeckHtmlSnapshotResult> {
    if let Ok(mut q) = offscreen_queue().lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

fn slice_data_key(data: Option<&Value>, data_key: Option<&str>) -> Option<Value> {
    let root = data?;
    let Some(path) = data_key.map(str::trim).filter(|p| !p.is_empty()) else {
        return Some(root.clone());
    };
    let mut cur = root;
    for seg in path.split('.') {
        if seg.is_empty() {
            continue;
        }
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur.clone())
}
