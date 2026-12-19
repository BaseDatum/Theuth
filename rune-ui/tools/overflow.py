#!/usr/bin/env python3
"""Check a Rune `--tree` JSON dump for elements whose bounds escape their parent.

Usage:
    python3 tools/overflow.py path/to/tree.json [more.json ...]
    python3 tools/overflow.py --tolerance 1.0 - < tree.json

Exits 0 when no element escapes its parent (and no Rune overflow warnings are
present), 1 when one or more overflows are detected, or 2 on CLI/parse errors.

Rune's `--tree` format (crates/rune-devtools/src/tooling/trace/tree.rs):
- Top-level `viewport`: [width, height]
- Top-level `elements`: flat list of element dicts with:
    - `path`: '/'-separated hierarchy path (e.g. "root/new-chat/composer")
    - `rect`: [x, y, width, height] in logical points
    - `role`: accessibility/layout role string
    - `key`: optional authored key string
    - `clips`: true when the element clips descendants (scroll viewports and
      explicit clip containers)
    - `exiting`: true while playing an exit transition
- Top-level `warnings`: list of diagnostic strings (including Rune's own
  `overflow: ...` text/layout warnings).
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path
from typing import Any

DEFAULT_TOLERANCE_PT = 1.0
ZERO_SIZE_EPS = 1e-3
# Floating / portal / anchored overlay roles whose layout rect is positioned in
# window coordinates rather than inside their logical parent element.
OVERLAY_ROLES = frozenset(
    {
        "dialog",
        "alertdialog",
        "menu",
        "listbox",
        "popover",
        "tooltip",
    }
)


def is_finite_rect(rect: Any) -> bool:
    return (
        isinstance(rect, (list, tuple))
        and len(rect) == 4
        and all(isinstance(v, (int, float)) and math.isfinite(v) for v in rect)
    )


def is_scroll_or_clip_container(el: dict[str, Any]) -> bool:
    """Return True when `el` is a scroll viewport or explicit clip container."""
    if el.get("clips") is True:
        return True
    if el.get("scroll") is True:
        return True
    scroll_axes = el.get("scrollAxes")
    if isinstance(scroll_axes, (list, tuple)) and any(scroll_axes):
        return True
    role = str(el.get("role") or "").lower()
    if role in {"scroll", "scrollarea", "scroll-area", "viewport"}:
        return True
    return False


def is_overlay_element(el: dict[str, Any]) -> bool:
    role = str(el.get("role") or "").lower()
    if role in OVERLAY_ROLES:
        return True
    if el.get("portal") is True or el.get("overlay") is True or el.get("anchored") is True:
        return True
    return False


def parent_path_of(path: str) -> str | None:
    if "/" not in path:
        return None
    return path.rsplit("/", 1)[0]


def find_parent(path: str, by_path: dict[str, dict[str, Any]]) -> dict[str, Any] | None:
    cur = parent_path_of(path)
    while cur is not None:
        if cur in by_path:
            return by_path[cur]
        cur = parent_path_of(cur)
    return None


def rect_escape(
    child: list[float], parent: list[float], tol: float
) -> list[tuple[str, float]]:
    """Compare [x, y, w, h] rects and return edges escaping by more than `tol` pt."""
    cx, cy, cw, ch = child
    px, py, pw, ph = parent
    escapes: list[tuple[str, float]] = []
    left = px - cx
    top = py - cy
    right = (cx + cw) - (px + pw)
    bottom = (cy + ch) - (py + ph)
    if left > tol:
        escapes.append(("left", left))
    if top > tol:
        escapes.append(("top", top))
    if right > tol:
        escapes.append(("right", right))
    if bottom > tol:
        escapes.append(("bottom", bottom))
    return escapes


def flatten_elements(data: dict[str, Any]) -> list[dict[str, Any]]:
    """Support Rune's flat `elements` list and nested `children` trees alike."""
    raw = data.get("elements")
    if not isinstance(raw, list):
        return []
    out: list[dict[str, Any]] = []

    def visit(node: dict[str, Any], prefix: str | None) -> None:
        path = node.get("path")
        if not isinstance(path, str) or not path:
            seg = str(node.get("key") or node.get("role") or f"#{len(out)}")
            path = f"{prefix}/{seg}" if prefix else seg
            node = {**node, "path": path}
        out.append(node)
        children = node.get("children")
        if isinstance(children, list):
            for idx, child in enumerate(children):
                if isinstance(child, dict):
                    if "path" not in child:
                        cseg = str(child.get("key") or f"#{idx}")
                        child = {**child, "path": f"{path}/{cseg}"}
                    visit(child, path)

    for item in raw:
        if isinstance(item, dict):
            visit(item, None)
    return out


def check_tree(
    data: dict[str, Any],
    *,
    tolerance: float = DEFAULT_TOLERANCE_PT,
    include_warnings: bool = True,
) -> list[str]:
    elements = flatten_elements(data)
    by_path: dict[str, dict[str, Any]] = {}
    for el in elements:
        p = el.get("path")
        if isinstance(p, str):
            by_path[p] = el

    viewport = data.get("viewport")
    vp_rect: list[float] | None = None
    if (
        isinstance(viewport, (list, tuple))
        and len(viewport) == 2
        and all(isinstance(v, (int, float)) and math.isfinite(v) for v in viewport)
    ):
        vp_rect = [0.0, 0.0, float(viewport[0]), float(viewport[1])]

    # Track elements inside a scroll/clip container so direct scroll viewport
    # children (and scrolled descendants) are skipped, plus overlays which are
    # checked against the viewport instead of their logical parent.
    clipped_ancestors: set[str] = set()
    exiting_or_hidden: set[str] = set()
    for el in elements:
        path = el.get("path")
        if not isinstance(path, str):
            continue
        if el.get("exiting") is True or el.get("opacity") == 0:
            exiting_or_hidden.add(path)
        if is_scroll_or_clip_container(el):
            clipped_ancestors.add(path)

    def has_ancestor_in(path: str, bucket: set[str]) -> bool:
        cur = parent_path_of(path)
        while cur is not None:
            if cur in bucket:
                return True
            cur = parent_path_of(cur)
        return False

    findings: list[str] = []
    reported_paths: set[str] = set()

    for el in elements:
        path = el.get("path")
        if not isinstance(path, str):
            continue
        if path in exiting_or_hidden or has_ancestor_in(path, exiting_or_hidden):
            continue
        rect = el.get("rect")
        if not is_finite_rect(rect):
            continue
        cx, cy, cw, ch = (float(rect[0]), float(rect[1]), float(rect[2]), float(rect[3]))
        if cw <= ZERO_SIZE_EPS and ch <= ZERO_SIZE_EPS:
            continue

        # Skip children inside scroll viewports / clipping containers.
        if has_ancestor_in(path, clipped_ancestors):
            continue

        # Overlay surfaces (menus, popovers, dialogs, tooltips) float in window
        # coordinates; check them against the viewport rather than their trigger's
        # parent.
        if is_overlay_element(el):
            if vp_rect is not None:
                escapes = rect_escape([cx, cy, cw, ch], vp_rect, tolerance)
                if escapes:
                    reported_paths.add(path)
                    detail = ", ".join(f"{edge} +{amt:.1f}pt" for edge, amt in escapes)
                    findings.append(
                        f"OVERFLOW {path} (overlay role={el.get('role')!r}) "
                        f"rect={[cx, cy, cw, ch]} escapes viewport {vp_rect}: {detail}"
                    )
            continue

        parent = find_parent(path, by_path)
        if parent is None:
            if vp_rect is not None:
                escapes = rect_escape([cx, cy, cw, ch], vp_rect, tolerance)
                if escapes:
                    reported_paths.add(path)
                    detail = ", ".join(f"{edge} +{amt:.1f}pt" for edge, amt in escapes)
                    findings.append(
                        f"OVERFLOW {path} rect={[cx, cy, cw, ch]} "
                        f"escapes viewport {vp_rect}: {detail}"
                    )
            continue

        parent_rect = parent.get("rect")
        if not is_finite_rect(parent_rect):
            continue
        px, py, pw, ph = (
            float(parent_rect[0]),
            float(parent_rect[1]),
            float(parent_rect[2]),
            float(parent_rect[3]),
        )
        if pw <= ZERO_SIZE_EPS or ph <= ZERO_SIZE_EPS:
            continue

        escapes = rect_escape([cx, cy, cw, ch], [px, py, pw, ph], tolerance)
        if escapes:
            reported_paths.add(path)
            detail = ", ".join(f"{edge} +{amt:.1f}pt" for edge, amt in escapes)
            key_info = f" key={el['key']!r}" if "key" in el else ""
            findings.append(
                f"OVERFLOW {path}{key_info} rect={[cx, cy, cw, ch]} "
                f"escapes parent {parent.get('path')!r} rect={[px, py, pw, ph]}: {detail}"
            )

    if include_warnings:
        warnings = data.get("warnings")
        if isinstance(warnings, list):
            for w in warnings:
                if isinstance(w, str) and w.startswith("overflow:"):
                    # Avoid duplicating paths already reported by geometry check.
                    if not any(p in w for p in reported_paths):
                        findings.append(f"WARNING  {w}")

    return findings


def load_json(source: str) -> dict[str, Any]:
    if source == "-":
        raw = sys.stdin.read()
    else:
        raw = Path(source).read_text(encoding="utf-8")
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise ValueError("expected a JSON object at top level")
    return data


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Report elements whose bounds escape their parent in Rune --tree JSON dumps."
    )
    parser.add_argument(
        "files",
        nargs="*",
        default=["-"],
        help="Path(s) to --tree JSON file(s), or '-' for stdin (default).",
    )
    parser.add_argument(
        "-t",
        "--tolerance",
        type=float,
        default=DEFAULT_TOLERANCE_PT,
        help=f"Allowed overshoot in points before reporting (default: {DEFAULT_TOLERANCE_PT}).",
    )
    parser.add_argument(
        "--no-warnings",
        action="store_true",
        help="Do not treat Rune's built-in `overflow:` entries in `warnings` as failures.",
    )
    args = parser.parse_args(argv)

    total = 0
    for src in args.files:
        try:
            data = load_json(src)
        except Exception as exc:
            print(f"overflow.py: failed to read {src}: {exc}", file=sys.stderr)
            return 2
        findings = check_tree(
            data,
            tolerance=args.tolerance,
            include_warnings=not args.no_warnings,
        )
        prefix = f"{src}: " if len(args.files) > 1 else ""
        for line in findings:
            print(f"{prefix}{line}")
        total += len(findings)

    return 1 if total > 0 else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
