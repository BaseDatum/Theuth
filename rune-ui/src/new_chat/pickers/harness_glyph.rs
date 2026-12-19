//! Single-colour 24-unit vector glyphs for native theuth and external ACP harnesses.
//!
//! Direct port of `crates/desktop/ui/src/components/sidebar/harnessGlyph.tsx` and the
//! `ThetaGlyph` mark from `crates/desktop/ui/src/components/Mark.tsx`.

use rune::{Color, El, FillRule, LineCap, LineJoin, Shape, StrokeStyle, canvas};

use crate::icons;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HarnessKey {
    Theuth,
    Omp,
    Claude,
    Opencode,
    Codex,
    Antigravity,
    Terminal,
    Gemini,
    Cursor,
    GithubCopilot,
    Mistral,
    Grok,
    Cortex,
    Muse,
    Kiro,
    Goose,
    Cline,
    Qwen,
    Kimi,
    Pi,
    Deepagents,
    Factory,
    Minimax,
    Glm,
    Amp,
    MonogramA,
    MonogramB,
    MonogramC,
    MonogramD,
    MonogramF,
    MonogramH,
    MonogramJ,
    MonogramK,
    MonogramM,
    MonogramN,
    MonogramP,
    MonogramQ,
    MonogramS,
    MonogramV,
}

const CORE_PREFIXES: &[(&str, HarnessKey)] = &[
    ("omp", HarnessKey::Omp),
    ("claude", HarnessKey::Claude),
    ("opencode", HarnessKey::Opencode),
    ("codex", HarnessKey::Codex),
    ("antigravity", HarnessKey::Antigravity),
    ("agy", HarnessKey::Antigravity),
];

const CATALOG_PREFIXES: &[(&str, HarnessKey)] = &[
    ("agoragentic", HarnessKey::MonogramA),
    ("amp", HarnessKey::Amp),
    ("auggie", HarnessKey::MonogramA),
    ("augment", HarnessKey::MonogramA),
    ("autohand", HarnessKey::MonogramA),
    ("bob", HarnessKey::MonogramB),
    ("ibm-bob", HarnessKey::MonogramB),
    ("cline", HarnessKey::Cline),
    ("codebuddy", HarnessKey::MonogramC),
    ("copilot", HarnessKey::GithubCopilot),
    ("cortex", HarnessKey::Cortex),
    ("corust", HarnessKey::MonogramC),
    ("crow", HarnessKey::MonogramC),
    ("cursor", HarnessKey::Cursor),
    ("deepagents", HarnessKey::Deepagents),
    ("deep-agents", HarnessKey::Deepagents),
    ("devin", HarnessKey::MonogramD),
    ("dimcode", HarnessKey::MonogramD),
    ("dirac", HarnessKey::MonogramD),
    ("droid", HarnessKey::Factory),
    ("factory", HarnessKey::Factory),
    ("fast-agent", HarnessKey::MonogramF),
    ("fast_agent", HarnessKey::MonogramF),
    ("gemini", HarnessKey::Gemini),
    ("github-copilot", HarnessKey::GithubCopilot),
    ("glm", HarnessKey::Glm),
    ("goose", HarnessKey::Goose),
    ("grok", HarnessKey::Grok),
    ("harn", HarnessKey::MonogramH),
    ("junie", HarnessKey::MonogramJ),
    ("kilo", HarnessKey::MonogramK),
    ("kimchi", HarnessKey::MonogramK),
    ("kimi", HarnessKey::Kimi),
    ("kiro", HarnessKey::Kiro),
    ("minimax", HarnessKey::Minimax),
    ("minion", HarnessKey::MonogramM),
    ("mistral", HarnessKey::Mistral),
    ("vibe", HarnessKey::Mistral),
    ("muse", HarnessKey::Muse),
    ("nova", HarnessKey::MonogramN),
    ("oh-my-pi", HarnessKey::Omp),
    ("oh_my_pi", HarnessKey::Omp),
    ("pi-", HarnessKey::Pi),
    ("pi_", HarnessKey::Pi),
    ("poolside", HarnessKey::MonogramP),
    ("qoder", HarnessKey::MonogramQ),
    ("qwen", HarnessKey::Qwen),
    ("sigit", HarnessKey::MonogramS),
    ("stakpak", HarnessKey::MonogramS),
    ("vtcode", HarnessKey::MonogramV),
    ("vt-code", HarnessKey::MonogramV),
];

/// Resolve an `agents.yaml` harness key (or `None` / empty = native theuth) to its [`HarnessKey`].
pub fn harness_key(agent: Option<&str>) -> HarnessKey {
    let raw = agent.unwrap_or("").trim().to_ascii_lowercase();
    let key = raw.split('@').next().unwrap_or("");
    if key.is_empty() {
        return HarnessKey::Theuth;
    }
    if key == "pi" {
        return HarnessKey::Pi;
    }
    for &(prefix, hk) in CORE_PREFIXES {
        if key.starts_with(prefix) {
            return hk;
        }
    }
    for &(prefix, hk) in CATALOG_PREFIXES {
        if key.starts_with(prefix) {
            return hk;
        }
    }
    if key.starts_with("theuth") {
        return HarnessKey::Theuth;
    }
    HarnessKey::Terminal
}

fn stroke_paths(paths: &[&str], width: f32, size: f32, color: Color) -> El {
    let mut sh = Shape::new().view_box(24.0, 24.0);
    for d in paths {
        sh = sh.stroke_svg(d, width, LineCap::Round, color);
    }
    canvas(sh).a11y_hidden().size(size, size)
}

fn monogram_glyph(letter_paths: &[&str], size: f32, color: Color) -> El {
    let box_path = "M7 3 H17 A4 4 0 0 1 21 7 V17 A4 4 0 0 1 17 21 H7 A4 4 0 0 1 3 17 V7 A4 4 0 0 1 7 3 Z";
    let mut sh = Shape::new()
        .view_box(24.0, 24.0)
        .stroke_svg(box_path, 1.75, LineCap::Round, color);
    for d in letter_paths {
        sh = sh.stroke_svg(d, 1.75, LineCap::Round, color);
    }
    canvas(sh).a11y_hidden().size(size, size)
}

/// One-colour `ThetaGlyph` on the 24×24 grid (`Mark.tsx` lines 68–80): crescent moon in `color`,
/// reed pen bar on top at 0.55 alpha.
pub fn theta_glyph(size: f32, color: Color) -> El {
    // Outer circle r=9.5 at (12,12) with inner crescent cutout r=8.4 at (13.6,12) (resting pose).
    let crescent = "M2.5 12 a9.5 9.5 0 1 0 19 0 a9.5 9.5 0 1 0 -19 0 Z M5.2 12 a8.4 8.4 0 1 0 16.8 0 a8.4 8.4 0 1 0 -16.8 0 Z";
    let bar = "M3.6 11.1 H18.4 L21.8 12 L18.4 12.9 H3.6 Z";
    let sh = Shape::new()
        .view_box(24.0, 24.0)
        .fill_svg_with(crescent, FillRule::EvenOdd, color)
        .fill_svg(bar, color.alpha(0.55));
    canvas(sh).a11y_hidden().size(size, size)
}

/// Render the harness glyph of `agent` at `size × size` in `color` (`HarnessGlyph`).
pub fn harness_glyph(agent: Option<&str>, size: f32, color: Color) -> El {
    match harness_key(agent) {
        HarnessKey::Theuth => theta_glyph(size, color),
        HarnessKey::Terminal => icons::terminal(size, color),
        HarnessKey::Omp => stroke_paths(
            &["M5 7.5h14", "M9 7.5V18", "M15 7.5v8.5a2 2 0 0 0 2 2"],
            1.75,
            size,
            color,
        ),
        HarnessKey::Claude => stroke_paths(
            &[
                "M12 3v18",
                "M3 12h18",
                "m5.6 5.6 12.8 12.8",
                "m18.4 5.6-12.8 12.8",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Opencode => {
            let style = StrokeStyle::new().with_join(LineJoin::Miter);
            let sh = Shape::new()
                .view_box(24.0, 24.0)
                .stroke_svg_styled("M6.25 4.5 H17.75 V19.5 H6.25 Z", 3.5, &style, color);
            canvas(sh).a11y_hidden().size(size, size)
        }
        HarnessKey::Codex => stroke_paths(
            &[
                "M12 2.5 20.5 7.25v9.5L12 21.5l-8.5-4.75v-9.5Z",
                "m8.5 9.5 2.5 2.5-2.5 2.5",
                "M13 14.5h3",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Antigravity => stroke_paths(
            &["M4.5 18.5 12 4.5l7.5 14", "M7.5 15c2.8-2.2 6.2-2.2 9 0"],
            1.75,
            size,
            color,
        ),
        HarnessKey::Gemini => stroke_paths(
            &["M12 2.5C13.3 8.1 15.9 10.7 21.5 12c-5.6 1.3-8.2 3.9-9.5 9.5-1.3-5.6-3.9-8.2-9.5-9.5 5.6-1.3 8.2-3.9 9.5-9.5Z"],
            1.75,
            size,
            color,
        ),
        HarnessKey::Cursor => stroke_paths(
            &[
                "M12 2.5 20 7v10l-8 4.5L4 17V7Z",
                "M4 7h16l-8 14.5",
                "M4 7l8 5v9.5",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::GithubCopilot => stroke_paths(
            &[
                "M5.5 10.5a6.5 6.5 0 0 1 13 0",
                "M7.5 10.5 H16.5 A4 4 0 0 1 20.5 14.5 V15 A4 4 0 0 1 16.5 19 H7.5 A4 4 0 0 1 3.5 15 V14.5 A4 4 0 0 1 7.5 10.5 Z",
                "M9.5 13.5v2.5",
                "M14.5 13.5v2.5",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Mistral => stroke_paths(
            &["M4 18.5V5.5h3.5v3.5h3v3.5h3V9h3V5.5H20v13", "M10.5 16h3"],
            1.75,
            size,
            color,
        ),
        HarnessKey::Grok => stroke_paths(
            &[
                "M18.5 8.25a7.5 7.5 0 1 1-2.75-2.75",
                "M4.5 19.5 19.5 4.5",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Cortex => stroke_paths(
            &[
                "M12 3v18",
                "m4.2 7.5 15.6 9",
                "M19.8 7.5 4.2 16.5",
                "m9.5 5 2.5 2.5L14.5 5",
                "m9.5 19 2.5-2.5 2.5 2.5",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Muse => stroke_paths(
            &["M6.8 16.5c-2.3 0-3.8-2-3.8-4.5s1.5-4.5 3.8-4.5c2.2 0 3.7 2.2 5.2 4.5 1.5 2.3 3 4.5 5.2 4.5 2.3 0 3.8-2 3.8-4.5s-1.5-4.5-3.8-4.5c-2.2 0-3.7 2.2-5.2 4.5-1.5 2.3-3 4.5-5.2 4.5Z"],
            1.75,
            size,
            color,
        ),
        HarnessKey::Kiro => stroke_paths(
            &[
                "M5.5 19.5V11a6.5 6.5 0 0 1 13 0v8.5l-3.25-2.3-3.25 2.3-3.25-2.3L5.5 19.5Z",
                "M9.75 10v2",
                "M14.25 10v2",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Goose => stroke_paths(
            &["M4 7.5 7.5 6.5a2.2 2.2 0 0 1 2.8 2.1v4.4h3.2c2.8 0 5 1 6.5 2.5-1.5 2-4 3-7.5 3H10a3.5 3.5 0 0 1-3.2-4.9l1.4-3.1Z"],
            1.75,
            size,
            color,
        ),
        HarnessKey::Cline => stroke_paths(
            &[
                "M12 3.5v3",
                "M8 6.5 H16 A3.5 3.5 0 0 1 19.5 10 V16 A3.5 3.5 0 0 1 16 19.5 H8 A3.5 3.5 0 0 1 4.5 16 V10 A3.5 3.5 0 0 1 8 6.5 Z",
                "M9.5 11.5v3",
                "M14.5 11.5v3",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Qwen => stroke_paths(
            &["M12 3 19.8 16.5H4.2Z", "M12 21 4.2 7.5h15.6Z"],
            1.75,
            size,
            color,
        ),
        HarnessKey::Kimi => stroke_paths(
            &[
                "M6 5v14",
                "M14.5 5 6 12.5",
                "m9 10 7.5 9",
                "M18.5 4.5v3",
                "M17 6h3",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Pi => stroke_paths(
            &[
                "M3 12 a9 9 0 1 0 18 0 a9 9 0 1 0 -18 0 Z",
                "M7.5 9.5h9",
                "M10 9.5v6.5",
                "M14 9.5v5a1.5 1.5 0 0 0 1.5 1.5",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Deepagents => stroke_paths(
            &[
                "M10 14a4 4 0 0 0 5.7 0l3.3-3.3a4 4 0 0 0-5.7-5.7L11.5 6.8",
                "M14 10a4 4 0 0 0-5.7 0L5 13.3a4 4 0 0 0 5.7 5.7l1.8-1.8",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Factory => stroke_paths(
            &[
                "M8.5 12 a3.5 3.5 0 1 0 7 0 a3.5 3.5 0 1 0 -7 0 Z",
                "M12 3v3",
                "M12 18v3",
                "M3 12h3",
                "M18 12h3",
                "m5.6 5.6 2.1 2.1",
                "m16.3 16.3 2.1 2.1",
                "m18.4 5.6-2.1 2.1",
                "m7.7 16.3-2.1 2.1",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Minimax => stroke_paths(
            &[
                "M4 16v-6",
                "M8 18V6",
                "M12 15V9",
                "M16 18V6",
                "M20 16v-6",
            ],
            1.75,
            size,
            color,
        ),
        HarnessKey::Glm => stroke_paths(&["M5.5 6h13L5.5 18h13", "M9.5 12h5"], 1.75, size, color),
        HarnessKey::Amp => stroke_paths(&["M13.5 3 5.5 13.5H12L10.5 21l8-10.5H12Z"], 1.75, size, color),
        HarnessKey::MonogramA => monogram_glyph(&["M8.5 16.5 12 7.5l3.5 9", "M9.7 13.8h4.6"], size, color),
        HarnessKey::MonogramB => monogram_glyph(
            &[
                "M9 7.5v9h4a2.25 2.25 0 0 0 0-4.5H9",
                "M9 7.5h3.5a2.25 2.25 0 0 1 0 4.5",
            ],
            size,
            color,
        ),
        HarnessKey::MonogramC => monogram_glyph(&["M15.2 9.2a4.2 4.2 0 1 0 0 5.6"], size, color),
        HarnessKey::MonogramD => monogram_glyph(&["M8.5 7.5v9H11a4.5 4.5 0 0 0 0-9H8.5"], size, color),
        HarnessKey::MonogramF => monogram_glyph(&["M15 7.5H9v9", "M9 12h4.8"], size, color),
        HarnessKey::MonogramH => monogram_glyph(&["M9 7.5v9", "M15 7.5v9", "M9 12h6"], size, color),
        HarnessKey::MonogramJ => monogram_glyph(&["M14.5 7.5v6a2.8 2.8 0 0 1-5.3 1.3"], size, color),
        HarnessKey::MonogramK => monogram_glyph(&["M9 7.5v9", "M15 7.5 9 12.5", "m11 11 4.2 5.5"], size, color),
        HarnessKey::MonogramM => monogram_glyph(&["M8 16.5v-9l4 5.5 4-5.5v9"], size, color),
        HarnessKey::MonogramN => monogram_glyph(&["M8.8 16.5v-9l6.4 9v-9"], size, color),
        HarnessKey::MonogramP => monogram_glyph(&["M9 16.5v-9h3.8a2.5 2.5 0 0 1 0 5H9"], size, color),
        HarnessKey::MonogramQ => monogram_glyph(
            &["M12 7.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9Z", "m13.8 14 2.2 2.5"],
            size,
            color,
        ),
        HarnessKey::MonogramS => monogram_glyph(
            &["M15 9.2c-.6-1.1-1.6-1.7-3-1.7-1.8 0-3 1-3 2.2 0 1.4 1.3 1.9 3 2.3 1.7.4 3 .9 3 2.3 0 1.3-1.2 2.2-3 2.2-1.4 0-2.5-.6-3.1-1.7"],
            size,
            color,
        ),
        HarnessKey::MonogramV => monogram_glyph(&["M8.5 7.5 12 16.5l3.5-9"], size, color),
    }
}
