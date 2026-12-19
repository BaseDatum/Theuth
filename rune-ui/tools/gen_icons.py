#!/usr/bin/env python3
"""Generate rune-ui/src/icons.rs from lucide-react SVG node data.

Collects every `lucide-react` import under the directories in rune-ui/CONTRACT.md
(components/chat, components/ui, components/Mark.tsx, components/sidebar, plus
supporting icon tables in lib/project-style.ts, lib/nav.ts, components/link/, App.tsx),
resolves aliases through `lucide-react/dist/esm/lucide-react.mjs`, and emits
`pub fn <snake>(size: f32, color: rune::Color) -> rune::El` using Rune's native
monochrome SVG icon engine (`rune::Icon` + `rune::icon(&RAW, size).color(color)`).
"""

from __future__ import annotations

import json
import math
import pathlib
import re
import subprocess
import sys
from html import escape
from typing import Optional

ROOT = pathlib.Path(__file__).resolve().parents[2]
UI_SRC = ROOT / "crates/desktop/ui/src"
OUT_RS = ROOT / "rune-ui/src/icons.rs"

SCAN_TARGETS = [
    UI_SRC / "components/chat",
    UI_SRC / "components/ui",
    UI_SRC / "components/Mark.tsx",
    UI_SRC / "components/sidebar",
    UI_SRC / "components/decks/DeckPinIcons.ts",
    UI_SRC / "components/link",
    UI_SRC / "components/tiles",
    UI_SRC / "components/status",
    UI_SRC / "components/artifacts",
    UI_SRC / "components/cells",
    UI_SRC / "components/widgets",
    UI_SRC / "components/context-view",
    UI_SRC / "components/media",
    UI_SRC / "components/typst",
    UI_SRC / "components/code",
    UI_SRC / "components/model3d",
    UI_SRC / "components/chatshare",
    UI_SRC / "components/public-share",
    UI_SRC / "components/window",
    UI_SRC / "components/library",
    UI_SRC / "components/vault",
    UI_SRC / "components/webarchive",
    UI_SRC / "components/notes",
    UI_SRC / "components/board",
    UI_SRC / "components/editor",
    UI_SRC / "components/knowledge",
    UI_SRC / "components/notebooks",
    UI_SRC / "components/sources",
    UI_SRC / "components/cloud",
    UI_SRC / "components/meeting",
    UI_SRC / "components/briefs",
    UI_SRC / "components/whiteboard",
    UI_SRC / "components/decks",
    UI_SRC / "components/apps",
    UI_SRC / "lib/project-style.ts",
    UI_SRC / "lib/nav.ts",
    UI_SRC / "App.tsx",
    UI_SRC / "main.tsx",
]

EXTRA_ICONS = [
    "ArchiveRestore",
    "FolderInput",
    "Inbox",
    "Slash",
]

RUST_KEYWORDS = {
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
    "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop",
    "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self",
    "static", "struct", "super", "trait", "true", "type", "unsafe", "use",
    "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield", "gen",
}

ALLOWED_TAGS = {"path", "circle", "ellipse", "line", "polyline", "polygon", "rect"}

PROJECT_ICONS = [
    "Folder", "Briefcase", "Code", "Terminal", "Bug", "Database", "Server",
    "Cloud", "Globe", "Book", "FileText", "MessageSquare", "Mic", "Music",
    "Camera", "Heart", "Star", "Flag", "Zap", "Rocket", "Wrench",
    "FlaskConical", "Shield", "House",
]


def find_lucide_esm() -> pathlib.Path:
    """Locate lucide-react dist/esm, checking local worktree first then git common-dir main worktree."""
    local = ROOT / "crates/desktop/ui/node_modules/lucide-react/dist/esm"
    if local.is_dir():
        return local
    try:
        out = subprocess.check_output(
            ["git", "-C", str(ROOT), "rev-parse", "--git-common-dir"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
        common = (ROOT / out).resolve()
        main_root = common.parent
        candidate = main_root / "crates/desktop/ui/node_modules/lucide-react/dist/esm"
        if candidate.is_dir():
            return candidate
    except Exception:
        pass
    raise FileNotFoundError(
        "Could not locate crates/desktop/ui/node_modules/lucide-react/dist/esm "
        "(checked worktree and main git worktree)."
    )


def pascal_to_snake(name: str) -> str:
    """Convert Lucide PascalCase import name to snake_case matching CONTRACT.md (`Loader2` -> `loader_2`)."""
    s = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", name)
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", s)
    s = re.sub(r"([a-zA-Z])([0-9])", r"\1_\2", s)
    return s.lower()


def rust_fn_ident(snake: str) -> str:
    if snake in RUST_KEYWORDS:
        return f"r#{snake}"
    return snake


def slug_to_const(slug: str) -> str:
    ident = slug.replace("-", "_").upper()
    if ident and ident[0].isdigit():
        ident = "_" + ident
    return ident


def collect_lucide_imports() -> set[str]:
    files: list[pathlib.Path] = []
    for target in SCAN_TARGETS:
        if target.is_file():
            files.append(target)
        elif target.is_dir():
            for p in sorted(target.rglob("*")):
                if p.suffix in (".ts", ".tsx") and not (
                    p.name.endswith(".test.ts") or p.name.endswith(".test.tsx")
                ):
                    files.append(p)

    imp_re = re.compile(
        r"""import\s+(?:type\s+)?\{([^}]+)\}\s+from\s+['"]lucide-react['"]""",
        re.S,
    )
    names: set[str] = set()
    for f in files:
        text = f.read_text(encoding="utf-8")
        for m in imp_re.finditer(text):
            if re.match(r"import\s+type\s*\{", m.group(0)):
                continue
            for part in m.group(1).split(","):
                part = part.strip()
                if not part or part.startswith("type "):
                    continue
                orig = part.split(" as ")[0].strip()
                if orig and orig not in ("LucideIcon", "LucideProps", "Icon"):
                    names.add(orig)
    for extra in EXTRA_ICONS:
        names.add(extra)
    return names


def collect_deck_pin_icons() -> list[tuple[str, str]]:
    """Parse `{ key: '<k>', ..., icon: <Ident>, ... }` entries from DeckPinIcons.ts."""
    path = UI_SRC / "components/decks/DeckPinIcons.ts"
    src = path.read_text(encoding="utf-8")
    # Resolve any `Map as MapIcon` alias in the lucide-react import block.
    alias_map: dict[str, str] = {}
    imp_m = re.search(r"""import\s*\{([^}]+)\}\s*from\s*['"]lucide-react['"]""", src, re.S)
    if imp_m:
        for part in imp_m.group(1).split(","):
            part = part.strip()
            if " as " in part:
                orig, alias = [x.strip() for x in part.split(" as ", 1)]
                alias_map[alias] = orig

    entries: list[tuple[str, str]] = []
    for m in re.finditer(r"""\{\s*key:\s*'([^']+)'[^}]*?icon:\s*([A-Za-z0-9_]+)""", src):
        key = m.group(1)
        ident = m.group(2)
        orig = alias_map.get(ident, ident)
        entries.append((key, orig))
    return entries


def parse_export_map(esm_dir: pathlib.Path) -> dict[str, str]:
    """Build {ExportName: canonical_icon_slug} from lucide-react.mjs."""
    idx = (esm_dir / "lucide-react.mjs").read_text(encoding="utf-8")
    export_map: dict[str, str] = {}
    for m in re.finditer(
        r"""export\s*\{([^}]+)\}\s*from\s*['"]\./icons/([^/'"]+)\.mjs['"]""",
        idx,
    ):
        slug = m.group(2)
        for part in m.group(1).split(","):
            am = re.search(r"default\s+as\s+([A-Za-z0-9_]+)", part)
            if am:
                export_map[am.group(1)] = slug
    return export_map


def extract_node_array(js_src: str) -> Optional[str]:
    m = re.search(r"node:\s*\[", js_src)
    if not m:
        return None
    start = m.end() - 1
    depth = 0
    in_str: Optional[str] = None
    j = start
    while j < len(js_src):
        c = js_src[j]
        if in_str:
            if c == "\\":
                j += 2
                continue
            if c == in_str:
                in_str = None
        else:
            if c in ('"', "'"):
                in_str = c
            elif c == "[":
                depth += 1
            elif c == "]":
                depth -= 1
                if depth == 0:
                    return js_src[start : j + 1]
        j += 1
    return None


def js_array_to_json(s: str) -> str:
    """Quote unquoted JS object keys outside strings so json.loads parses lucide __iconData.node."""
    out: list[str] = []
    i = 0
    n = len(s)
    prev = ""
    while i < n:
        c = s[i]
        if c == '"':
            j = i + 1
            while j < n:
                if s[j] == "\\":
                    j += 2
                elif s[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            out.append(s[i:j])
            prev = '"'
            i = j
        elif prev in ("{", ",") and (c.isalpha() or c == "_"):
            mm = re.match(r"([A-Za-z_][A-Za-z0-9_-]*)(\s*:)", s[i:])
            if mm:
                out.append('"' + mm.group(1) + '"' + mm.group(2))
                prev = ":"
                i += len(mm.group(0))
                continue
            out.append(c)
            prev = c
            i += 1
        else:
            out.append(c)
            if not c.isspace():
                prev = c
            i += 1
    return "".join(out)


def load_icon_nodes(esm_dir: pathlib.Path, slug: str, seen: tuple[str, ...] = ()) -> tuple[str, list[tuple[str, dict[str, str]]]]:
    """Read an icon's [tag, attrs] list from dist/esm/icons/<slug>.mjs, following re-exports."""
    if slug in seen:
        raise ValueError(f"Circular lucide re-export: {' -> '.join(seen + (slug,))}")
    path = esm_dir / "icons" / f"{slug}.mjs"
    if not path.is_file():
        raise FileNotFoundError(f"Missing lucide icon file: {path}")
    src = path.read_text(encoding="utf-8")
    arr = extract_node_array(src)
    if arr is None:
        # Follow alias re-export shim: export { default, __iconData } from './target.mjs';
        rm = re.search(r"""from\s+['"]\./([^/'"]+)\.mjs['"]""", src)
        if rm:
            return load_icon_nodes(esm_dir, rm.group(1), seen + (slug,))
        raise ValueError(f"No __iconData.node found in {path}")
    raw_nodes = json.loads(js_array_to_json(arr))
    nodes: list[tuple[str, dict[str, str]]] = []
    for tag, attrs in raw_nodes:
        if tag not in ALLOWED_TAGS:
            raise ValueError(f"Unsupported SVG tag '{tag}' in lucide icon '{slug}'")
        clean_attrs: dict[str, str] = {}
        for k, v in attrs.items():
            if k == "key":
                continue
            val = str(v)
            # Validate numeric attributes have no NaN/Inf
            if k in ("cx", "cy", "r", "rx", "ry", "x", "y", "width", "height", "x1", "y1", "x2", "y2"):
                fv = float(val)
                if not math.isfinite(fv):
                    raise ValueError(f"Non-finite attribute {k}={val} in {slug}")
            clean_attrs[k] = val
        nodes.append((tag, clean_attrs))
    if not nodes:
        raise ValueError(f"Empty SVG node list for lucide icon '{slug}'")
    return (slug, nodes)


def nodes_to_svg_body(nodes: list[tuple[str, dict[str, str]]]) -> str:
    """Serialize Lucide nodes inside a 24x24 stroked <g> with round caps & joins."""
    parts = [
        '<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">'
    ]
    for tag, attrs in nodes:
        attr_str = "".join(f' {k}="{escape(v, quote=True)}"' for k, v in attrs.items())
        parts.append(f"<{tag}{attr_str}/>")
    parts.append("</g>")
    return "".join(parts)


def rust_raw_str(s: str) -> str:
    if '"#' not in s:
        return f'r#"{s}"#'
    return f'r##"{s}"##'


def main() -> None:
    esm_dir = find_lucide_esm()
    export_map = parse_export_map(esm_dir)
    imported_names = collect_lucide_imports()

    # Map each imported name -> canonical slug
    resolved_imports: dict[str, str] = {}
    unresolved: list[str] = []
    for name in sorted(imported_names):
        slug = export_map.get(name)
        if slug is None:
            unresolved.append(name)
        else:
            resolved_imports[name] = slug

    if unresolved:
        raise RuntimeError(f"Unresolved lucide-react imports: {', '.join(unresolved)}")

    # Load unique canonical icons
    canonical_data: dict[str, list[tuple[str, dict[str, str]]]] = {}
    for name, slug in list(resolved_imports.items()):
        canon_slug, nodes = load_icon_nodes(esm_dir, slug)
        resolved_imports[name] = canon_slug
        canonical_data[canon_slug] = nodes

    # Build function map: snake_name -> (canon_slug, source_doc)
    fn_map: dict[str, tuple[str, str]] = {}
    for name in sorted(resolved_imports):
        slug = resolved_imports[name]
        snake = pascal_to_snake(name)
        fn_map[snake] = (slug, name)
        # If an import ended with `Icon` (e.g. `PanelLeftIcon`), also provide the base name if absent.
        if name.endswith("Icon") and len(name) > 4:
            base_snake = pascal_to_snake(name[:-4])
            if base_snake not in fn_map:
                fn_map[base_snake] = (slug, f"{name} (alias)")

    lines: list[str] = []
    lines.append("// @generated by rune-ui/tools/gen_icons.py — do not edit by hand.")
    lines.append("// Source: crates/desktop/ui/node_modules/lucide-react (24x24, stroke 2, round caps & joins)")
    lines.append("//         + composer-icons.ts metrics + Mark.tsx ThetaGlyph.")
    lines.append("")
    lines.append("#![allow(dead_code)]")
    lines.append("")
    lines.append("/// Composer icon sizing constants from `components/chat/composer-icons.ts`.")
    lines.append("pub const COMPOSER_ICON_BOX: f32 = 36.0;")
    lines.append("pub const COMPOSER_ICON_BOX_COMPACT: f32 = 32.0;")
    lines.append("pub const COMPOSER_ICON_SIZE: f32 = 18.0;")
    lines.append("pub const COMPOSER_ICON_STROKE: f32 = 2.0;")
    lines.append("")
    lines.append("/// Render a static [`rune::Icon`] at `size` × `size` points tinted with `color`.")
    lines.append("#[inline]")
    lines.append("pub fn render(icon: &'static rune::Icon, size: f32, color: rune::Color) -> rune::El {")
    lines.append("    rune::icon(icon, size).color(color)")
    lines.append("}")
    lines.append("")
    lines.append("/// Static [`rune::Icon`] descriptors (24×24 viewBox, stroke-width 2, round caps & joins).")
    lines.append("///")
    lines.append("/// Use these directly when an API wants `&'static rune::Icon` (e.g. `InlineIcon::glyph`),")
    lines.append("/// or chain `.icon_stroke_scale(stroke / 2.0)` / `.icon_rotation(rad)` on `rune::icon(..)`.")
    lines.append("pub mod raw {")
    lines.append("    use rune::Icon;")
    lines.append("")
    for slug in sorted(canonical_data):
        const_name = slug_to_const(slug)
        body = nodes_to_svg_body(canonical_data[slug])
        lines.append(
            f'    pub static {const_name}: Icon = Icon {{ name: "lucide-{slug}", view: 24.0, body: {rust_raw_str(body)} }};'
        )
    # Non-lucide one-colour 24x24 icon glyph from components/Mark.tsx (`ThetaGlyph` resting pose).
    # Crescent uses evenodd fill (outer r=9.5 at (12,12), inner cutout r=8.35 at (13.1,12), strictly inside)
    # plus the reed-pen bar at 0.55 opacity. Animated / two-colour marks live in the `new-chat` lane.
    theta_body = (
        '<path fill="currentColor" fill-rule="evenodd" '
        'd="M2.5 12a9.5 9.5 0 1 0 19 0a9.5 9.5 0 1 0-19 0Z '
        'M4.75 12a8.35 8.35 0 1 0 16.7 0a8.35 8.35 0 1 0-16.7 0Z"/>'
        '<path fill="currentColor" fill-opacity="0.55" '
        'd="M3.6 11.1H18.4L21.8 12L18.4 12.9H3.6Z"/>'
    )
    lines.append(
        f'    pub static THETA_GLYPH: Icon = Icon {{ name: "theuth-theta-glyph", view: 24.0, body: {rust_raw_str(theta_body)} }};'
    )
    lines.append("}")
    lines.append("")

    for snake in sorted(fn_map):
        slug, doc_name = fn_map[snake]
        const_name = slug_to_const(slug)
        fn_ident = rust_fn_ident(snake)
        lines.append(f"/// Lucide `{doc_name}` (`{slug}`).")
        lines.append("#[inline]")
        lines.append(f"pub fn {fn_ident}(size: f32, color: rune::Color) -> rune::El {{")
        lines.append(f"    render(&raw::{const_name}, size, color)")
        lines.append("}")
        lines.append("")
        # For escaped Rust keywords (e.g. `r#box`), also offer `<name>_icon` alias if unused.
        if fn_ident.startswith("r#"):
            alias = f"{snake}_icon"
            if alias not in fn_map:
                lines.append(f"/// Unescaped alias for [`{fn_ident}`] (Lucide `{doc_name}`).")
                lines.append("#[inline]")
                lines.append(f"pub fn {alias}(size: f32, color: rune::Color) -> rune::El {{")
                lines.append(f"    render(&raw::{const_name}, size, color)")
                lines.append("}")
                lines.append("")

    lines.append("/// One-colour theuth crescent + reed-pen icon on the 24-unit grid (`components/Mark.tsx` `ThetaGlyph`, static pose).")
    lines.append("#[inline]")
    lines.append("pub fn theta_glyph(size: f32, color: rune::Color) -> rune::El {")
    lines.append("    render(&raw::THETA_GLYPH, size, color)")
    lines.append("}")
    lines.append("")
    lines.append("/// Resolve an allow-listed project icon key (`lib/project-style.ts` `iconFor`), falling back to `folder`.")
    lines.append("pub fn project_icon(name: Option<&str>, size: f32, color: rune::Color) -> rune::El {")
    lines.append("    match name.unwrap_or_default() {")
    for pname in PROJECT_ICONS:
        snake = pascal_to_snake(pname)
        fn_ident = rust_fn_ident(snake)
        lines.append(f'        "{pname}" => {fn_ident}(size, color),')
    lines.append("        _ => folder(size, color),")
    lines.append("    }")
    lines.append("}")
    lines.append("")

    lines.append("/// Resolve a normalized kebab-case Deck pin icon key (`DeckPinIcons.ts` `DECK_PIN_ICONS`), falling back to `layout_dashboard`.")
    lines.append("pub fn deck_pin_icon(normalized_key: &str, size: f32, color: rune::Color) -> rune::El {")
    lines.append("    match normalized_key {")
    deck_pin_entries = collect_deck_pin_icons()
    seen_keys: set[str] = set()
    for dkey, dname in deck_pin_entries:
        if dkey in seen_keys:
            continue
        seen_keys.add(dkey)
        snake = pascal_to_snake(dname)
        fn_ident = rust_fn_ident(snake)
        lines.append(f'        "{dkey}" => {fn_ident}(size, color),')
    # Defensive aliases used in existing callers / lucide renames
    lines.append('        "triangle-alert" => alert_triangle(size, color),')
    lines.append('        "square-check" => check_square(size, color),')
    lines.append('        "alert-circle" => circle_alert(size, color),')
    lines.append('        "link2" => link_2(size, color),')
    lines.append("        _ => layout_dashboard(size, color),")
    lines.append("    }")
    lines.append("}")
    lines.append("")

    OUT_RS.parent.mkdir(parents=True, exist_ok=True)
    OUT_RS.write_text("\n".join(lines), encoding="utf-8")

    print(
        f"Wrote {OUT_RS} ({len(lines)} lines): {len(canonical_data)} unique lucide icons, "
        f"{len(fn_map)} lucide functions + theta_glyph + project_icon + deck_pin_icon({len(seen_keys)}) (resolved from {len(imported_names)} imports)"
    )


if __name__ == "__main__":
    main()
