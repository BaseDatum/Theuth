//! Fast, non-blocking, context-aware Typst completion engine.
//!
//! Inspects the Typst syntactic context at the cursor (markup `#` call, code expression,
//! `#set`/`#show` target or named parameters, `$...$` math mode, `@label` reference, or
//! `#import "@..."` package spec) and combines built-in Typst catalog items with symbols
//! (`#let` bindings/functions) and `<label>` targets extracted from the document source.

use std::collections::HashSet;
use std::ops::Range;

use crate::typst_doc::text::snap_char_boundary;

/// Kind of completion candidate returned by [`crate::typst_doc::TypstDoc::completions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompletionKind {
    Function,
    Keyword,
    Symbol,
    Param,
    Label,
    Package,
    Type,
    Constant,
}

/// One Typst completion item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub apply: String,
    pub detail: Option<String>,
    pub kind: CompletionKind,
    /// Byte range in `source` to replace when inserting `apply`.
    pub replace_range: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Context<'a> {
    /// Inside `$...$` math mode.
    Math,
    /// Typing `@prefix` to reference a `<label>` or bibliography entry.
    Label,
    /// Typing inside `#import "@..."` package string.
    Package,
    /// After `#set ` or `#show ` expecting an element target name.
    SetShowTarget,
    /// Inside `#set <elem>(...)` or `#<elem>(...)` expecting a named parameter.
    NamedParam(&'a str),
    /// After `#` in markup or inside a code block (`#{ ... }`, `#let ...`, etc.).
    Code,
    /// Plain markup with no `#` / `@` trigger.
    Markup,
}

struct Entry {
    label: &'static str,
    apply: &'static str,
    detail: &'static str,
    kind: CompletionKind,
}

const KEYWORDS: &[Entry] = &[
    Entry { label: "let", apply: "let ", detail: "Bind a variable or function", kind: CompletionKind::Keyword },
    Entry { label: "set", apply: "set ", detail: "Configure default element styles", kind: CompletionKind::Keyword },
    Entry { label: "show", apply: "show ", detail: "Transform matching elements", kind: CompletionKind::Keyword },
    Entry { label: "import", apply: "import ", detail: "Import from a file or package", kind: CompletionKind::Keyword },
    Entry { label: "include", apply: "include ", detail: "Include another Typst file", kind: CompletionKind::Keyword },
    Entry { label: "if", apply: "if ", detail: "Conditional expression", kind: CompletionKind::Keyword },
    Entry { label: "else", apply: "else ", detail: "Alternative branch", kind: CompletionKind::Keyword },
    Entry { label: "for", apply: "for ", detail: "Loop over an iterable", kind: CompletionKind::Keyword },
    Entry { label: "while", apply: "while ", detail: "Loop while condition holds", kind: CompletionKind::Keyword },
    Entry { label: "return", apply: "return ", detail: "Return from a function", kind: CompletionKind::Keyword },
    Entry { label: "context", apply: "context ", detail: "Evaluate with layout context", kind: CompletionKind::Keyword },
    Entry { label: "break", apply: "break", detail: "Exit enclosing loop", kind: CompletionKind::Keyword },
    Entry { label: "continue", apply: "continue", detail: "Skip to next loop iteration", kind: CompletionKind::Keyword },
    Entry { label: "none", apply: "none", detail: "Absence of a value", kind: CompletionKind::Constant },
    Entry { label: "auto", apply: "auto", detail: "Smart default value", kind: CompletionKind::Constant },
    Entry { label: "true", apply: "true", detail: "Boolean true", kind: CompletionKind::Constant },
    Entry { label: "false", apply: "false", detail: "Boolean false", kind: CompletionKind::Constant },
];

const FUNCTIONS: &[Entry] = &[
    Entry { label: "page", apply: "page(", detail: "Configure page size, margins, header & footer", kind: CompletionKind::Function },
    Entry { label: "text", apply: "text(", detail: "Style font, size, weight, and fill", kind: CompletionKind::Function },
    Entry { label: "par", apply: "par(", detail: "Paragraph spacing, leading, and justification", kind: CompletionKind::Function },
    Entry { label: "heading", apply: "heading(", detail: "Section heading", kind: CompletionKind::Function },
    Entry { label: "align", apply: "align(", detail: "Align content horizontally/vertically", kind: CompletionKind::Function },
    Entry { label: "table", apply: "table(", detail: "Arrange content in rows and columns", kind: CompletionKind::Function },
    Entry { label: "grid", apply: "grid(", detail: "Layout grid of tracks and cells", kind: CompletionKind::Function },
    Entry { label: "figure", apply: "figure(", detail: "Captioned figure or table", kind: CompletionKind::Function },
    Entry { label: "image", apply: "image(", detail: "Embed PNG, JPEG, GIF, or SVG", kind: CompletionKind::Function },
    Entry { label: "block", apply: "block(", detail: "Block-level container", kind: CompletionKind::Function },
    Entry { label: "box", apply: "box(", detail: "Inline-level container", kind: CompletionKind::Function },
    Entry { label: "rect", apply: "rect(", detail: "Rectangle shape", kind: CompletionKind::Function },
    Entry { label: "circle", apply: "circle(", detail: "Circle shape", kind: CompletionKind::Function },
    Entry { label: "ellipse", apply: "ellipse(", detail: "Ellipse shape", kind: CompletionKind::Function },
    Entry { label: "line", apply: "line(", detail: "Straight line segment", kind: CompletionKind::Function },
    Entry { label: "polygon", apply: "polygon(", detail: "Closed polygon shape", kind: CompletionKind::Function },
    Entry { label: "curve", apply: "curve(", detail: "Vector curve path", kind: CompletionKind::Function },
    Entry { label: "stack", apply: "stack(", detail: "Arrange items along an axis", kind: CompletionKind::Function },
    Entry { label: "columns", apply: "columns(", detail: "Multi-column layout", kind: CompletionKind::Function },
    Entry { label: "pad", apply: "pad(", detail: "Add spacing around content", kind: CompletionKind::Function },
    Entry { label: "place", apply: "place(", detail: "Place content floating at alignment", kind: CompletionKind::Function },
    Entry { label: "move", apply: "move(", detail: "Offset content by dx, dy", kind: CompletionKind::Function },
    Entry { label: "scale", apply: "scale(", detail: "Scale content", kind: CompletionKind::Function },
    Entry { label: "rotate", apply: "rotate(", detail: "Rotate content by angle", kind: CompletionKind::Function },
    Entry { label: "hide", apply: "hide(", detail: "Reserve space without drawing", kind: CompletionKind::Function },
    Entry { label: "pagebreak", apply: "pagebreak()", detail: "Start a new page", kind: CompletionKind::Function },
    Entry { label: "colbreak", apply: "colbreak()", detail: "Start a new column", kind: CompletionKind::Function },
    Entry { label: "v", apply: "v(", detail: "Vertical spacing", kind: CompletionKind::Function },
    Entry { label: "h", apply: "h(", detail: "Horizontal spacing", kind: CompletionKind::Function },
    Entry { label: "outline", apply: "outline()", detail: "Table of contents", kind: CompletionKind::Function },
    Entry { label: "bibliography", apply: "bibliography(", detail: "Render bibliography from BibLaTeX/Hayagriva", kind: CompletionKind::Function },
    Entry { label: "cite", apply: "cite(", detail: "Cite a bibliography entry", kind: CompletionKind::Function },
    Entry { label: "ref", apply: "ref(", detail: "Reference a label", kind: CompletionKind::Function },
    Entry { label: "link", apply: "link(", detail: "Hyperlink to URL or label", kind: CompletionKind::Function },
    Entry { label: "footnote", apply: "footnote[", detail: "Page footnote", kind: CompletionKind::Function },
    Entry { label: "quote", apply: "quote(", detail: "Block or inline quotation", kind: CompletionKind::Function },
    Entry { label: "raw", apply: "raw(", detail: "Code or verbatim text block", kind: CompletionKind::Function },
    Entry { label: "list", apply: "list(", detail: "Bullet list", kind: CompletionKind::Function },
    Entry { label: "enum", apply: "enum(", detail: "Numbered list", kind: CompletionKind::Function },
    Entry { label: "terms", apply: "terms(", detail: "Term definition list", kind: CompletionKind::Function },
    Entry { label: "strong", apply: "strong[", detail: "Bold emphasis", kind: CompletionKind::Function },
    Entry { label: "emph", apply: "emph[", detail: "Italic emphasis", kind: CompletionKind::Function },
    Entry { label: "underline", apply: "underline[", detail: "Underlined text", kind: CompletionKind::Function },
    Entry { label: "strike", apply: "strike[", detail: "Strikethrough text", kind: CompletionKind::Function },
    Entry { label: "overline", apply: "overline[", detail: "Overlined text", kind: CompletionKind::Function },
    Entry { label: "highlight", apply: "highlight(", detail: "Highlight text background", kind: CompletionKind::Function },
    Entry { label: "smallcaps", apply: "smallcaps[", detail: "Small capitals", kind: CompletionKind::Function },
    Entry { label: "sub", apply: "sub[", detail: "Subscript", kind: CompletionKind::Function },
    Entry { label: "super", apply: "super[", detail: "Superscript", kind: CompletionKind::Function },
    Entry { label: "numbering", apply: "numbering(", detail: "Format numbers with pattern", kind: CompletionKind::Function },
    Entry { label: "counter", apply: "counter(", detail: "Document or element counter", kind: CompletionKind::Function },
    Entry { label: "state", apply: "state(", detail: "Stateful value across document", kind: CompletionKind::Function },
    Entry { label: "metadata", apply: "metadata(", detail: "Invisible queryable metadata", kind: CompletionKind::Function },
    Entry { label: "document", apply: "document(", detail: "Document metadata (title, author)", kind: CompletionKind::Function },
    Entry { label: "lorem", apply: "lorem(", detail: "Placeholder Latin words", kind: CompletionKind::Function },
    Entry { label: "json", apply: "json(", detail: "Read and parse JSON file", kind: CompletionKind::Function },
    Entry { label: "csv", apply: "csv(", detail: "Read and parse CSV file", kind: CompletionKind::Function },
    Entry { label: "yaml", apply: "yaml(", detail: "Read and parse YAML file", kind: CompletionKind::Function },
    Entry { label: "toml", apply: "toml(", detail: "Read and parse TOML file", kind: CompletionKind::Function },
    Entry { label: "read", apply: "read(", detail: "Read file as string or bytes", kind: CompletionKind::Function },
    Entry { label: "rgb", apply: "rgb(", detail: "Create sRGB color", kind: CompletionKind::Function },
    Entry { label: "luma", apply: "luma(", detail: "Create grayscale color", kind: CompletionKind::Function },
    Entry { label: "oklch", apply: "oklch(", detail: "Create OKLCH perceptual color", kind: CompletionKind::Function },
    Entry { label: "calc", apply: "calc.", detail: "Math calculation module", kind: CompletionKind::Symbol },
    Entry { label: "math", apply: "math.", detail: "Math functions module", kind: CompletionKind::Symbol },
    Entry { label: "sym", apply: "sym.", detail: "Named Unicode symbols", kind: CompletionKind::Symbol },
    Entry { label: "sys", apply: "sys.", detail: "System info & inputs", kind: CompletionKind::Symbol },
    Entry { label: "slide", apply: "slide[", detail: "@theuth/slides slide frame", kind: CompletionKind::Function },
    Entry { label: "note", apply: "note[", detail: "@theuth/slides presenter note", kind: CompletionKind::Function },
];

const PACKAGES: &[Entry] = &[
    Entry { label: "@theuth/theme:0.1.0", apply: "@theuth/theme:0.1.0", detail: "Theuth active light/dark theme tokens", kind: CompletionKind::Package },
    Entry { label: "@theuth/slides:0.1.0", apply: "@theuth/slides:0.1.0", detail: "Theuth slide deck layout & presenter notes", kind: CompletionKind::Package },
    Entry { label: "@preview/cetz:0.3.4", apply: "@preview/cetz:0.3.4", detail: "Canvas drawing & plotting (CeTZ)", kind: CompletionKind::Package },
    Entry { label: "@preview/fletcher:0.5.7", apply: "@preview/fletcher:0.5.7", detail: "Commutative & node-edge diagrams", kind: CompletionKind::Package },
    Entry { label: "@preview/codly:1.3.0", apply: "@preview/codly:1.3.0", detail: "Styled code blocks with line numbers", kind: CompletionKind::Package },
    Entry { label: "@preview/touying:0.6.1", apply: "@preview/touying:0.6.1", detail: "Presentation slides framework", kind: CompletionKind::Package },
];

const MATH_ITEMS: &[Entry] = &[
    Entry { label: "frac", apply: "frac(", detail: "Fraction a / b", kind: CompletionKind::Function },
    Entry { label: "sqrt", apply: "sqrt(", detail: "Square root", kind: CompletionKind::Function },
    Entry { label: "root", apply: "root(", detail: "Nth root", kind: CompletionKind::Function },
    Entry { label: "sum", apply: "sum", detail: "∑ Summation", kind: CompletionKind::Symbol },
    Entry { label: "product", apply: "product", detail: "∏ Product", kind: CompletionKind::Symbol },
    Entry { label: "integral", apply: "integral", detail: "∫ Integral", kind: CompletionKind::Symbol },
    Entry { label: "lim", apply: "lim", detail: "Limit operator", kind: CompletionKind::Function },
    Entry { label: "vec", apply: "vec(", detail: "Column vector", kind: CompletionKind::Function },
    Entry { label: "mat", apply: "mat(", detail: "Matrix", kind: CompletionKind::Function },
    Entry { label: "cases", apply: "cases(", detail: "Piecewise cases", kind: CompletionKind::Function },
    Entry { label: "hat", apply: "hat(", detail: "Circumflex accent", kind: CompletionKind::Function },
    Entry { label: "tilde", apply: "tilde(", detail: "Tilde accent", kind: CompletionKind::Function },
    Entry { label: "overline", apply: "overline(", detail: "Overline bar", kind: CompletionKind::Function },
    Entry { label: "underline", apply: "underline(", detail: "Underline bar", kind: CompletionKind::Function },
    Entry { label: "bb", apply: "bb(", detail: "Blackboard bold (ℝ, ℕ, ℤ)", kind: CompletionKind::Function },
    Entry { label: "cal", apply: "cal(", detail: "Calligraphic style", kind: CompletionKind::Function },
    Entry { label: "bold", apply: "bold(", detail: "Bold math", kind: CompletionKind::Function },
    Entry { label: "upright", apply: "upright(", detail: "Upright math", kind: CompletionKind::Function },
    Entry { label: "op", apply: "op(", detail: "Custom math operator", kind: CompletionKind::Function },
    Entry { label: "limits", apply: "limits(", detail: "Place scripts above/below", kind: CompletionKind::Function },
    Entry { label: "dif", apply: "dif", detail: "Differential d", kind: CompletionKind::Symbol },
    Entry { label: "infinity", apply: "infinity", detail: "∞ Infinity", kind: CompletionKind::Symbol },
    Entry { label: "partial", apply: "partial", detail: "∂ Partial derivative", kind: CompletionKind::Symbol },
    Entry { label: "nabla", apply: "nabla", detail: "∇ Nabla / gradient", kind: CompletionKind::Symbol },
    Entry { label: "forall", apply: "forall", detail: "∀ For all", kind: CompletionKind::Symbol },
    Entry { label: "exists", apply: "exists", detail: "∃ There exists", kind: CompletionKind::Symbol },
    Entry { label: "in", apply: "in", detail: "∈ Element of", kind: CompletionKind::Symbol },
    Entry { label: "subset", apply: "subset", detail: "⊂ Subset", kind: CompletionKind::Symbol },
    Entry { label: "union", apply: "union", detail: "∪ Set union", kind: CompletionKind::Symbol },
    Entry { label: "inter", apply: "inter", detail: "∩ Set intersection", kind: CompletionKind::Symbol },
    Entry { label: "approx", apply: "approx", detail: "≈ Approximately equal", kind: CompletionKind::Symbol },
    Entry { label: "equiv", apply: "equiv", detail: "≡ Equivalent", kind: CompletionKind::Symbol },
    Entry { label: "times", apply: "times", detail: "× Multiplication", kind: CompletionKind::Symbol },
    Entry { label: "dot", apply: "dot", detail: "· Centered dot", kind: CompletionKind::Symbol },
    Entry { label: "plus.minus", apply: "plus.minus", detail: "± Plus-minus", kind: CompletionKind::Symbol },
    Entry { label: "arrow.r", apply: "arrow.r", detail: "→ Right arrow", kind: CompletionKind::Symbol },
    Entry { label: "arrow.r.double", apply: "arrow.r.double", detail: "⇒ Implies", kind: CompletionKind::Symbol },
    Entry { label: "alpha", apply: "alpha", detail: "α Greek alpha", kind: CompletionKind::Symbol },
    Entry { label: "beta", apply: "beta", detail: "β Greek beta", kind: CompletionKind::Symbol },
    Entry { label: "gamma", apply: "gamma", detail: "γ Greek gamma", kind: CompletionKind::Symbol },
    Entry { label: "delta", apply: "delta", detail: "δ Greek delta", kind: CompletionKind::Symbol },
    Entry { label: "epsilon", apply: "epsilon", detail: "ε Greek epsilon", kind: CompletionKind::Symbol },
    Entry { label: "theta", apply: "theta", detail: "θ Greek theta", kind: CompletionKind::Symbol },
    Entry { label: "lambda", apply: "lambda", detail: "λ Greek lambda", kind: CompletionKind::Symbol },
    Entry { label: "mu", apply: "mu", detail: "μ Greek mu", kind: CompletionKind::Symbol },
    Entry { label: "pi", apply: "pi", detail: "π Greek pi", kind: CompletionKind::Symbol },
    Entry { label: "sigma", apply: "sigma", detail: "σ Greek sigma", kind: CompletionKind::Symbol },
    Entry { label: "tau", apply: "tau", detail: "τ Greek tau", kind: CompletionKind::Symbol },
    Entry { label: "phi", apply: "phi", detail: "φ Greek phi", kind: CompletionKind::Symbol },
    Entry { label: "omega", apply: "omega", detail: "ω Greek omega", kind: CompletionKind::Symbol },
    Entry { label: "Delta", apply: "Delta", detail: "Δ Capital delta", kind: CompletionKind::Symbol },
    Entry { label: "Gamma", apply: "Gamma", detail: "Γ Capital gamma", kind: CompletionKind::Symbol },
    Entry { label: "Lambda", apply: "Lambda", detail: "Λ Capital lambda", kind: CompletionKind::Symbol },
    Entry { label: "Omega", apply: "Omega", detail: "Ω Capital omega", kind: CompletionKind::Symbol },
    Entry { label: "Sigma", apply: "Sigma", detail: "Σ Capital sigma", kind: CompletionKind::Symbol },
    Entry { label: "Theta", apply: "Theta", detail: "Θ Capital theta", kind: CompletionKind::Symbol },
];

fn params_for(func: &str) -> &'static [(&'static str, &'static str)] {
    match func {
        "page" => &[
            ("paper", "Paper preset (\"a4\", \"us-letter\", \"presentation-16-9\")"),
            ("width", "Page width (length or auto)"),
            ("height", "Page height (length or auto)"),
            ("flipped", "Landscape orientation (bool)"),
            ("margin", "Page margins (length or dict)"),
            ("fill", "Page background fill color"),
            ("header", "Running page header content"),
            ("footer", "Running page footer content"),
            ("numbering", "Page numbering format (e.g. \"1 / 1\")"),
            ("columns", "Number of columns"),
        ],
        "text" => &[
            ("font", "Font family name or fallback array"),
            ("size", "Font size (e.g. 11pt)"),
            ("fill", "Text color"),
            ("weight", "Font weight (\"regular\", \"medium\", \"bold\", 100..900)"),
            ("style", "Font style (\"normal\", \"italic\", \"oblique\")"),
            ("tracking", "Letter spacing (length)"),
            ("lang", "ISO 639 language code (\"en\", \"de\", …)"),
            ("hyphenate", "Enable hyphenation (bool or auto)"),
        ],
        "par" => &[
            ("leading", "Line spacing (length)"),
            ("spacing", "Space between paragraphs (length)"),
            ("justify", "Justify paragraph lines (bool)"),
            ("first-line-indent", "First line indentation"),
            ("hanging-indent", "Hanging indentation"),
        ],
        "heading" => &[
            ("level", "Heading depth (1, 2, …)"),
            ("numbering", "Heading numbering pattern (e.g. \"1.1\")"),
            ("outlined", "Include in outline (bool)"),
            ("supplement", "Cross-reference supplement"),
        ],
        "table" | "grid" => &[
            ("columns", "Column track sizes (int or tuple)"),
            ("rows", "Row track sizes"),
            ("gutter", "Gap between tracks"),
            ("column-gutter", "Horizontal gap between columns"),
            ("row-gutter", "Vertical gap between rows"),
            ("align", "Cell alignment"),
            ("fill", "Cell fill color or function"),
            ("stroke", "Cell border stroke"),
            ("inset", "Cell inner padding"),
        ],
        "figure" => &[
            ("caption", "Figure caption content"),
            ("placement", "Float placement (none, auto, top, bottom)"),
            ("kind", "Figure kind (auto, image, table, raw)"),
            ("supplement", "Cross-reference prefix"),
            ("gap", "Gap between body and caption"),
        ],
        "image" => &[
            ("width", "Rendered image width"),
            ("height", "Rendered image height"),
            ("alt", "Alternative text description"),
            ("fit", "Aspect fit (\"cover\", \"contain\", \"stretch\")"),
        ],
        "block" | "box" | "rect" => &[
            ("width", "Container width"),
            ("height", "Container height"),
            ("fill", "Background fill"),
            ("stroke", "Border stroke"),
            ("radius", "Corner radius"),
            ("inset", "Inner padding"),
            ("outset", "Outer expansion"),
            ("breakable", "Allow page breaks inside (bool)"),
        ],
        _ => &[],
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_label_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.')
}

/// Detect whether `cursor` sits inside `$...$` math mode (ignoring escaped `\$`, comments, strings,
/// and raw backtick spans).
fn is_in_math(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    let mut i = 0;
    let mut in_math = false;
    let mut in_string = false;
    let mut block_comment = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if block_comment > 0 {
            if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
                block_comment += 1;
                i += 2;
                continue;
            }
            if i + 1 < bytes.len() && b == b'*' && bytes[i + 1] == b'/' {
                block_comment -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            block_comment = 1;
            i += 2;
            continue;
        }
        if b == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let fence = i - start;
            let mut run = 0;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    run += 1;
                    if run == fence {
                        i += 1;
                        break;
                    }
                } else {
                    run = 0;
                }
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        if b == b'$' {
            in_math = !in_math;
        }
        i += 1;
    }
    in_math
}

/// Find the enclosing function call name if `prefix` is inside `func(..., <cursor>`.
fn enclosing_call_name(prefix: &str) -> Option<&str> {
    let bytes = prefix.as_bytes();
    let mut depth: i32 = 0;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    // Walk backward over whitespace and identifier before `(`.
                    let mut end = i;
                    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
                        end -= 1;
                    }
                    let mut start = end;
                    while start > 0 && is_ident_byte(bytes[start - 1]) {
                        start -= 1;
                    }
                    if start < end {
                        return Some(&prefix[start..end]);
                    }
                    return None;
                }
                depth -= 1;
            }
            b'\n' if depth == 0 => {
                // Allow multi-line call arguments up to 8 lines; keep scanning.
            }
            _ => {}
        }
    }
    None
}

/// Extract user-defined `#let name` and `#let fn(...)` identifiers from `source`.
fn extract_let_bindings(source: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        let is_hash_let = bytes[i] == b'#'
            && bytes[i + 1..].starts_with(b"let")
            && bytes.get(i + 4).is_some_and(u8::is_ascii_whitespace);
        let is_bare_let = !is_hash_let
            && bytes[i..].starts_with(b"let")
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
            && bytes.get(i + 3).is_some_and(u8::is_ascii_whitespace);
        if is_hash_let || is_bare_let {
            let mut j = if is_hash_let { i + 4 } else { i + 3 };
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let start = j;
            while j < bytes.len() && is_ident_byte(bytes[j]) {
                j += 1;
            }
            if j > start && (bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
                // `start..j` contains only ASCII identifier bytes, so slicing `source` is UTF-8 safe.
                let name = &source[start..j];
                let is_fn = bytes.get(j) == Some(&b'(');
                if seen.insert(name.to_owned()) {
                    out.push((name.to_owned(), is_fn));
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Extract `<label>` definitions from `source`.
fn extract_labels(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && is_label_byte(bytes[j]) {
                j += 1;
            }
            if j > start && bytes.get(j) == Some(&b'>') && bytes[start].is_ascii_alphabetic() {
                let label = &source[start..j];
                if seen.insert(label.to_owned()) {
                    out.push(label.to_owned());
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Determine completion context and the byte range of the prefix token being completed.
fn detect_context<'a>(source: &'a str, cursor: usize) -> (Context<'a>, Range<usize>, &'a str) {
    let prefix = &source[..cursor];
    let bytes = prefix.as_bytes();

    // 1. Package import string: `#import "@...`
    if let Some(quote_pos) = prefix.rfind('"') {
        let after_quote = &prefix[quote_pos + 1..];
        if !after_quote.contains('\n') && after_quote.starts_with('@') {
            let before_quote = prefix[..quote_pos].trim_end();
            if before_quote.ends_with("import") || before_quote.ends_with("#import") {
                return (Context::Package, (quote_pos + 1)..cursor, after_quote);
            }
        }
    }

    // 2. Math mode (`$...$`).
    if is_in_math(prefix) {
        let mut start = cursor;
        while start > 0
            && (is_ident_byte(bytes[start - 1]) || bytes[start - 1] == b'.')
        {
            start -= 1;
        }
        return (Context::Math, start..cursor, &prefix[start..cursor]);
    }

    // 3. `@label` reference.
    let mut label_start = cursor;
    while label_start > 0 && is_label_byte(bytes[label_start - 1]) {
        label_start -= 1;
    }
    if label_start > 0 && bytes[label_start - 1] == b'@' {
        return (
            Context::Label,
            label_start..cursor,
            &prefix[label_start..cursor],
        );
    }

    // 4. Current identifier token.
    let mut tok_start = cursor;
    while tok_start > 0 && is_ident_byte(bytes[tok_start - 1]) {
        tok_start -= 1;
    }
    let tok = &prefix[tok_start..cursor];
    let before_tok = &prefix[..tok_start];
    let before_trim = before_tok.trim_end();

    // 5. `#set ` or `#show ` target.
    if before_trim.ends_with("#set")
        || (before_trim.ends_with("set")
            && before_trim
                .strip_suffix("set")
                .is_some_and(|s| s.ends_with('\n') || s.ends_with('{') || s.ends_with(';')))
        || before_trim.ends_with("#show")
    {
        return (Context::SetShowTarget, tok_start..cursor, tok);
    }

    // 6. Named parameter inside `#set page(...)` or `#text(...)`.
    if (before_trim.ends_with('(') || before_trim.ends_with(','))
        && let Some(func) = enclosing_call_name(before_tok)
        && !params_for(func).is_empty()
    {
        return (Context::NamedParam(func), tok_start..cursor, tok);
    }

    // 7. Direct `#` trigger in markup (`#`, `#he`, `#let`).
    if before_tok.ends_with('#') {
        return (Context::Code, tok_start..cursor, tok);
    }

    // 8. Inside a `#let ... =`, `#{ ... }`, or `(...)` code expression.
    if enclosing_call_name(before_tok).is_some()
        || before_trim.ends_with('=')
        || before_trim.ends_with(':')
        || before_trim.ends_with('{')
    {
        return (Context::Code, tok_start..cursor, tok);
    }

    (Context::Markup, tok_start..cursor, tok)
}

fn score_match(candidate: &str, needle: &str) -> Option<u8> {
    if needle.is_empty() {
        return Some(2);
    }
    if candidate.starts_with(needle) {
        return Some(0);
    }
    let cand_lower = candidate.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    if cand_lower.starts_with(&needle_lower) {
        return Some(1);
    }
    if cand_lower.contains(&needle_lower) {
        return Some(3);
    }
    None
}

/// Compute context-aware Typst completions at byte offset `cursor` in `source`.
pub fn completions_at(source: &str, cursor: usize) -> Vec<Completion> {
    let cursor = snap_char_boundary(source, cursor);
    let (ctx, replace_range, needle) = detect_context(source, cursor);

    let mut ranked: Vec<(u8, Completion)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push = |label: String,
                    apply: String,
                    detail: Option<String>,
                    kind: CompletionKind| {
        if let Some(rank) = score_match(&label, needle)
            && seen.insert(label.clone())
        {
            ranked.push((
                rank,
                Completion {
                    label,
                    apply,
                    detail,
                    kind,
                    replace_range: replace_range.clone(),
                },
            ));
        }
    };

    match ctx {
        Context::Package => {
            for e in PACKAGES {
                push(
                    e.label.to_owned(),
                    e.apply.to_owned(),
                    Some(e.detail.to_owned()),
                    e.kind,
                );
            }
        }
        Context::Label => {
            for label in extract_labels(source) {
                push(
                    label.clone(),
                    label,
                    Some("Document label".to_owned()),
                    CompletionKind::Label,
                );
            }
        }
        Context::Math => {
            for e in MATH_ITEMS {
                push(
                    e.label.to_owned(),
                    e.apply.to_owned(),
                    Some(e.detail.to_owned()),
                    e.kind,
                );
            }
            for (name, is_fn) in extract_let_bindings(source) {
                let apply = if is_fn { format!("{name}(") } else { name.clone() };
                push(
                    name,
                    apply,
                    Some("Defined in document".to_owned()),
                    if is_fn {
                        CompletionKind::Function
                    } else {
                        CompletionKind::Symbol
                    },
                );
            }
        }
        Context::NamedParam(func) => {
            for &(param, doc) in params_for(func) {
                push(
                    param.to_owned(),
                    format!("{param}: "),
                    Some(doc.to_owned()),
                    CompletionKind::Param,
                );
            }
        }
        Context::SetShowTarget => {
            for e in FUNCTIONS {
                if e.kind == CompletionKind::Function {
                    push(
                        e.label.to_owned(),
                        e.apply.to_owned(),
                        Some(e.detail.to_owned()),
                        e.kind,
                    );
                }
            }
        }
        Context::Code => {
            for (name, is_fn) in extract_let_bindings(source) {
                let apply = if is_fn { format!("{name}(") } else { name.clone() };
                push(
                    name,
                    apply,
                    Some("Defined in document".to_owned()),
                    if is_fn {
                        CompletionKind::Function
                    } else {
                        CompletionKind::Symbol
                    },
                );
            }
            for e in KEYWORDS {
                push(
                    e.label.to_owned(),
                    e.apply.to_owned(),
                    Some(e.detail.to_owned()),
                    e.kind,
                );
            }
            for e in FUNCTIONS {
                push(
                    e.label.to_owned(),
                    e.apply.to_owned(),
                    Some(e.detail.to_owned()),
                    e.kind,
                );
            }
        }
        Context::Markup => {
            // Only return completions in plain markup if user already typed a prefix
            // or explicitly invoked completion (returns common `#` snippets).
            if needle.is_empty() {
                for e in FUNCTIONS.iter().take(12) {
                    push(
                        format!("#{}", e.label),
                        format!("#{}", e.apply),
                        Some(e.detail.to_owned()),
                        e.kind,
                    );
                }
            }
        }
    }

    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    ranked.into_iter().take(32).map(|(_, c)| c).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_hash_functions_and_user_lets() {
        let src = "#let my_helper(x) = x + 1\n#my";
        let items = completions_at(src, src.len());
        assert!(items.iter().any(|c| c.label == "my_helper" && c.apply == "my_helper("));
        assert_eq!(items[0].replace_range, (src.len() - 2)..src.len());
    }

    #[test]
    fn completes_math_symbols_inside_dollars() {
        let src = "Formula: $al";
        let items = completions_at(src, src.len());
        assert!(items.iter().any(|c| c.label == "alpha" && c.kind == CompletionKind::Symbol));
    }

    #[test]
    fn completes_document_labels_after_at() {
        let src = "= Intro <sec-intro>\nSee @sec";
        let items = completions_at(src, src.len());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "sec-intro");
        assert_eq!(items[0].kind, CompletionKind::Label);
    }

    #[test]
    fn completes_named_params_in_set_page() {
        let src = "#set page(mar";
        let items = completions_at(src, src.len());
        assert!(items.iter().any(|c| c.label == "margin" && c.apply == "margin: "));
    }

    #[test]
    fn completes_theuth_packages_in_import() {
        let src = "#import \"@theu";
        let items = completions_at(src, src.len());
        assert!(items.iter().any(|c| c.label == "@theuth/slides:0.1.0"));
        assert!(items.iter().any(|c| c.label == "@theuth/theme:0.1.0"));
    }

    #[test]
    fn handles_utf8_source_without_panicking() {
        let src = "= Héllo — α + β\n#let _helper(x) = x\n#let accent_var = \"é\"\n#_h";
        let items = completions_at(src, src.len());
        assert!(items.iter().any(|c| c.label == "_helper" && c.apply == "_helper("));
        // Mid-codepoint cursor offset clamps safely.
        let _ = completions_at(src, 4);
    }
}
