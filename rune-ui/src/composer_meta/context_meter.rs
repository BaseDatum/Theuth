//! Port of `crates/desktop/ui/src/components/chat/ContextMeter.tsx` and tail reading helpers.
//!
//! Renders the `used/limit k · pct% · cache` pill (bands at 75 / 90 / 95 %, 75 §5) as well as the
//! compact percent-only form and the `MenuRow` header-menu row.

use rune::{Cx, El, TextStyle, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::wire::types::{
    AgentEndlessConfig, LogIndexStatus, MemoryMode, SessionMemory, TailMode, ViewLine,
};

/// Default fixed tail marks from `lib/endless.ts` (`ENDLESS_DEFAULTS`).
pub const ENDLESS_DEFAULT_TAIL_LOW_BYTES: u64 = 24_000;
pub const ENDLESS_DEFAULT_TAIL_HIGH_BYTES: u64 = 64_000;

/// 75 §5 bands: < 75 % normal, 75..90 warning, 90..=95 danger, > 95 critical (danger, pulsing).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContextBand {
    Normal,
    Warning,
    Danger,
    Critical,
}

/// 75 §5 threshold mapping.
pub fn band(pct: Option<u32>) -> ContextBand {
    let Some(pct) = pct else {
        return ContextBand::Normal;
    };
    if pct < 75 {
        ContextBand::Normal
    } else if pct < 90 {
        ContextBand::Warning
    } else if pct > 95 {
        ContextBand::Critical
    } else {
        ContextBand::Danger
    }
}

/// What the context meter shows for an epochs session: used/limit tokens, percent, cache hit rate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpochsContextReading {
    pub used: u64,
    pub limit: u64,
    pub pct: Option<u32>,
    pub cache: Option<u32>,
    pub estimated: bool,
}

/// What the composer's context ring shows for a Fractal (`endless`) or Log (`log`) session:
/// verbatim tail fill toward the trim mark.
#[derive(Clone, Debug, PartialEq)]
pub struct TailContextReading {
    /// `MemoryMode::Endless` or `MemoryMode::Log`.
    pub mode: MemoryMode,
    pub tail_bytes: u64,
    pub tail_low: Option<u64>,
    pub tail_high: Option<u64>,
    pub pct: Option<u32>,
    pub generation: u32,
    pub view_lines: usize,
    pub view_bytes: u64,
    pub log_status: Option<LogIndexStatus>,
}

/// What the context reading carries across all modes.
#[derive(Clone, Debug, PartialEq)]
pub enum ContextReading {
    Epochs(EpochsContextReading),
    Tail(TailContextReading),
}

impl ContextReading {
    pub fn pct(&self) -> Option<u32> {
        match self {
            Self::Epochs(e) => e.pct,
            Self::Tail(t) => t.pct,
        }
    }

    pub fn as_tail(&self) -> Option<&TailContextReading> {
        match self {
            Self::Tail(t) => Some(t),
            Self::Epochs(_) => None,
        }
    }

    pub fn as_epochs(&self) -> Option<&EpochsContextReading> {
        match self {
            Self::Epochs(e) => Some(e),
            Self::Tail(_) => None,
        }
    }
}

/// Remove any `<log_hits>…</log_hits>` prefetch block from rendered view text (`lib/logIndex.ts`).
pub fn strip_log_hits(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<log_hits>") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + "<log_hits>".len()..];
        if let Some(end) = after_open.find("</log_hits>") {
            rest = &after_open[end + "</log_hits>".len()..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Bytes of a rendered view (`id+n|text\n` per line, 137 §7.2).
pub fn rendered_view_bytes(view: &[ViewLine]) -> u64 {
    view.iter()
        .map(|l| {
            let prefix = format!("{}+{}", l.id, l.n);
            (l.text.len() + prefix.len() + 2) as u64
        })
        .sum()
}

/// Resolve the verbatim tail's low/high marks in bytes for a Fractal/Log session.
pub fn resolve_tail_marks(
    memory: &SessionMemory,
    settings: Option<&AgentEndlessConfig>,
) -> (Option<u64>, Option<u64>) {
    if memory.tail_high > 0 {
        let low = if memory.tail_low > 0 {
            u64::from(memory.tail_low)
        } else {
            0
        };
        return (Some(low), Some(u64::from(memory.tail_high)));
    }
    let effective_mode = memory
        .tail_override
        .as_ref()
        .map(|o| &o.mode)
        .unwrap_or(&memory.tail_mode);
    if matches!(effective_mode, TailMode::Scaled) {
        return (None, None);
    }
    if let Some(ov) = memory.tail_override.as_ref() {
        if matches!(ov.mode, TailMode::Fixed) && ov.high > 0.0 {
            return (Some(ov.low.max(0.0).round() as u64), Some(ov.high.round() as u64));
        }
    }
    if let Some(s) = settings {
        if matches!(s.tail_mode, TailMode::Scaled) {
            return (None, None);
        }
        let high = if s.tail_high_bytes > 0 {
            u64::from(s.tail_high_bytes)
        } else {
            ENDLESS_DEFAULT_TAIL_HIGH_BYTES
        };
        let low = if s.tail_low_bytes > 0 {
            u64::from(s.tail_low_bytes)
        } else {
            ENDLESS_DEFAULT_TAIL_LOW_BYTES
        };
        return if high > 0 {
            (Some(low), Some(high))
        } else {
            (None, None)
        };
    }
    (None, None)
}

/// Build a `TailContextReading` from `SessionMemory` (+ optional `AgentEndlessConfig` and `LogIndexStatus`).
pub fn tail_reading(
    mode: MemoryMode,
    memory: &SessionMemory,
    settings: Option<&AgentEndlessConfig>,
    log_status: Option<&LogIndexStatus>,
) -> TailContextReading {
    let tail_bytes = u64::from(memory.tail_bytes);
    let (tail_low, tail_high) = resolve_tail_marks(memory, settings);
    let pct = tail_high
        .filter(|&h| h > 0)
        .map(|h| ((tail_bytes as f64 / h as f64) * 100.0).round() as u32);
    let view = &memory.view;
    let is_log = matches!(mode, MemoryMode::Log);
    let view_lines = if is_log {
        view.iter()
            .filter(|l| !strip_log_hits(&l.text).is_empty())
            .count()
    } else {
        view.len()
    };
    TailContextReading {
        mode,
        tail_bytes,
        tail_low,
        tail_high,
        pct,
        generation: memory.generation,
        view_lines,
        view_bytes: rendered_view_bytes(view),
        log_status: if is_log {
            log_status.cloned()
        } else {
            None
        },
    }
}

/// Compute the live `ContextReading` for `session` from `MetaState`.
pub fn reading_for_session(s: &State, session: &str) -> Option<ContextReading> {
    let sm = s.meta.sessions.get(session)?;
    if let Some(mode) = sm.memory_mode.as_ref() {
        if matches!(mode, MemoryMode::Endless | MemoryMode::Log) {
            let mem = sm.memory.as_ref()?;
            return Some(ContextReading::Tail(tail_reading(
                mode.clone(),
                mem,
                s.meta.endless_settings.as_ref(),
                s.meta.log_index_status.as_ref(),
            )));
        }
    }
    let used = sm.context_used?;
    let limit = sm
        .context_size
        .or_else(|| {
            sm.model.as_deref().and_then(|mid| {
                s.meta
                    .models
                    .iter()
                    .find(|m| m.id == mid)
                    .map(|m| u64::from(m.context))
            })
        })
        .unwrap_or(0);
    let pct = if limit > 0 {
        Some(((used as f64 / limit as f64) * 100.0).round() as u32)
    } else {
        None
    };
    let cache = match (sm.prompt_tokens, sm.cached_tokens) {
        (Some(p), Some(c)) if p > 0 => Some(((c as f64 / p as f64) * 100.0).round() as u32),
        _ => None,
    };
    Some(ContextReading::Epochs(EpochsContextReading {
        used,
        limit,
        pct,
        cache,
        estimated: sm.context_estimated,
    }))
}

fn fmt_ktok(n: u64) -> String {
    format!("{}k", ((n as f64) / 1000.0).round() as u64)
}

/// Port of `ContextMeter` (`ContextMeter.tsx`): renders the rounded-full context usage pill
/// (or a `MenuRow` when `as_row` is true). Returns a hidden empty element when there is no
/// epochs reading (e.g. new chat or Fractal/Log session).
pub fn context_meter(
    s: &State,
    cx: &mut Cx<State>,
    session: &str,
    compact: bool,
    as_row: bool,
) -> El {
    let Some(ContextReading::Epochs(reading)) = reading_for_session(s, session) else {
        return row().hidden(true);
    };
    let t = tok(cx);
    let b = band(reading.pct);
    let (border_c, bg_c, fg_c, warn_copy) = match b {
        ContextBand::Normal => (t.border_subtle, rune::Color::TRANSPARENT, t.fg_secondary, ""),
        ContextBand::Warning => (
            t.status_warning_border,
            t.status_warning_bg,
            t.status_warning_fg,
            " · context filling up",
        ),
        ContextBand::Danger => (
            t.status_danger_border,
            t.status_danger_bg,
            t.status_danger_fg,
            " · start a new session or summarise",
        ),
        ContextBand::Critical => (
            t.status_danger_border,
            t.status_danger_bg,
            t.status_danger_fg,
            " · next prompt may fail",
        ),
    };

    let title = format!(
        "{}{}{}",
        if reading.estimated {
            "Estimated context (≈) until the provider reports"
        } else {
            "Context window used"
        },
        if compact {
            ""
        } else {
            " · last turn prefix cache hit rate"
        },
        warn_copy
    );

    let mut label = String::new();
    if reading.estimated {
        label.push('≈');
    }
    match reading.pct {
        None => label.push_str(&fmt_ktok(reading.used)),
        Some(pct) if compact => label.push_str(&format!("{pct}%")),
        Some(pct) => label.push_str(&format!(
            "{}/{} · {pct}%",
            fmt_ktok(reading.used),
            fmt_ktok(reading.limit)
        )),
    }
    if let Some(cache) = reading.cache {
        if !compact {
            label.push_str(&format!(" · cache {cache}%"));
        }
    }

    // `rounded-full border px-2.5 py-0.5 text-xs whitespace-nowrap tabular-nums`
    let pill = row()
        .key(format!("composer-meta/context-meter-{session}"))
        .items_center()
        .px(10.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg_c)
        .border(1.0, border_c)
        .help(title)
        .child(
            text(label)
                .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                .color(fg_c),
        );

    if as_row {
        // `MenuRow`: `flex h-10 w-full items-center gap-3 rounded-md px-2 text-sm`
        row()
            .key(format!("composer-meta/context-meter-row-{session}"))
            .w_full()
            .h(40.0)
            .items_center()
            .gap(12.0)
            .px(8.0)
            .radius(t.radius - 2.0)
            .child(icons::gauge(16.0, t.fg_secondary))
            .child(
                text("Context")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.fg_primary),
            )
            .child(spacer())
            .child(pill)
    } else {
        pill
    }
}
