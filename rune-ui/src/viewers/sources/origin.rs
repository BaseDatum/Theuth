//! Source origin glyph, labels, status formatting, and URL/file detection helpers.
//!
//! Ports `crates/desktop/ui/src/components/sources/origin.ts`, plus the small formatting
//! helpers (`fmt_tokens`, `fmt_bytes`, `fmt_mmss`, `ext_of`) shared across Sources views.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code)]

use rune::{Color, El, el, text};

use crate::theme::{Tok, text_px, weight};
use crate::wire::types::{
    AgentSource, ContextLevel, McpLabel, SourceOrigin, SourceStatus, YoutubeRoute,
};

/// Ordered context-dial levels (`off | mention | summary | full`).
pub const LEVELS: [ContextLevel; 4] = [
    ContextLevel::Off,
    ContextLevel::Mention,
    ContextLevel::Summary,
    ContextLevel::Full,
];

/// Display label for a [`ContextLevel`] on the segmented dial.
pub const fn level_label(level: ContextLevel) -> &'static str {
    match level {
        ContextLevel::Off => "off",
        ContextLevel::Mention => "mention",
        ContextLevel::Summary => "summary",
        ContextLevel::Full => "full",
    }
}

/// Visual tone for a source's ingest status dot & text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Ok,
    Run,
    Fail,
    Muted,
}

/// Compact origin badge text + theme background colour.
#[derive(Clone, Copy, Debug)]
pub struct OriginGlyph {
    pub text: &'static str,
    pub bg: Color,
}

/// Short badge text and colour token for a [`SourceOrigin`].
pub fn origin_glyph(t: &Tok, origin: &SourceOrigin) -> OriginGlyph {
    match origin {
        SourceOrigin::File { ext, .. } => {
            if ext.eq_ignore_ascii_case("pdf") {
                OriginGlyph {
                    text: "PDF",
                    bg: t.status_danger_fg,
                }
            } else {
                OriginGlyph {
                    text: "FILE",
                    bg: t.fg_tertiary,
                }
            }
        }
        SourceOrigin::Url { .. } => OriginGlyph {
            text: "WEB",
            bg: t.fg_accent,
        },
        SourceOrigin::Meeting { .. } => OriginGlyph {
            text: "MTG",
            bg: t.status_success_fg,
        },
        SourceOrigin::Text { .. } => OriginGlyph {
            text: "TXT",
            bg: t.fg_tertiary,
        },
        SourceOrigin::Session { .. } => OriginGlyph {
            text: "CHAT",
            bg: t.fg_tertiary,
        },
        SourceOrigin::Mcp { label, .. } => match label {
            McpLabel::Confluence => OriginGlyph {
                text: "CONF",
                bg: t.project_lapis,
            },
            McpLabel::Jira => OriginGlyph {
                text: "JIRA",
                bg: t.project_lapis,
            },
            McpLabel::Other => OriginGlyph {
                text: "MCP",
                bg: t.fg_tertiary,
            },
        },
        SourceOrigin::Youtube { .. } => OriginGlyph {
            text: "YT",
            bg: t.status_danger_fg,
        },
        SourceOrigin::Audio { .. } => OriginGlyph {
            text: "AUD",
            bg: t.project_plum,
        },
        SourceOrigin::Video { .. } => OriginGlyph {
            text: "VID",
            bg: t.project_plum,
        },
    }
}

/// Render the compact rounded-square origin glyph (`PDF`, `WEB`, `YT`, `MTG`, …).
pub fn view_origin_glyph(t: &Tok, origin: &SourceOrigin) -> El {
    let g = origin_glyph(t, origin);
    el().min_w(18.0)
        .h(18.0)
        .px(3.0)
        .radius(4.0)
        .fill(g.bg)
        .center()
        .unselectable()
        .child(
            text(g.text)
                .text_style(text_px(9.0, 10.0, weight::BOLD))
                .color(t.fg_inverse),
        )
}

/// Frozen seam: render a compact origin pill badge from a raw origin/domain string.
pub fn view_origin_badge(t: &Tok, origin: &str) -> El {
    let label = origin.trim();
    let shown = if label.is_empty() { "source" } else { label };
    el().px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .center()
        .child(
            text(shown)
                .text_style(text_px(10.0, 14.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        )
}

/// Human-readable origin label (`PDF`, `File`, `Web page`, `Meeting`, …).
pub fn origin_label(origin: &SourceOrigin) -> &'static str {
    match origin {
        SourceOrigin::File { ext, .. } => {
            if ext.eq_ignore_ascii_case("pdf") {
                "PDF"
            } else {
                "File"
            }
        }
        SourceOrigin::Url { .. } => "Web page",
        SourceOrigin::Meeting { .. } => "Meeting",
        SourceOrigin::Text { .. } => "Pasted text",
        SourceOrigin::Session { .. } => "Chat",
        SourceOrigin::Mcp { label, .. } => match label {
            McpLabel::Confluence => "Confluence",
            McpLabel::Jira => "Jira",
            McpLabel::Other => "MCP",
        },
        SourceOrigin::Youtube { .. } => "YouTube",
        SourceOrigin::Audio { .. } => "Audio",
        SourceOrigin::Video { .. } => "Video",
    }
}

/// The specific location / name / identifier of a [`SourceOrigin`].
pub fn origin_detail(origin: &SourceOrigin) -> String {
    match origin {
        SourceOrigin::File { name, .. }
        | SourceOrigin::Audio { name, .. }
        | SourceOrigin::Video { name, .. } => name.clone(),
        SourceOrigin::Url { canonical, url } => canonical.as_deref().unwrap_or(url).to_string(),
        SourceOrigin::Meeting { meeting } => meeting.clone(),
        SourceOrigin::Text { title, .. } => title.clone(),
        SourceOrigin::Session { session } => session.clone(),
        SourceOrigin::Mcp { server, tool, .. } => format!("{server}/{tool}"),
        SourceOrigin::Youtube { url, .. } => url.clone(),
    }
}

/// External URL openable in the default browser, if this origin has one (`Url` or `Youtube`).
pub fn origin_openable_url(origin: &SourceOrigin) -> Option<&str> {
    match origin {
        SourceOrigin::Url { canonical, url } => {
            let u = canonical.as_deref().unwrap_or(url.as_str()).trim();
            if u.is_empty() { None } else { Some(u) }
        }
        SourceOrigin::Youtube { url, .. } => {
            let u = url.trim();
            if u.is_empty() { None } else { Some(u) }
        }
        _ => None,
    }
}

/// Relative time string matching `origin.ts:agoText`.
pub fn ago_text(ms: i64, now_ms: u64) -> String {
    let diff_ms = (now_ms as i64).saturating_sub(ms).max(0) as u64;
    let secs = diff_ms / 1_000;
    if secs < 60 {
        return "just now".to_string();
    }
    if secs < 3_600 {
        return format!("{} min ago", secs / 60);
    }
    if secs < 86_400 {
        return format!("{} h ago", secs / 3_600);
    }
    format!("{} d ago", secs / 86_400)
}

/// Secondary metadata line shown below a source's title (`origin.ts:originLine`).
///
/// Order: `pages | min | words`, `fetched_ms` relative time, insight count, YouTube route.
pub fn origin_line(source: &AgentSource, now_ms: u64) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(pages) = source.pages.filter(|&p| p > 0) {
        parts.push(format!("{pages} pages"));
    } else if let Some(dur) = source.duration_ms.filter(|&d| d > 0) {
        let mins = (dur + 30_000) / 60_000;
        parts.push(format!("{mins} min"));
    } else if let Some(words) = source.words.filter(|&w| w > 0) {
        parts.push(format!("{} words", fmt_int(words)));
    }
    if let Some(fetched) = source.fetched_ms {
        parts.push(ago_text(fetched, now_ms));
    }
    if source.insights > 0 {
        let suffix = if source.insights == 1 { "" } else { "s" };
        parts.push(format!("{} insight{suffix}", source.insights));
    }
    if let SourceOrigin::Youtube { route, .. } = &source.origin {
        match route {
            YoutubeRoute::Captions => parts.push("captions".to_string()),
            YoutubeRoute::Audio => parts.push("audio \u{2192} local STT".to_string()),
        }
    }
    parts.join(" \u{00b7} ")
}

/// Whether the source is an audio/video/YouTube media source (`origin.ts:isMedia`).
pub fn is_media(source: &AgentSource) -> bool {
    matches!(
        source.origin,
        SourceOrigin::Youtube { .. } | SourceOrigin::Audio { .. } | SourceOrigin::Video { .. }
    )
}

/// Ingest status text and colour tone (`origin.ts:statusWord`).
pub fn status_word(source: &AgentSource) -> (String, StatusTone) {
    match source.status {
        SourceStatus::Completed => ("ready".to_string(), StatusTone::Ok),
        SourceStatus::Running => {
            let verb = if is_media(source) {
                "transcribing"
            } else {
                "fetching"
            };
            let label = match source.progress {
                Some(p) => format!("{verb} {p} %"),
                None => verb.to_string(),
            };
            (label, StatusTone::Run)
        }
        SourceStatus::Failed => ("failed \u{00b7} retry".to_string(), StatusTone::Fail),
        SourceStatus::Queued => ("queued".to_string(), StatusTone::Muted),
        SourceStatus::New => ("new".to_string(), StatusTone::Muted),
    }
}

/// Resolve a [`StatusTone`] to its theme colour token.
pub fn status_dot_color(t: &Tok, tone: StatusTone) -> Color {
    match tone {
        StatusTone::Ok => t.status_success_fg,
        StatusTone::Run => t.fg_accent,
        StatusTone::Fail => t.status_danger_fg,
        StatusTone::Muted => t.fg_tertiary,
    }
}

/// Detect whether a URL points to YouTube (`origin.ts:detectUrl`).
///
/// Matches `^(https?://)?([a-z0-9-]+\.)*(youtube\.com|youtu\.be)/` case-insensitively.
pub fn detect_url(url: &str) -> &'static str {
    let s = url.trim().to_ascii_lowercase();
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(&s);
    let Some((host, _path)) = rest.split_once('/') else {
        return "url";
    };
    if host == "youtube.com"
        || host == "youtu.be"
        || host.ends_with(".youtube.com")
        || host.ends_with(".youtu.be")
    {
        // Validate subdomain labels match `[a-z0-9-]+`.
        if host.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }) {
            return "youtube";
        }
    }
    "url"
}

/// Detect whether a filename is audio, video, or a general file (`origin.ts:detectFile`).
pub fn detect_file(name: &str) -> &'static str {
    let ext = ext_of(name);
    match ext.as_str() {
        "mp3" | "wav" | "m4a" | "ogg" | "flac" | "opus" | "aac" | "wma" => "audio",
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => "video",
        _ => "file",
    }
}

/// Lowercase file extension without the leading dot (`lib/files.ts`).
pub fn ext_of(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Display title for an [`AgentSource`] (`origin.ts:sourceTitle`).
pub fn source_title(source: &AgentSource) -> String {
    let trimmed = source.doc.title.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    let detail = origin_detail(&source.origin);
    if !detail.trim().is_empty() {
        detail
    } else {
        "Untitled source".to_string()
    }
}

/// Compact token counter matching `lib/notebook-context.ts:fmtTokens` (`940`, `1.2k`, `40k`).
pub fn fmt_tokens(n: u32) -> String {
    if n >= 10_000 {
        format!("{}k", ((n as f64) / 1_000.0).round() as u32)
    } else if n >= 1_000 {
        format!("{:.1}k", (n as f64) / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Human-readable byte size (`312 B`, `84 kB`, `1.2 MB`, `4.7 GB`).
pub fn fmt_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        let v = b / KB;
        if v >= 10.0 {
            format!("{:.0} kB", v)
        } else {
            format!("{:.1} kB", v)
        }
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.1} GB", b / GB)
    }
}

/// Format milliseconds as `M:SS` (`SourcePage.tsx:mmss`).
pub fn fmt_mmss(ms: u64) -> String {
    let total = ms / 1_000;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Format an unsigned integer with ASCII comma thousands separators (`1,234`).
pub fn fmt_int(n: u32) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}
