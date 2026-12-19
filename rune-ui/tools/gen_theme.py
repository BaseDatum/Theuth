#!/usr/bin/env python3
"""Generate rune-ui/src/theme.rs from crates/desktop/ui/src/styles.css and its local @imports.

Parses :root (light), .dark (dark), @theme blocks, and html[data-glass="on"] /
html[data-glass="on"].dark liquid-glass tunables. Resolves var(), calc(), env(),
oklch()/oklab()/hex/rgb()/rgba()/hsl()/hsla() and CSS Color 5 color-mix(), emitting
exact Rune Color constructors (Color::srgb, Color::srgba, Color::srgb_u8, oklch,
oklcha, Color::from_oklab), f32 metrics, font handles, and Tailwind type ramp helpers.
"""

from __future__ import annotations

import math
import pathlib
import re
import sys
from dataclasses import dataclass
from typing import Optional

ROOT = pathlib.Path(__file__).resolve().parents[2]
STYLES_ENTRY = ROOT / "crates/desktop/ui/src/styles.css"
OUT_RS = ROOT / "rune-ui/src/theme.rs"

REM_PX = 16.0

NAMED_COLORS: dict[str, tuple[int, int, int, float]] = {
    "transparent": (0, 0, 0, 0.0),
    "black": (0, 0, 0, 1.0),
    "white": (255, 255, 255, 1.0),
}


@dataclass(frozen=True)
class ColorVal:
    """Resolved CSS colour with exact linear sRGB [r, g, b], straight alpha, and preferred Rust expr."""

    lin_r: float
    lin_g: float
    lin_b: float
    a: float
    rust_expr: str


def srgb_to_linear(c: float) -> float:
    if c <= 0.04045:
        return c / 12.92
    return ((c + 0.055) / 1.055) ** 2.4


def linear_to_srgb(c: float) -> float:
    c = max(0.0, min(1.0, c))
    if c <= 0.0031308:
        return c * 12.92
    return 1.055 * (c ** (1.0 / 2.4)) - 0.055


def linear_to_oklab(r: float, g: float, b: float) -> tuple[float, float, float]:
    l_ = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b
    m_ = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b
    s_ = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b

    l_c = math.copysign(abs(l_) ** (1.0 / 3.0), l_)
    m_c = math.copysign(abs(m_) ** (1.0 / 3.0), m_)
    s_c = math.copysign(abs(s_) ** (1.0 / 3.0), s_)

    L = 0.2104542553 * l_c + 0.7936177850 * m_c - 0.0040720468 * s_c
    a = 1.9779984951 * l_c - 2.4285922050 * m_c + 0.4505937099 * s_c
    b_ = 0.0259040371 * l_c + 0.7827717662 * m_c - 0.8086757660 * s_c
    return (L, a, b_)


def oklab_to_linear(L: float, a: float, b: float) -> tuple[float, float, float]:
    l_ = L + 0.3963377774 * a + 0.2158037573 * b
    m_ = L - 0.1055613458 * a - 0.0638541728 * b
    s_ = L - 0.0894841775 * a - 1.2914855480 * b

    l = l_ * l_ * l_
    m = m_ * m_ * m_
    s = s_ * s_ * s_

    r = +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s
    g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s
    b_ = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s
    return (max(0.0, min(1.0, r)), max(0.0, min(1.0, g)), max(0.0, min(1.0, b_)))


def fmt_f32(v: float) -> str:
    if abs(v) < 1e-9:
        return "0.0"
    s = f"{v:.6f}".rstrip("0").rstrip(".")
    if "." not in s:
        s += ".0"
    return s


def strip_comments(css: str) -> str:
    """Strip /* ... */ CSS comments while preserving quoted strings (e.g. glob /*.js)."""
    out: list[str] = []
    i = 0
    n = len(css)
    while i < n:
        c = css[i]
        if c in ('"', "'"):
            q = c
            j = i + 1
            while j < n:
                if css[j] == "\\":
                    j += 2
                    continue
                if css[j] == q:
                    j += 1
                    break
                j += 1
            out.append(css[i:j])
            i = j
        elif c == "/" and i + 1 < n and css[i + 1] == "*":
            end = css.find("*/", i + 2)
            if end == -1:
                break
            i = end + 2
        else:
            out.append(c)
            i += 1
    return "".join(out)


def parse_css_blocks(css: str) -> list[tuple[str, str]]:
    """Parse top-level CSS blocks returning [(header, body)], recursing into @layer blocks
    while skipping @media and @supports blocks."""
    css = strip_comments(css)
    blocks: list[tuple[str, str]] = []
    i = 0
    n = len(css)
    while i < n:
        while i < n and css[i].isspace():
            i += 1
        if i >= n:
            break
        start = i
        # Scan until '{' or ';' at top level (respecting strings and parens)
        paren = 0
        in_str: Optional[str] = None
        while i < n:
            c = css[i]
            if in_str:
                if c == "\\":
                    i += 2
                    continue
                if c == in_str:
                    in_str = None
            else:
                if c in ('"', "'"):
                    in_str = c
                elif c == "(":
                    paren += 1
                elif c == ")":
                    paren = max(0, paren - 1)
                elif c == ";" and paren == 0:
                    i += 1
                    break
                elif c == "{" and paren == 0:
                    header = " ".join(css[start:i].split())
                    # Find matching '}'
                    depth = 1
                    j = i + 1
                    s_in: Optional[str] = None
                    while j < n and depth > 0:
                        ch = css[j]
                        if s_in:
                            if ch == "\\":
                                j += 2
                                continue
                            if ch == s_in:
                                s_in = None
                        else:
                            if ch in ('"', "'"):
                                s_in = ch
                            elif ch == "{":
                                depth += 1
                            elif ch == "}":
                                depth -= 1
                        j += 1
                    body = css[i + 1 : j - 1]
                    if header.startswith("@layer "):
                        blocks.extend(parse_css_blocks(body))
                    elif header.startswith(("@media", "@supports", "@keyframes", "@font-face")):
                        pass
                    else:
                        blocks.append((header, body))
                    i = j
                    break
            i += 1
    return blocks


def extract_declarations(body: str) -> list[tuple[str, str]]:
    """Extract top-level `--name: value;` declarations from a block body (ignoring nested blocks)."""
    decls: list[tuple[str, str]] = []
    i = 0
    n = len(body)
    while i < n:
        while i < n and body[i].isspace():
            i += 1
        if i >= n:
            break
        start = i
        paren = 0
        in_str: Optional[str] = None
        while i < n:
            c = body[i]
            if in_str:
                if c == "\\":
                    i += 2
                    continue
                if c == in_str:
                    in_str = None
            else:
                if c in ('"', "'"):
                    in_str = c
                elif c == "(":
                    paren += 1
                elif c == ")":
                    paren = max(0, paren - 1)
                elif c == "{" and paren == 0:
                    # Skip nested block (e.g. @keyframes inside @theme)
                    depth = 1
                    i += 1
                    while i < n and depth > 0:
                        if body[i] == "{":
                            depth += 1
                        elif body[i] == "}":
                            depth -= 1
                        i += 1
                    break
                elif c == ";" and paren == 0:
                    stmt = body[start:i].strip()
                    i += 1
                    if stmt.startswith("--") and ":" in stmt:
                        k, v = stmt.split(":", 1)
                        decls.append((k.strip(), " ".join(v.strip().split())))
                    break
            i += 1
        else:
            stmt = body[start:].strip()
            if stmt.startswith("--") and ":" in stmt:
                k, v = stmt.split(":", 1)
                decls.append((k.strip(), " ".join(v.strip().split())))
    return decls


def load_css_with_imports(entry: pathlib.Path) -> list[tuple[pathlib.Path, str]]:
    """Return [(path, css_text)] for entry and any local ./styles/... @imports."""
    result: list[tuple[pathlib.Path, str]] = []
    seen: set[pathlib.Path] = set()

    def visit(path: pathlib.Path) -> None:
        resolved = path.resolve()
        if resolved in seen:
            return
        seen.add(resolved)
        text = resolved.read_text(encoding="utf-8")
        result.append((resolved, text))
        clean = strip_comments(text)
        for m in re.finditer(r'@import\s+["\']([^"\']+)["\']\s*;', clean):
            target = m.group(1)
            if target.startswith("./") or target.startswith("../"):
                child = (resolved.parent / target).resolve()
                if child.is_file():
                    visit(child)

    visit(entry)
    return result


def split_top_level(s: str, sep: str = ",") -> list[str]:
    parts: list[str] = []
    depth = 0
    in_str: Optional[str] = None
    start = 0
    for i, c in enumerate(s):
        if in_str:
            if c == in_str:
                in_str = None
        else:
            if c in ('"', "'"):
                in_str = c
            elif c == "(":
                depth += 1
            elif c == ")":
                depth -= 1
            elif c == sep and depth == 0:
                parts.append(s[start:i].strip())
                start = i + 1
    parts.append(s[start:].strip())
    return [p for p in parts if p]


def resolve_vars(expr: str, env_vars: dict[str, str], stack: tuple[str, ...] = ()) -> str:
    """Recursively expand var(--name[, fallback]) and env(..., fallback) expressions."""
    out = expr
    # Expand env(name, fallback) -> fallback
    while "env(" in out:
        idx = out.find("env(")
        depth = 0
        j = idx + 3
        while j < len(out):
            if out[j] == "(":
                depth += 1
            elif out[j] == ")":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        inner = out[idx + 4 : j]
        parts = split_top_level(inner, ",")
        repl = parts[1].strip() if len(parts) >= 2 else "0px"
        out = out[:idx] + repl + out[j + 1 :]

    # Expand var(--name[, fallback])
    while "var(" in out:
        idx = out.find("var(")
        depth = 0
        j = idx + 3
        while j < len(out):
            if out[j] == "(":
                depth += 1
            elif out[j] == ")":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        inner = out[idx + 4 : j]
        parts = split_top_level(inner, ",")
        name = parts[0].strip()
        fallback = parts[1].strip() if len(parts) >= 2 else None
        if name in stack:
            raise ValueError(f"Circular CSS var() reference: {' -> '.join(stack + (name,))}")
        if name in env_vars:
            val = resolve_vars(env_vars[name], env_vars, stack + (name,))
        elif fallback is not None:
            val = resolve_vars(fallback, env_vars, stack + (name,))
        else:
            raise KeyError(f"Unresolved CSS variable: {name}")
        out = out[:idx] + val + out[j + 1 :]
    return out


def parse_alpha(s: str) -> float:
    s = s.strip()
    if s.endswith("%"):
        return max(0.0, min(1.0, float(s[:-1]) / 100.0))
    return max(0.0, min(1.0, float(s)))


def parse_angle_deg(s: str) -> float:
    s = s.strip().lower()
    if s.endswith("deg"):
        return float(s[:-3])
    if s.endswith("rad"):
        return math.degrees(float(s[:-3]))
    if s.endswith("grad"):
        return float(s[:-4]) * 0.9
    if s.endswith("turn"):
        return float(s[:-4]) * 360.0
    return float(s)


def hsl_to_srgb(h_deg: float, s_pct: float, l_pct: float) -> tuple[float, float, float]:
    h = (h_deg % 360.0) / 360.0
    s = max(0.0, min(1.0, s_pct))
    l = max(0.0, min(1.0, l_pct))
    if s == 0.0:
        return (l, l, l)

    def hue2rgb(p: float, q: float, t: float) -> float:
        if t < 0.0:
            t += 1.0
        if t > 1.0:
            t -= 1.0
        if t < 1.0 / 6.0:
            return p + (q - p) * 6.0 * t
        if t < 0.5:
            return q
        if t < 2.0 / 3.0:
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0
        return p

    q = l * (1.0 + s) if l < 0.5 else l + s - l * s
    p = 2.0 * l - q
    return (hue2rgb(p, q, h + 1.0 / 3.0), hue2rgb(p, q, h), hue2rgb(p, q, h - 1.0 / 3.0))


def parse_color(expr: str) -> Optional[ColorVal]:
    s = expr.strip()
    low = s.lower()

    if low in NAMED_COLORS:
        r, g, b, a = NAMED_COLORS[low]
        if low == "transparent":
            return ColorVal(0.0, 0.0, 0.0, 0.0, "rune::Color::TRANSPARENT")
        if low == "black":
            return ColorVal(0.0, 0.0, 0.0, 1.0, "rune::Color::BLACK")
        if low == "white":
            return ColorVal(1.0, 1.0, 1.0, 1.0, "rune::Color::WHITE")
        return ColorVal(
            srgb_to_linear(r / 255.0),
            srgb_to_linear(g / 255.0),
            srgb_to_linear(b / 255.0),
            a,
            f"rune::Color::srgb_u8({r}, {g}, {b})",
        )

    # Hex: #rgb, #rgba, #rrggbb, #rrggbbaa
    if s.startswith("#"):
        h = s[1:]
        if not re.fullmatch(r"[0-9a-fA-F]{3}|[0-9a-fA-F]{4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8}", h):
            return None
        if len(h) == 3:
            r, g, b = (int(c * 2, 16) for c in h)
            a = 255
        elif len(h) == 4:
            r, g, b, a = (int(c * 2, 16) for c in h)
        elif len(h) == 6:
            r, g, b = int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16)
            a = 255
        else:
            r, g, b, a = int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16), int(h[6:8], 16)
        lr, lg, lb = srgb_to_linear(r / 255.0), srgb_to_linear(g / 255.0), srgb_to_linear(b / 255.0)
        af = a / 255.0
        if a == 255:
            packed = (r << 16) | (g << 8) | b
            rust = f"rune::Color::srgb(0x{packed:06X})"
        else:
            packed = (r << 24) | (g << 16) | (b << 8) | a
            rust = f"rune::Color::srgba(0x{packed:08X})"
        return ColorVal(lr, lg, lb, af, rust)

    # rgb() / rgba()
    m = re.fullmatch(r"rgba?\((.*)\)", s, flags=re.I)
    if m:
        inner = m.group(1).strip()
        if "," in inner:
            parts = [p.strip() for p in inner.split(",")]
            alpha = parse_alpha(parts[3]) if len(parts) == 4 else 1.0
            ch = parts[:3]
        else:
            if "/" in inner:
                left, right = inner.split("/", 1)
                ch = left.split()
                alpha = parse_alpha(right)
            else:
                ch = inner.split()
                alpha = 1.0
        if len(ch) != 3:
            return None
        vals: list[float] = []
        ints: list[int] = []
        for c in ch:
            if c.endswith("%"):
                f = max(0.0, min(1.0, float(c[:-1]) / 100.0))
                vals.append(f)
                ints.append(round(f * 255.0))
            else:
                fv = max(0.0, min(255.0, float(c)))
                vals.append(fv / 255.0)
                ints.append(round(fv))
        lr, lg, lb = (srgb_to_linear(v) for v in vals)
        r_i, g_i, b_i = ints
        if abs(alpha - 1.0) < 1e-6:
            rust = f"rune::Color::srgb_u8({r_i}, {g_i}, {b_i})"
        else:
            rust = f"rune::Color::srgb_u8({r_i}, {g_i}, {b_i}).alpha({fmt_f32(alpha)})"
        return ColorVal(lr, lg, lb, alpha, rust)

    # hsl() / hsla()
    m = re.fullmatch(r"hsla?\((.*)\)", s, flags=re.I)
    if m:
        inner = m.group(1).strip()
        if "," in inner:
            parts = [p.strip() for p in inner.split(",")]
            alpha = parse_alpha(parts[3]) if len(parts) == 4 else 1.0
            ch = parts[:3]
        else:
            if "/" in inner:
                left, right = inner.split("/", 1)
                ch = left.split()
                alpha = parse_alpha(right)
            else:
                ch = inner.split()
                alpha = 1.0
        if len(ch) != 3:
            return None
        h_deg = parse_angle_deg(ch[0])
        sat = float(ch[1].rstrip("%")) / 100.0
        lit = float(ch[2].rstrip("%")) / 100.0
        sr, sg, sb = hsl_to_srgb(h_deg, sat, lit)
        lr, lg, lb = srgb_to_linear(sr), srgb_to_linear(sg), srgb_to_linear(sb)
        L, oa, ob = linear_to_oklab(lr, lg, lb)
        C = math.hypot(oa, ob)
        H = math.degrees(math.atan2(ob, oa)) % 360.0 if C > 1e-7 else 0.0
        if abs(alpha - 1.0) < 1e-6:
            rust = f"rune::oklch({fmt_f32(L)}, {fmt_f32(C)}, {fmt_f32(H)})"
        else:
            rust = f"rune::oklcha({fmt_f32(L)}, {fmt_f32(C)}, {fmt_f32(H)}, {fmt_f32(alpha)})"
        return ColorVal(lr, lg, lb, alpha, rust)

    # oklch(L C H [/ A]) — emit native rune::oklch / rune::oklcha directly!
    m = re.fullmatch(r"oklch\((.*)\)", s, flags=re.I)
    if m:
        inner = m.group(1).strip()
        if "/" in inner:
            left, right = inner.split("/", 1)
            ch = left.split()
            alpha = parse_alpha(right)
        else:
            ch = inner.split()
            alpha = 1.0
        if len(ch) != 3:
            return None
        L = float(ch[0][:-1]) / 100.0 if ch[0].endswith("%") else float(ch[0])
        C = float(ch[1][:-1]) * 0.004 if ch[1].endswith("%") else float(ch[1])
        H = 0.0 if ch[2].lower() == "none" else parse_angle_deg(ch[2])
        rad = math.radians(H)
        lr, lg, lb = oklab_to_linear(L, C * math.cos(rad), C * math.sin(rad))
        if abs(alpha - 1.0) < 1e-6:
            rust = f"rune::oklch({fmt_f32(L)}, {fmt_f32(C)}, {fmt_f32(H)})"
        else:
            rust = f"rune::oklcha({fmt_f32(L)}, {fmt_f32(C)}, {fmt_f32(H)}, {fmt_f32(alpha)})"
        return ColorVal(lr, lg, lb, alpha, rust)

    # oklab(L a b [/ A]) — emit native rune::Color::from_oklab directly!
    m = re.fullmatch(r"oklab\((.*)\)", s, flags=re.I)
    if m:
        inner = m.group(1).strip()
        if "/" in inner:
            left, right = inner.split("/", 1)
            ch = left.split()
            alpha = parse_alpha(right)
        else:
            ch = inner.split()
            alpha = 1.0
        if len(ch) != 3:
            return None
        L = float(ch[0][:-1]) / 100.0 if ch[0].endswith("%") else float(ch[0])
        oa = float(ch[1][:-1]) * 0.004 if ch[1].endswith("%") else float(ch[1])
        ob = float(ch[2][:-1]) * 0.004 if ch[2].endswith("%") else float(ch[2])
        lr, lg, lb = oklab_to_linear(L, oa, ob)
        rust = f"rune::Color::from_oklab([{fmt_f32(L)}, {fmt_f32(oa)}, {fmt_f32(ob)}, {fmt_f32(alpha)}])"
        return ColorVal(lr, lg, lb, alpha, rust)

    # color-mix(in <space>, <color1> [<p1>%], <color2> [<p2>%])
    m = re.fullmatch(r"color-mix\((.*)\)", s, flags=re.I)
    if m:
        parts = split_top_level(m.group(1), ",")
        if len(parts) != 3:
            return None
        space_m = re.fullmatch(r"in\s+([a-z0-9-]+)(?:\s+(?:shorter|longer|increasing|decreasing)\s+hue)?", parts[0], flags=re.I)
        if not space_m:
            return None
        space = space_m.group(1).lower()

        def split_color_pct(token: str) -> tuple[Optional[ColorVal], Optional[float]]:
            # Percentage may appear before or after the color token
            tok = token.strip()
            pm_end = re.search(r"\s+([0-9.]+)%$", tok)
            if pm_end:
                return parse_color(tok[: pm_end.start()].strip()), float(pm_end.group(1)) / 100.0
            pm_start = re.match(r"^([0-9.]+)%\s+", tok)
            if pm_start:
                return parse_color(tok[pm_start.end() :].strip()), float(pm_start.group(1)) / 100.0
            return parse_color(tok), None

        c1, p1 = split_color_pct(parts[1])
        c2, p2 = split_color_pct(parts[2])
        if c1 is None or c2 is None:
            return None

        # CSS Color 5 §2.1 percentage normalization
        if p1 is None and p2 is None:
            p1, p2 = 0.5, 0.5
        elif p1 is None:
            p1 = 1.0 - p2
        elif p2 is None:
            p2 = 1.0 - p1
        total = p1 + p2
        if total <= 0.0:
            return ColorVal(0.0, 0.0, 0.0, 0.0, "rune::Color::TRANSPARENT")
        alpha_mult = 1.0 if total >= 1.0 else total
        w1 = p1 / total
        w2 = p2 / total

        # Fast exact path: mixing a colour with transparent preserves its exact colour and scales alpha
        if c2.a == 0.0 and c1.a > 0.0:
            new_a = c1.a * w1 * alpha_mult
            return ColorVal(c1.lin_r, c1.lin_g, c1.lin_b, new_a, f"{c1.rust_expr}.alpha({fmt_f32(new_a)})")
        if c1.a == 0.0 and c2.a > 0.0:
            new_a = c2.a * w2 * alpha_mult
            return ColorVal(c2.lin_r, c2.lin_g, c2.lin_b, new_a, f"{c2.rust_expr}.alpha({fmt_f32(new_a)})")

        out_a = (c1.a * w1 + c2.a * w2) * alpha_mult
        if out_a <= 1e-9:
            return ColorVal(0.0, 0.0, 0.0, 0.0, "rune::Color::TRANSPARENT")
        denom = c1.a * w1 + c2.a * w2

        if space in ("oklab", "oklch"):
            L1, a1, b1 = linear_to_oklab(c1.lin_r, c1.lin_g, c1.lin_b)
            L2, a2, b2 = linear_to_oklab(c2.lin_r, c2.lin_g, c2.lin_b)
            L = (L1 * c1.a * w1 + L2 * c2.a * w2) / denom
            oa = (a1 * c1.a * w1 + a2 * c2.a * w2) / denom
            ob = (b1 * c1.a * w1 + b2 * c2.a * w2) / denom
            lr, lg, lb = oklab_to_linear(L, oa, ob)
            rust = f"rune::Color::from_oklab([{fmt_f32(L)}, {fmt_f32(oa)}, {fmt_f32(ob)}, {fmt_f32(out_a)}])"
            return ColorVal(lr, lg, lb, out_a, rust)
        elif space == "srgb":
            sr1, sg1, sb1 = linear_to_srgb(c1.lin_r), linear_to_srgb(c1.lin_g), linear_to_srgb(c1.lin_b)
            sr2, sg2, sb2 = linear_to_srgb(c2.lin_r), linear_to_srgb(c2.lin_g), linear_to_srgb(c2.lin_b)
            sr = (sr1 * c1.a * w1 + sr2 * c2.a * w2) / denom
            sg = (sg1 * c1.a * w1 + sg2 * c2.a * w2) / denom
            sb = (sb1 * c1.a * w1 + sb2 * c2.a * w2) / denom
            lr, lg, lb = srgb_to_linear(sr), srgb_to_linear(sg), srgb_to_linear(sb)
            ri, gi, bi = round(sr * 255), round(sg * 255), round(sb * 255)
            rust = (
                f"rune::Color::srgb_u8({ri}, {gi}, {bi})"
                if abs(out_a - 1.0) < 1e-6
                else f"rune::Color::srgb_u8({ri}, {gi}, {bi}).alpha({fmt_f32(out_a)})"
            )
            return ColorVal(lr, lg, lb, out_a, rust)
        elif space == "srgb-linear":
            lr = (c1.lin_r * c1.a * w1 + c2.lin_r * c2.a * w2) / denom
            lg = (c1.lin_g * c1.a * w1 + c2.lin_g * c2.a * w2) / denom
            lb = (c1.lin_b * c1.a * w1 + c2.lin_b * c2.a * w2) / denom
            rust = f"rune::Color {{ r: {fmt_f32(lr)}, g: {fmt_f32(lg)}, b: {fmt_f32(lb)}, a: {fmt_f32(out_a)} }}"
            return ColorVal(lr, lg, lb, out_a, rust)
    return None


def parse_number_px(expr: str) -> Optional[float]:
    """Parse px, rem, %, or calc(...) expressions into an f32 (px for lengths, 0..1 for %)."""
    s = expr.strip()
    if s.startswith("calc(") and s.endswith(")"):
        inner = s[5:-1].strip()
        # Tokenize numbers with optional units and operators +, -, *, /, (, )
        tokens = re.findall(r"[0-9]+(?:\.[0-9]+)?(?:px|rem|em|%)?|[+\-*/()]", inner)
        if not tokens:
            return None
        conv: list[str] = []
        for t in tokens:
            if t in "+-*/()":
                conv.append(t)
            elif t.endswith("rem") or t.endswith("em"):
                conv.append(str(float(t[:-3] if t.endswith("rem") else t[:-2]) * REM_PX))
            elif t.endswith("px"):
                conv.append(str(float(t[:-2])))
            elif t.endswith("%"):
                conv.append(str(float(t[:-1]) / 100.0))
            else:
                conv.append(str(float(t)))
        val = float(eval(" ".join(conv), {"__builtins__": {}}, {}))  # noqa: S307
        return val if math.isfinite(val) else None

    m = re.fullmatch(r"([+-]?(?:\d+\.?\d*|\.\d+))(px|rem|em|%)?", s)
    if not m:
        return None
    val = float(m.group(1))
    unit = m.group(2)
    if unit in ("rem", "em"):
        return val * REM_PX
    if unit == "%":
        return val / 100.0
    return val


def to_snake(var_name: str) -> str:
    name = var_name.lstrip("-")
    name = name.replace("-", "_")
    return name


def main() -> None:
    files = load_css_with_imports(STYLES_ENTRY)

    root_light: dict[str, str] = {}
    root_dark: dict[str, str] = {}
    theme_vars: dict[str, str] = {}
    lg_light: dict[str, str] = {}
    lg_dark: dict[str, str] = {}

    for _path, css in files:
        for header, body in parse_css_blocks(css):
            decls = extract_declarations(body)
            if not decls:
                continue
            selectors = [s.strip() for s in header.split(",")]
            if header.startswith("@theme"):
                for k, v in decls:
                    if k.startswith("--animate-"):
                        continue
                    theme_vars[k] = v
            elif ":root" in selectors:
                for k, v in decls:
                    root_light[k] = v
            elif ".dark" in selectors:
                for k, v in decls:
                    root_dark[k] = v
            elif 'html[data-glass="on"]' in selectors:
                for k, v in decls:
                    if k.startswith("--lg-"):
                        lg_light[k] = v
            elif 'html[data-glass="on"].dark' in selectors:
                for k, v in decls:
                    if k.startswith("--lg-"):
                        lg_dark[k] = v

    # Build combined variable lookup maps for light and dark resolution.
    # Notice: dark inherits all :root variables and overrides with .dark.
    env_light = {**root_light, **lg_light, **theme_vars}
    env_dark = {**root_light, **root_dark, **lg_light, **lg_dark, **theme_vars}

    # Ordered list of fields to emit on Tok: (field_name, field_type, light_rust, dark_rust, css_comment)
    fields: list[tuple[str, str, str, str, str]] = []
    seen_fields: set[str] = set()
    skipped: list[tuple[str, str]] = []

    def add_token(field: str, raw_l: str, raw_d: str, css_name: str) -> None:
        if field in seen_fields:
            return
        res_l = resolve_vars(raw_l, env_light)
        res_d = resolve_vars(raw_d, env_dark)

        # Font variables
        if css_name.startswith("--font-"):
            seen_fields.add(field)
            if css_name == "--font-sans":
                fields.append((field, "rune::Family", "font::SANS", "font::SANS", f"{css_name}: {res_l}"))
            elif css_name == "--font-serif":
                fields.append((field, "rune::Family", "font::SERIF", "font::SERIF", f"{css_name}: {res_l}"))
            elif css_name == "--font-mono":
                fields.append((field, "rune::Family", "font::MONO", "font::MONO", f"{css_name}: {res_l}"))
            else:
                fam = res_l.replace('"', '\\"')
                expr = f'rune::Family::Named("{fam}")'
                fields.append((field, "rune::Family", expr, expr, f"{css_name}: {res_l}"))
            return

        # Try color first
        c_l = parse_color(res_l)
        c_d = parse_color(res_d)
        if c_l is not None and c_d is not None:
            for val in (c_l.lin_r, c_l.lin_g, c_l.lin_b, c_l.a, c_d.lin_r, c_d.lin_g, c_d.lin_b, c_d.a):
                if not math.isfinite(val):
                    raise ValueError(f"Non-finite color channel for {css_name}")
            seen_fields.add(field)
            fields.append((field, "rune::Color", c_l.rust_expr, c_d.rust_expr, f"{css_name}: light={res_l} / dark={res_d}"))
            return

        # Try numeric (px / rem / % / calc)
        n_l = parse_number_px(res_l)
        n_d = parse_number_px(res_d)
        if n_l is not None and n_d is not None:
            if not (math.isfinite(n_l) and math.isfinite(n_d)):
                raise ValueError(f"Non-finite numeric token for {css_name}")
            seen_fields.add(field)
            fields.append((field, "f32", fmt_f32(n_l), fmt_f32(n_d), f"{css_name}: light={res_l} / dark={res_d}"))
            return

        skipped.append((css_name, res_l))

    # 1. All :root / .dark custom properties
    all_root_keys = list(dict.fromkeys(list(root_light.keys()) + list(root_dark.keys())))
    for k in all_root_keys:
        raw_l = root_light[k] if k in root_light else root_dark[k]
        raw_d = root_dark[k] if k in root_dark else root_light[k]
        add_token(to_snake(k), raw_l, raw_d, k)

    # 2. All @theme custom properties (stripping --color- so Tailwind names like `layer_1`, `danger`, `elevated` exist on Tok)
    for k, raw in theme_vars.items():
        if k.startswith("--color-"):
            alias_field = to_snake(k[len("--color-") :])
            add_token(alias_field, raw, raw, k)
        else:
            add_token(to_snake(k), raw, raw, k)

    # Also ensure font_mono is on Tok (Tailwind v4 default monospace stack)
    if "font_mono" not in seen_fields:
        seen_fields.add("font_mono")
        fields.append(("font_mono", "rune::Family", "font::MONO", "font::MONO", "--font-mono (Tailwind v4 default)"))

    # 3. Liquid-glass --lg-* tunables (from @import "./styles/liquid-glass.css")
    all_lg_keys = list(dict.fromkeys(list(lg_light.keys()) + list(lg_dark.keys())))
    for k in all_lg_keys:
        raw_l = lg_light[k] if k in lg_light else lg_dark[k]
        raw_d = lg_dark[k] if k in lg_dark else lg_light[k]
        add_token(to_snake(k), raw_l, raw_d, k)

    # Extract radius values for pub mod radius constants
    field_map = {f[0]: f for f in fields}
    rad_sm = field_map["radius_sm"][2]
    rad_md = field_map["radius_md"][2]
    rad_lg = field_map["radius_lg"][2]
    rad_xl = field_map["radius_xl"][2]

    # Emit Rust source
    lines: list[str] = []
    lines.append("// @generated by rune-ui/tools/gen_theme.py — do not edit by hand.")
    lines.append("// Source: crates/desktop/ui/src/styles.css (+ @import ./styles/liquid-glass.css)")
    lines.append("")
    lines.append("#![allow(dead_code)]")
    lines.append("")
    lines.append("use std::sync::OnceLock;")
    lines.append("")
    lines.append("/// App font handles and bundled font assets.")
    lines.append("///")
    lines.append("/// See `rune-ui/notes/theme.md` for `AppSpec::fonts` / `AppSpec::families` wiring")
    lines.append("/// (and enabling the `woff2` feature on `rune` when bundling `.woff2` files).")
    lines.append("pub mod font {")
    lines.append("    use rune::Family;")
    lines.append("")
    lines.append('    /// Primary UI sans font slot (`--font-sans`: `-apple-system-body, ui-sans-serif, -apple-system, system-ui, "Segoe UI", Helvetica, Arial, sans-serif`).')
    lines.append("    pub const SANS: Family = Family::Sans;")
    lines.append("    /// Monospace font slot (`ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace`).")
    lines.append("    pub const MONO: Family = Family::Mono;")
    lines.append('    /// Editorial serif register (`--font-serif`: `"Newsreader", Georgia, serif`).')
    lines.append('    pub const SERIF: Family = Family::Named("Newsreader, Georgia");')
    lines.append('    /// Bundled variable Inter face (`@fontsource-variable/inter`).')
    lines.append('    pub const INTER: Family = Family::Named("Inter");')
    lines.append("")
    lines.append('    /// Recommended `AppSpec::families` for macOS Tauri parity (`System Font` = San Francisco, `ui-monospace` = SF Mono).')
    lines.append('    pub const FAMILIES: (&str, &str) = ("System Font, Inter", "ui-monospace");')
    lines.append("")
    lines.append("    /// Bundled font bytes copied from `crates/desktop/ui` for `AppSpec::fonts`.")
    lines.append("    /// Note: native WOFF2 decoding requires `features = [\"woff2\"]` on `rune`.")
    lines.append("    pub const FONTS: &[&[u8]] = &[")
    lines.append('        include_bytes!("../assets/fonts/inter-latin-wght-normal.woff2"),')
    lines.append('        include_bytes!("../assets/fonts/inter-latin-ext-wght-normal.woff2"),')
    lines.append('        include_bytes!("../assets/fonts/newsreader-400-600.woff2"),')
    lines.append('        include_bytes!("../assets/fonts/newsreader-400i.woff2"),')
    lines.append("    ];")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind font-weight scale.")
    lines.append("pub mod weight {")
    lines.append("    pub const NORMAL: f32 = 400.0;")
    lines.append("    pub const MEDIUM: f32 = 500.0;")
    lines.append("    pub const SEMIBOLD: f32 = 600.0;")
    lines.append("    pub const BOLD: f32 = 700.0;")
    lines.append("}")
    lines.append("")
    lines.append("/// Corner radii from `@theme inline` (`--radius: 0.75rem` = 12 px).")
    lines.append("pub mod radius {")
    lines.append(f"    pub const SM: f32 = {rad_sm};")
    lines.append(f"    pub const MD: f32 = {rad_md};")
    lines.append(f"    pub const LG: f32 = {rad_lg};")
    lines.append(f"    pub const XL: f32 = {rad_xl};")
    lines.append("    pub const FULL: f32 = 9999.0;")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind v4 base spacing unit (4 px).")
    lines.append("pub const SPACING: f32 = 4.0;")
    lines.append("")
    lines.append("/// Convert Tailwind spacing units to points (e.g. `sp(2.0)` = 8.0, `sp(3.5)` = 14.0).")
    lines.append("#[inline]")
    lines.append("pub const fn sp(units: f32) -> f32 {")
    lines.append("    units * SPACING")
    lines.append("}")
    lines.append("")
    lines.append("/// Fixed carnelian pen bar colour of the theuth mark (`components/Mark.tsx`: `#8f2f1f`, identical in light and dark).")
    lines.append("#[inline]")
    lines.append("pub fn mark_pen() -> rune::Color {")
    lines.append("    rune::Color::srgb(0x8F2F1F)")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind `text-xs` (12 px / 16 px line-height) in the app sans font.")
    lines.append("#[inline]")
    lines.append("pub const fn text_xs(weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(12.0, weight).lh(16.0).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind `text-sm` (14 px / 20 px line-height) in the app sans font.")
    lines.append("#[inline]")
    lines.append("pub const fn text_sm(weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(14.0, weight).lh(20.0).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind `text-base` (16 px / 24 px line-height) in the app sans font.")
    lines.append("#[inline]")
    lines.append("pub const fn text_base(weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(16.0, weight).lh(24.0).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind `text-lg` (18 px / 28 px line-height) in the app sans font.")
    lines.append("#[inline]")
    lines.append("pub const fn text_lg(weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(18.0, weight).lh(28.0).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind `text-xl` (20 px / 28 px line-height) in the app sans font.")
    lines.append("#[inline]")
    lines.append("pub const fn text_xl(weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(20.0, weight).lh(28.0).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind `text-2xl` (24 px / 32 px line-height) in the app sans font.")
    lines.append("#[inline]")
    lines.append("pub const fn text_2xl(weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(24.0, weight).lh(32.0).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Tailwind `text-3xl` (30 px / 36 px line-height) in the app sans font.")
    lines.append("#[inline]")
    lines.append("pub const fn text_3xl(weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(30.0, weight).lh(36.0).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Custom pixel size and line-height in the app sans font (e.g. `text-[11px]`, `text-[13px]`).")
    lines.append("#[inline]")
    lines.append("pub const fn text_px(size: f32, line_height: f32, weight: f32) -> rune::TextStyle {")
    lines.append("    rune::TextStyle::new(size, weight).lh(line_height).family(font::SANS)")
    lines.append("}")
    lines.append("")
    lines.append("/// Monospace variant of [`text_xs`] (12 px / 16 px).")
    lines.append("#[inline]")
    lines.append("pub const fn text_xs_mono(weight: f32) -> rune::TextStyle {")
    lines.append("    text_xs(weight).family(font::MONO)")
    lines.append("}")
    lines.append("")
    lines.append("/// Monospace variant of [`text_sm`] (14 px / 20 px).")
    lines.append("#[inline]")
    lines.append("pub const fn text_sm_mono(weight: f32) -> rune::TextStyle {")
    lines.append("    text_sm(weight).family(font::MONO)")
    lines.append("}")
    lines.append("")
    lines.append("/// Monospace variant of [`text_base`] (16 px / 24 px).")
    lines.append("#[inline]")
    lines.append("pub const fn text_base_mono(weight: f32) -> rune::TextStyle {")
    lines.append("    text_base(weight).family(font::MONO)")
    lines.append("}")
    lines.append("")
    lines.append("/// Monospace variant of [`text_lg`] (18 px / 28 px).")
    lines.append("#[inline]")
    lines.append("pub const fn text_lg_mono(weight: f32) -> rune::TextStyle {")
    lines.append("    text_lg(weight).family(font::MONO)")
    lines.append("}")
    lines.append("")
    lines.append("/// Complete set of CSS custom property tokens for one appearance (light or dark).")
    lines.append("#[derive(Clone, Copy, Debug, PartialEq)]")
    lines.append("pub struct Tok {")
    for fname, ftype, _fl, _fd, comment in fields:
        lines.append(f"    /// `{comment}`")
        lines.append(f"    pub {fname}: {ftype},")
    lines.append("}")
    lines.append("")
    lines.append("fn build_light() -> Tok {")
    lines.append("    Tok {")
    for fname, _ftype, fl, _fd, _comment in fields:
        lines.append(f"        {fname}: {fl},")
    lines.append("    }")
    lines.append("}")
    lines.append("")
    lines.append("fn build_dark() -> Tok {")
    lines.append("    Tok {")
    for fname, _ftype, _fl, fd, _comment in fields:
        lines.append(f"        {fname}: {fd},")
    lines.append("    }")
    lines.append("}")
    lines.append("")
    lines.append("static LIGHT: OnceLock<Tok> = OnceLock::new();")
    lines.append("static DARK: OnceLock<Tok> = OnceLock::new();")
    lines.append("")
    lines.append("/// Light (`:root`) token table.")
    lines.append("#[inline]")
    lines.append("pub fn light() -> &'static Tok {")
    lines.append("    LIGHT.get_or_init(build_light)")
    lines.append("}")
    lines.append("")
    lines.append("/// Dark (`.dark`) token table.")
    lines.append("#[inline]")
    lines.append("pub fn dark() -> &'static Tok {")
    lines.append("    DARK.get_or_init(build_dark)")
    lines.append("}")
    lines.append("")
    lines.append("/// Return the active theme tokens for `dark`.")
    lines.append("#[inline]")
    lines.append("pub fn tok_for(dark: bool) -> &'static Tok {")
    lines.append("    if dark { self::dark() } else { self::light() }")
    lines.append("}")
    lines.append("")
    lines.append("/// Return the active theme tokens for the window's current appearance (`cx.system_dark()`).")
    lines.append("#[inline]")
    lines.append("pub fn tok<S>(cx: &rune::Cx<S>) -> &'static Tok {")
    lines.append("    tok_for(cx.system_dark())")
    lines.append("}")
    lines.append("")
    lines.append("/// Resolve a project colour key (mineral or legacy key from `lib/project-style.ts`) to its")
    lines.append("/// theme-aware [`rune::Color`], falling back to `t.fg_tertiary` when unset or unknown.")
    lines.append("pub fn project_color(t: &Tok, key: Option<&str>) -> rune::Color {")
    lines.append("    let Some(raw) = key else { return t.fg_tertiary };")
    lines.append("    match raw.trim().to_ascii_lowercase().as_str() {")
    lines.append('        "ochre" | "orange" => t.project_ochre,')
    lines.append('        "carnelian" | "red" => t.project_carnelian,')
    lines.append('        "malachite" | "green" => t.project_malachite,')
    lines.append('        "faience" | "teal" => t.project_faience,')
    lines.append('        "lapis" | "blue" => t.project_lapis,')
    lines.append('        "nile" => t.project_nile,')
    lines.append('        "umber" | "gray" => t.project_umber,')
    lines.append('        "slate" | "indigo" => t.project_slate,')
    lines.append('        "sand" | "amber" => t.project_sand,')
    lines.append('        "plum" | "violet" | "pink" => t.project_plum,')
    lines.append("        _ => t.fg_tertiary,")
    lines.append("    }")
    lines.append("}")
    lines.append("")

    OUT_RS.parent.mkdir(parents=True, exist_ok=True)
    OUT_RS.write_text("\n".join(lines), encoding="utf-8")

    color_n = sum(1 for f in fields if f[1] == "rune::Color")
    f32_n = sum(1 for f in fields if f[1] == "f32")
    fam_n = sum(1 for f in fields if f[1] == "rune::Family")
    print(f"Wrote {OUT_RS} ({len(lines)} lines): {len(fields)} Tok fields ({color_n} Color, {f32_n} f32, {fam_n} Family)")
    if skipped:
        print(f"Skipped {len(skipped)} non-color/non-numeric CSS shorthand vars:")
        for k, v in skipped:
            print(f"  {k}: {v[:60]}")


if __name__ == "__main__":
    main()
