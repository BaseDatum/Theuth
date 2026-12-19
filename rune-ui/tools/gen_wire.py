#!/usr/bin/env python3
"""Generate typed Rust serde wire bindings from theuth's OpenRPC 1.3.2 contract.

Reads `crates/theuth/tests/fixtures/wire/openrpc-v1.json` and emits:
  - `rune-ui/src/wire/mod.rs`        (`Method` trait, `IntOrString`, re-exports)
  - `rune-ui/src/wire/methods.rs`    (one unit struct per RPC method)
  - `rune-ui/src/wire/types/mod.rs`  (re-exports all owner modules)
  - `rune-ui/src/wire/types/<owner>.rs` (structs, enums, aliases per owner)
  - `rune-ui/src/wire/event.rs`      (`Event` for `subscribe_events` & `subscribe_topics`)
  - `rune-ui/src/wire/NAMES.md`      (full schema-key -> Rust-name map)

Python 3 standard library only.
"""

from __future__ import annotations

import json
import re
import shutil
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

# Rust 2024 strict + reserved keywords.
# `self`, `Self`, `super`, `crate` cannot be raw identifiers (`r#...`) in Rust.
RUST_UNRAWABLE_KEYWORDS = {"self", "Self", "super", "crate"}
RUST_RAWABLE_KEYWORDS = {
    "as", "async", "await", "break", "const", "continue", "dyn", "else",
    "enum", "extern", "false", "fn", "for", "gen", "if", "impl", "in",
    "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
    "static", "struct", "trait", "true", "type", "unsafe", "use", "where",
    "while",
    # Reserved keywords
    "abstract", "become", "box", "do", "final", "macro", "override", "priv",
    "try", "typeof", "unsized", "virtual", "yield",
}
RUST_ALL_KEYWORDS = RUST_UNRAWABLE_KEYWORDS | RUST_RAWABLE_KEYWORDS

# Rust std prelude + serde/wire names that must never be shadowed by `use crate::wire::types::*;`.
RUST_PRELUDE_NAMES = {
    "Copy", "Send", "Sized", "Sync", "Unpin", "Drop", "Fn", "FnMut", "FnOnce",
    "Box", "ToOwned", "Clone", "PartialEq", "PartialOrd", "Eq", "Ord",
    "AsRef", "AsMut", "Into", "From", "Default", "Iterator", "Extend",
    "IntoIterator", "DoubleEndedIterator", "ExactSizeIterator",
    "Option", "Some", "None", "Result", "Ok", "Err",
    "String", "ToString", "Vec", "Debug", "Hash",
    "Future", "IntoFuture", "TryFrom", "TryInto", "FromIterator",
    "Serialize", "Deserialize", "Serializer", "Deserializer", "DeserializeOwned",
    "BTreeMap", "Value", "Method", "Event", "IntOrString",
}

PRIMITIVE_RUST_TYPES = {
    "bool", "i8", "i16", "i32", "i64", "i128", "isize",
    "u8", "u16", "u32", "u64", "u128", "usize",
    "f32", "f64", "String", "()",
}

OWNER_PRIORITY = {
    "agent": 0,
    "rpc-compose": 1,
    "sessionsync": 2,
    "rpc": 3,
    "tools": 4,
    "roster": 5,
    "tasks": 6,
    "document": 7,
    "artifact": 8,
    "knowledge": 9,
    "environments": 10,
}


def decode_seg(seg: str) -> str:
    """Decode `_XX` hex escapes in OpenRPC scope segments (e.g. `rpc_2dcompose` -> `rpc-compose`)."""
    return re.sub(r"_([0-9a-fA-F]{2})", lambda m: chr(int(m.group(1), 16)), seg)


def key_parts(key: str) -> tuple[str, str, str, str, str]:
    """Split a schema key into `(kind, owner, raw_owner, io, last)`."""
    parts = key.split(".")
    kind = parts[0]  # "method" or "event"
    raw_owner = decode_seg(parts[1])
    owner = re.split(r"[.:]", raw_owner)[0]
    io = parts[2]  # "input" | "output" | "receiver"
    last = ".".join(parts[3:])
    return kind, owner, raw_owner, io, last


def to_upper_camel(s: str) -> str:
    """Convert any identifier/wire string to a valid UpperCamel Rust identifier."""
    # Replace common symbols with words if the whole string is symbolic
    if not s:
        return "Empty"
    # Split on non-alphanumeric boundaries, preserving inner camelCase boundaries
    raw_tokens = re.split(r"[^a-zA-Z0-9]+", s)
    out_parts: list[str] = []
    for tok in raw_tokens:
        if not tok:
            continue
        # If token is ALL_CAPS or snake fragment or already CamelCase
        if tok.isupper() and len(tok) > 1:
            out_parts.append(tok[0].upper() + tok[1:].lower())
        else:
            out_parts.append(tok[0].upper() + tok[1:])
    ident = "".join(out_parts)
    if not ident:
        # Pure punctuation fallback
        ident = "Sym" + "_".join(f"{ord(c):02x}" for c in s)
    if ident[0].isdigit():
        ident = "V" + ident
    if ident in RUST_ALL_KEYWORDS:
        ident = ident + "_"
    return ident


def to_snake(s: str) -> str:
    """Convert a property or owner name to a valid snake_case Rust identifier (escaped if keyword)."""
    if not s:
        return "field_"
    # Insert underscores between camelCase transitions
    s1 = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", s)
    s1 = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", s1)
    s1 = re.sub(r"[^a-zA-Z0-9]+", "_", s1).lower().strip("_")
    if not s1:
        s1 = "field_" + "_".join(f"{ord(c):02x}" for c in s)
    if s1[0].isdigit():
        s1 = "f_" + s1
    return escape_ident(s1)


def to_mod_name(owner: str) -> str:
    """Convert an owner name to a valid Rust module filename/identifier."""
    s = re.sub(r"[^a-zA-Z0-9]+", "_", owner).lower().strip("_")
    if not s or s[0].isdigit():
        s = "m_" + s
    if s in RUST_ALL_KEYWORDS:
        s = s + "_"
    return s


def escape_ident(name: str) -> str:
    """Escape Rust keywords; unrawable keywords get a trailing underscore."""
    if name in RUST_UNRAWABLE_KEYWORDS:
        return name + "_"
    if name in RUST_RAWABLE_KEYWORDS:
        return f"r#{name}"
    return name


def rust_str_lit(s: str) -> str:
    """Format a Python string as a valid Rust double-quoted string literal."""
    out = ['"']
    for ch in s:
        code = ord(ch)
        if ch == "\\":
            out.append("\\\\")
        elif ch == '"':
            out.append('\\"')
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\t":
            out.append("\\t")
        elif code == 0:
            out.append("\\0")
        elif code < 0x20 or code == 0x7F:
            out.append(f"\\u{{{code:04x}}}")
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def rust_doc(desc: str | None, indent: str = "") -> list[str]:
    """Render an OpenRPC/JSON Schema description as Rust `///` doc comments."""
    if not desc or not isinstance(desc, str):
        return []
    lines: list[str] = []
    for raw in desc.strip().splitlines():
        line = raw.rstrip()
        if line:
            lines.append(f"{indent}/// {line}")
        else:
            lines.append(f"{indent}///")
    return lines


def strip_allof_ref(node: Any) -> Any:
    """Unwrap schemars' `{"allOf": [{"$ref": "..."}], ...}` wrapper when there are no sibling properties."""
    if (
        isinstance(node, dict)
        and "allOf" in node
        and isinstance(node["allOf"], list)
        and len(node["allOf"]) == 1
        and isinstance(node["allOf"][0], dict)
        and "$ref" in node["allOf"][0]
        and "properties" not in node
        and "oneOf" not in node
        and "anyOf" not in node
    ):
        return node["allOf"][0]
    return node


def is_nullable_schema(node: Any) -> bool:
    """Return True if a schema explicitly allows `null`."""
    if node is True:
        return False
    if not isinstance(node, dict):
        return False
    t = node.get("type")
    if t == "null" or (isinstance(t, list) and "null" in t):
        return True
    if "anyOf" in node and isinstance(node["anyOf"], list):
        if any(isinstance(b, dict) and b.get("type") == "null" and len(b) == 1 for b in node["anyOf"]):
            return True
    return False


def unwrap_nullable(node: Any) -> tuple[Any, bool]:
    """If `node` is nullable (`type: [T, "null"]` or `anyOf: [T, {"type": "null"}]`), return `(inner, True)`."""
    if not isinstance(node, dict):
        return node, False
    t = node.get("type")
    if isinstance(t, list) and "null" in t:
        non_null = [x for x in t if x != "null"]
        if len(non_null) == 1:
            clone = dict(node)
            clone["type"] = non_null[0]
            return clone, True
        elif len(non_null) > 1:
            clone = dict(node)
            clone["type"] = non_null
            return clone, True
    if "anyOf" in node and isinstance(node["anyOf"], list):
        non_null_branches = [
            b for b in node["anyOf"]
            if not (isinstance(b, dict) and b.get("type") == "null" and len(b) == 1)
        ]
        if len(non_null_branches) == 1 and len(non_null_branches) < len(node["anyOf"]):
            return non_null_branches[0], True
    return node, False


def is_untyped_value_schema(node: Any) -> bool:
    """Return True for JSON Schema `true` or `{description/default only}` meaning arbitrary JSON Value."""
    if node is True:
        return True
    if not isinstance(node, dict):
        return False
    structural_keys = (
        "type", "$ref", "properties", "allOf", "anyOf", "oneOf",
        "const", "enum", "not", "additionalProperties", "patternProperties",
    )
    return not any(k in node for k in structural_keys)


def merge_output_with_receiver(out: Any, recv: Any) -> Any:
    """Attach receiver-side omission/default metadata onto an output schema tree."""
    if not isinstance(out, dict):
        return out
    res: dict[str, Any] = {}
    recv_d = recv if isinstance(recv, dict) else {}
    out_req = set(out.get("required", []))
    recv_req = set(recv_d.get("required", [])) if "properties" in recv_d else out_req
    rp_map = recv_d.get("properties", {}) if isinstance(recv_d.get("properties"), dict) else {}

    for k, v in out.items():
        if k == "properties" and isinstance(v, dict):
            new_props: dict[str, Any] = {}
            for pk, pv in v.items():
                merged_pv = merge_output_with_receiver(pv, rp_map.get(pk))
                if pk in out_req and pk not in recv_req:
                    rp_entry = rp_map.get(pk)
                    has_rdef = isinstance(rp_entry, dict) and "default" in rp_entry
                    rdef = rp_entry["default"] if has_rdef else None
                    if isinstance(merged_pv, dict):
                        merged_pv = dict(merged_pv)
                        merged_pv["__recv_opt__"] = True
                        if has_rdef:
                            merged_pv["__recv_def__"] = rdef
                    else:
                        merged_pv = {
                            "__raw__": merged_pv,
                            "__recv_opt__": True,
                            "__recv_def__": rdef,
                        }
                new_props[pk] = merged_pv
            res[k] = new_props
        elif k in ("oneOf", "anyOf", "allOf") and isinstance(v, list):
            rv = recv_d.get(k, [])
            if isinstance(rv, list) and len(rv) == len(v):
                res[k] = [merge_output_with_receiver(a, b) for a, b in zip(v, rv)]
            else:
                # Try tag-matching receiver branches if lengths differ
                res[k] = [merge_output_with_receiver(a, None) for a in v]
        elif k == "items":
            rv = recv_d.get("items")
            if isinstance(v, list):
                res[k] = [
                    merge_output_with_receiver(a, rv[i] if isinstance(rv, list) and i < len(rv) else None)
                    for i, a in enumerate(v)
                ]
            else:
                res[k] = merge_output_with_receiver(v, rv)
        elif k == "additionalProperties" and isinstance(v, dict):
            res[k] = merge_output_with_receiver(v, recv_d.get("additionalProperties"))
        elif k == "patternProperties" and isinstance(v, dict):
            rp = recv_d.get("patternProperties", {}) if isinstance(recv_d.get("patternProperties"), dict) else {}
            res[k] = {pk: merge_output_with_receiver(pv, rp.get(pk)) for pk, pv in v.items()}
        else:
            res[k] = v
    return res


def normalize_for_bisim(node: Any, cls_map: dict[str, str]) -> Any:
    """Canonical JSON representation for structural bisimulation (ignores descriptions/titles)."""
    if isinstance(node, dict):
        if "$ref" in node and len([k for k in node if k not in ("description", "title", "__recv_opt__", "__recv_def__")]) == 1:
            t = node["$ref"].replace("#/components/schemas/", "")
            out: dict[str, Any] = {"$ref_cls": cls_map[t]}
            if "__recv_opt__" in node:
                out["__recv_opt__"] = node["__recv_opt__"]
            if "__recv_def__" in node:
                out["__recv_def__"] = node["__recv_def__"]
            return out
        out = {}
        for k, v in sorted(node.items()):
            if k in ("description", "title"):
                continue
            if k == "$ref":
                t = v.replace("#/components/schemas/", "")
                out["$ref_cls"] = cls_map[t]
            elif k == "required" and isinstance(v, list):
                out[k] = sorted(v)
            else:
                out[k] = normalize_for_bisim(v, cls_map)
        return out
    if isinstance(node, list):
        return [normalize_for_bisim(x, cls_map) for x in node]
    return node


def build_equivalence_classes(
    non_recv: dict[str, Any],
    merged_schemas: dict[str, Any],
) -> tuple[dict[str, str], dict[str, list[str]]]:
    """Compute exact structural equivalence classes via partition refinement."""
    cls: dict[str, str] = {k: key_parts(k)[4] for k in non_recv}
    for _ in range(30):
        new_cls: dict[str, str] = {}
        sig_to_id: dict[tuple[str, str], str] = {}
        for k in sorted(non_recv):
            last = key_parts(k)[4]
            s = (last, json.dumps(normalize_for_bisim(merged_schemas[k], cls), sort_keys=True))
            if s not in sig_to_id:
                sig_to_id[s] = f"{last}#{len(sig_to_id)}"
            new_cls[k] = sig_to_id[s]
        if len(set(new_cls.values())) == len(set(cls.values())):
            cls = new_cls
            break
        cls = new_cls

    classes: dict[str, list[str]] = defaultdict(list)
    for k, c in cls.items():
        classes[c].append(k)
    for c in classes:
        classes[c].sort()
    return cls, dict(classes)


def pick_canonical_key(keys: list[str]) -> str:
    """Choose the representative schema key for an equivalence class."""
    def rank(k: str) -> tuple[int, int, int, str, str]:
        kind, owner, _raw, io, _last = key_parts(k)
        kind_rank = 0 if kind == "method" else 1
        io_rank = 0 if io == "output" else 1
        owner_rank = OWNER_PRIORITY.get(owner, 100)
        return (kind_rank, io_rank, owner_rank, owner, k)
    return min(keys, key=rank)


def assign_rust_names(
    classes: dict[str, list[str]],
) -> tuple[dict[str, str], dict[str, str], dict[str, str]]:
    """Assign unique Rust type names and owner modules to every equivalence class.

    Returns:
      - `cls_to_name`: class_id -> Rust UpperCamel type name
      - `cls_to_owner`: class_id -> owner module name (snake_case)
      - `cls_to_rep`: class_id -> representative schema key
    """
    cls_to_rep = {c: pick_canonical_key(ks) for c, ks in classes.items()}
    by_last: dict[str, list[str]] = defaultdict(list)
    for c, rep in cls_to_rep.items():
        by_last[key_parts(rep)[4]].append(c)

    used_names: set[str] = set(RUST_PRELUDE_NAMES)
    cls_to_name: dict[str, str] = {}
    cls_to_owner: dict[str, str] = {}

    # First pass: assign non-colliding last names so they always keep their clean name.
    for last in sorted(by_last):
        cs = by_last[last]
        if len(cs) == 1:
            c = cs[0]
            rep = cls_to_rep[c]
            _kind, owner, _raw, _io, _last = key_parts(rep)
            name = to_upper_camel(last)
            if name in used_names:
                name = to_upper_camel(owner) + name
            while name in used_names:
                name = name + "_"
            used_names.add(name)
            cls_to_name[c] = name
            cls_to_owner[c] = to_mod_name(owner)

    # Second pass: assign colliding last names with owner prefix (+ Input/Event disambiguation).
    for last in sorted(by_last):
        cs = by_last[last]
        if len(cs) <= 1:
            continue
        type_camel = to_upper_camel(last)
        # Sort classes deterministically: output before input, method before event, owner priority
        cs_sorted = sorted(cs, key=lambda c: (
            0 if key_parts(cls_to_rep[c])[3] == "output" else 1,
            0 if key_parts(cls_to_rep[c])[0] == "method" else 1,
            OWNER_PRIORITY.get(key_parts(cls_to_rep[c])[1], 100),
            cls_to_rep[c],
        ))
        for c in cs_sorted:
            rep = cls_to_rep[c]
            kind, owner, raw_owner, io, _last = key_parts(rep)
            owner_camel = to_upper_camel(owner)
            cand = f"{owner_camel}{type_camel}"
            if cand in used_names:
                if io == "input":
                    cand = f"{owner_camel}{type_camel}Input"
                elif kind == "event":
                    cand = f"{to_upper_camel(raw_owner)}{type_camel}"
            if cand in used_names:
                suffix = 2
                base = cand
                while f"{base}{suffix}" in used_names:
                    suffix += 1
                cand = f"{base}{suffix}"
            used_names.add(cand)
            cls_to_name[c] = cand
            cls_to_owner[c] = to_mod_name(owner)

    return cls_to_name, cls_to_owner, cls_to_rep


def find_direct_cycle_edges(
    cls_to_rep: dict[str, str],
    key_to_cls: dict[str, str],
    merged_schemas: dict[str, Any],
) -> set[tuple[str, str]]:
    """Find directed `(src_cls, dst_cls)` edges in direct (non-Vec/non-BTreeMap) SCC cycles."""
    direct_graph: dict[str, set[str]] = defaultdict(set)

    def walk(node: Any, in_heap: bool) -> set[str]:
        refs: set[str] = set()
        if not isinstance(node, dict):
            return refs
        if "$ref" in node:
            t = node["$ref"].replace("#/components/schemas/", "")
            if not in_heap and t in key_to_cls:
                refs.add(key_to_cls[t])
        for ck in ("properties", "patternProperties"):
            if isinstance(node.get(ck), dict):
                for pv in node[ck].values():
                    refs |= walk(pv, in_heap)
        for ck in ("oneOf", "anyOf", "allOf"):
            if isinstance(node.get(ck), list):
                for pv in node[ck]:
                    refs |= walk(pv, in_heap)
        if "items" in node:
            it = node["items"]
            if isinstance(it, list):
                for pv in it:
                    refs |= walk(pv, in_heap)
            else:
                refs |= walk(it, True)
        if isinstance(node.get("additionalProperties"), dict):
            refs |= walk(node["additionalProperties"], True)
        return refs

    for c, rep in cls_to_rep.items():
        direct_graph[c] = walk(merged_schemas[rep], False)

    # Tarjan's SCC
    index = 0
    stack: list[str] = []
    on_stack: set[str] = set()
    indices: dict[str, int] = {}
    lowlink: dict[str, int] = {}
    cyclic_edges: set[tuple[str, str]] = set()

    def strongconnect(v: str) -> None:
        nonlocal index
        indices[v] = lowlink[v] = index
        index += 1
        stack.append(v)
        on_stack.add(v)
        for w in sorted(direct_graph.get(v, ())):
            if w not in indices:
                strongconnect(w)
                lowlink[v] = min(lowlink[v], lowlink[w])
            elif w in on_stack:
                lowlink[v] = min(lowlink[v], indices[w])
        if lowlink[v] == indices[v]:
            scc: set[str] = set()
            while True:
                w = stack.pop()
                on_stack.remove(w)
                scc.add(w)
                if w == v:
                    break
            if len(scc) > 1 or v in direct_graph.get(v, ()):
                for u in scc:
                    for w in direct_graph.get(u, ()):
                        if w in scc:
                            cyclic_edges.add((u, w))

    for v in sorted(direct_graph):
        if v not in indices:
            strongconnect(v)
    return cyclic_edges


class Generator:
    def __init__(self, doc: dict[str, Any]) -> None:
        self.doc = doc
        self.schemas: dict[str, Any] = doc["components"]["schemas"]
        self.non_recv: dict[str, Any] = {
            k: v for k, v in self.schemas.items() if ".receiver." not in k
        }
        self.merged: dict[str, Any] = {}
        for k, v in self.non_recv.items():
            rk = k.replace(".output.", ".receiver.") if ".output." in k else None
            rv = self.schemas.get(rk) if rk else None
            self.merged[k] = merge_output_with_receiver(v, rv)

        self.key_to_cls, self.classes = build_equivalence_classes(self.non_recv, self.merged)
        self.cls_to_name, self.cls_to_owner, self.cls_to_rep = assign_rust_names(self.classes)
        self.all_used_names: set[str] = set(self.cls_to_name.values())
        self.cyclic_edges = find_direct_cycle_edges(self.cls_to_rep, self.key_to_cls, self.merged)

        # Stats
        self.stats = Counter()
        self.unmappable_value_sites: list[str] = []
        self.genuine_value_sites: list[str] = []

        # Per-owner generated items: owner_mod -> list[tuple[name, code_str, kind, deps_for_default]]
        self.owner_items: dict[str, list[dict[str, Any]]] = defaultdict(list)
        # Global registry of generated type info for Default fixed-point & enum lookup
        self.type_info: dict[str, dict[str, Any]] = {}
        # Extra helper functions (for non-zero receiver defaults) per owner
        self.owner_helpers: dict[str, list[str]] = defaultdict(list)
        self.helper_names_by_owner: dict[str, set[str]] = defaultdict(set)

    def alloc_name(self, base: str) -> str:
        cand = to_upper_camel(base)
        if cand not in self.all_used_names:
            self.all_used_names.add(cand)
            return cand
        i = 2
        while f"{cand}{i}" in self.all_used_names:
            i += 1
        res = f"{cand}{i}"
        self.all_used_names.add(res)
        return res

    def alloc_helper_fn(self, owner: str, base: str) -> str:
        cand = "default_" + re.sub(r"[^a-zA-Z0-9_]+", "_", base).lower().strip("_")
        if cand in self.helper_names_by_owner[owner]:
            i = 2
            while f"{cand}_{i}" in self.helper_names_by_owner[owner]:
                i += 1
            cand = f"{cand}_{i}"
        self.helper_names_by_owner[owner].add(cand)
        return cand

    def int_rust_type(self, node: dict[str, Any]) -> str:
        fmt = node.get("format")
        if fmt == "int64":
            return "i64"
        if fmt == "uint64":
            return "u64"
        if fmt == "int32":
            return "i32"
        if fmt == "uint32":
            return "u32"
        if fmt == "uint16":
            return "u16"
        if fmt == "uint8":
            return "u8"
        if fmt == "uint":
            return "u64"
        if fmt == "int16":
            return "i16"
        if fmt == "int8":
            return "i8"
        minimum = node.get("minimum")
        if isinstance(minimum, (int, float)) and minimum >= 0:
            return "u64"
        return "i64"

    def num_rust_type(self, node: dict[str, Any]) -> str:
        if node.get("format") == "float":
            return "f32"
        return "f64"

    def resolve_ref_name(self, ref_str: str) -> tuple[str, str]:
        """Return `(cls_id, rust_name)` for a `$ref` string."""
        k = ref_str.replace("#/components/schemas/", "")
        c = self.key_to_cls[k]
        return c, self.cls_to_name[c]

    def type_expr(
        self,
        node: Any,
        owner: str,
        hint_name: str,
        src_cls: str | None = None,
        site: str = "",
        in_heap: bool = False,
        qualify_types: bool = False,
    ) -> str:
        """Map a JSON Schema node to a Rust type expression, hoisting inline types if needed."""
        if node is True:
            self.stats["value_genuine"] += 1
            self.genuine_value_sites.append(site)
            return "serde_json::Value"
        if node is False:
            self.stats["value_unmappable"] += 1
            self.unmappable_value_sites.append(site)
            return "serde_json::Value"
        if not isinstance(node, dict):
            self.stats["value_unmappable"] += 1
            self.unmappable_value_sites.append(site)
            return "serde_json::Value"

        if "__raw__" in node:
            return self.type_expr(node["__raw__"], owner, hint_name, src_cls, site, in_heap, qualify_types)

        # Unwrap single-$ref allOf
        node = strip_allof_ref(node)

        # Unwrap nullable
        inner, nullable = unwrap_nullable(node)
        if nullable:
            inner_ty = self.type_expr(inner, owner, hint_name, src_cls, site, in_heap, qualify_types)
            if inner_ty.startswith("Option<") and inner_ty.endswith(">"):
                return inner_ty
            return f"Option<{inner_ty}>"

        # Direct $ref
        if "$ref" in node:
            dst_cls, rname = self.resolve_ref_name(node["$ref"])
            full = f"types::{rname}" if qualify_types else rname
            if not in_heap and src_cls is not None and (src_cls, dst_cls) in self.cyclic_edges:
                self.stats["boxed_cycle_edges"] += 1
                return f"Box<{full}>"
            return full

        # Untyped Value schema (e.g. description/default only)
        if is_untyped_value_schema(node):
            self.stats["value_genuine"] += 1
            self.genuine_value_sites.append(site)
            return "serde_json::Value"

        # Const string
        if "const" in node and isinstance(node["const"], str) and "properties" not in node:
            return "String"

        # Inline string enum
        if "enum" in node and isinstance(node["enum"], list):
            if all(isinstance(v, str) for v in node["enum"]):
                ename = self.alloc_name(hint_name)
                self._emit_string_enum(ename, owner, node["enum"], node.get("description"))
                return f"types::{ename}" if qualify_types else ename
            self.stats["value_unmappable"] += 1
            self.unmappable_value_sites.append(site)
            return "serde_json::Value"

        # Inline oneOf / anyOf
        if "oneOf" in node:
            ename = self.alloc_name(hint_name)
            self._emit_top_level_schema(ename, owner, node, src_cls, site)
            return f"types::{ename}" if qualify_types else ename

        if "anyOf" in node:
            ename = self.alloc_name(hint_name)
            self._emit_top_level_schema(ename, owner, node, src_cls, site)
            return f"types::{ename}" if qualify_types else ename

        t = node.get("type")

        # Integer | String union (e.g. subscription id)
        if isinstance(t, list):
            tset = set(t)
            if tset == {"integer", "string"}:
                return "crate::wire::IntOrString"
            self.stats["value_unmappable"] += 1
            self.unmappable_value_sites.append(site)
            return "serde_json::Value"

        if t == "string":
            return "String"
        if t == "boolean":
            return "bool"
        if t == "integer":
            return self.int_rust_type(node)
        if t == "number":
            return self.num_rust_type(node)
        if t == "null":
            return "()"

        if t == "array" or "items" in node:
            items = node.get("items")
            if isinstance(items, list):
                elem_tys = [
                    self.type_expr(it, owner, f"{hint_name}Item{i}", src_cls, f"{site}[{i}]", in_heap, qualify_types)
                    for i, it in enumerate(items)
                ]
                if len(elem_tys) == 1:
                    return f"({elem_tys[0]},)"
                return "(" + ", ".join(elem_tys) + ")"
            elif items is not None:
                elem_ty = self.type_expr(items, owner, f"{hint_name}Item", src_cls, f"{site}[]", True, qualify_types)
                return f"Vec<{elem_ty}>"
            else:
                self.stats["value_genuine"] += 1
                self.genuine_value_sites.append(site)
                return "Vec<serde_json::Value>"

        if t == "object" or "properties" in node or "additionalProperties" in node or "patternProperties" in node:
            if "properties" in node and isinstance(node["properties"], dict):
                sname = self.alloc_name(hint_name)
                self._emit_struct(sname, owner, node, src_cls, site)
                return f"types::{sname}" if qualify_types else sname
            if "additionalProperties" in node and node["additionalProperties"] is not False:
                ap = node["additionalProperties"]
                val_ty = self.type_expr(ap, owner, f"{hint_name}Val", src_cls, f"{site}.*", True, qualify_types)
                return f"std::collections::BTreeMap<String, {val_ty}>"
            if "patternProperties" in node and isinstance(node["patternProperties"], dict) and node["patternProperties"]:
                first_pat = next(iter(node["patternProperties"].values()))
                val_ty = self.type_expr(first_pat, owner, f"{hint_name}Val", src_cls, f"{site}.*", True, qualify_types)
                return f"std::collections::BTreeMap<String, {val_ty}>"
            # Bare {"type": "object"}
            return "std::collections::BTreeMap<String, serde_json::Value>"

        self.stats["value_unmappable"] += 1
        self.unmappable_value_sites.append(site)
        return "serde_json::Value"

    def _is_standard_zero_default(self, rust_ty: str, default_val: Any) -> bool:
        """Check if `default_val` matches Rust's `Default::default()` for `rust_ty`."""
        if rust_ty.startswith("Option<") and default_val is None:
            return True
        if rust_ty == "bool" and default_val is False:
            return True
        if rust_ty in ("i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize") and default_val == 0:
            return True
        if rust_ty in ("f32", "f64") and default_val == 0:
            return True
        if rust_ty == "String" and default_val == "":
            return True
        if rust_ty.startswith("Vec<") and default_val == []:
            return True
        if rust_ty.startswith("std::collections::BTreeMap<") and default_val == {}:
            return True
        if rust_ty == "serde_json::Value" and default_val is None:
            return True
        return False

    def _make_default_attr(self, owner: str, hint: str, rust_ty: str, default_val: Any) -> str:
        """Return the serde default attribute (`default` or `default = "..."`)."""
        if self._is_standard_zero_default(rust_ty, default_val):
            return "default"
        if rust_ty == "bool" and default_val is True:
            return 'default = "crate::wire::default_true"'
        fn_name = self.alloc_helper_fn(owner, hint)
        if rust_ty in ("i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize") and isinstance(default_val, int):
            body = str(default_val)
        elif rust_ty in ("f32", "f64") and isinstance(default_val, (int, float)):
            lit = repr(float(default_val))
            body = lit
        elif rust_ty == "String" and isinstance(default_val, str):
            body = f"{rust_str_lit(default_val)}.to_owned()"
        else:
            raw_json = json.dumps(default_val, ensure_ascii=False)
            body = f"serde_json::from_str({rust_str_lit(raw_json)}).expect(\"valid schema default\")"
        self.owner_helpers[owner].append(f"fn {fn_name}() -> {rust_ty} {{\n    {body}\n}}")
        return f'default = "{fn_name}"'

    def _build_field_lines(
        self,
        props: dict[str, Any],
        required: set[str],
        owner: str,
        parent_name: str,
        src_cls: str | None,
        site: str,
        indent: str,
        pub_fields: bool,
        skip_props: set[str] | None = None,
    ) -> tuple[list[str], list[str]]:
        """Emit struct or struct-variant fields; return `(lines, field_rust_types)`."""
        lines: list[str] = []
        field_types: list[str] = []
        used_field_idents: set[str] = set()
        vis = "pub " if pub_fields else ""

        for prop_name, prop_schema in props.items():
            if skip_props and prop_name in skip_props:
                continue
            ident = to_snake(prop_name)
            if ident in used_field_idents:
                raw_base = ident[2:] if ident.startswith("r#") else ident
                i = 2
                while escape_ident(f"{raw_base}_{i}") in used_field_idents:
                    i += 1
                ident = escape_ident(f"{raw_base}_{i}")
            used_field_idents.add(ident)

            is_req = prop_name in required
            recv_opt = isinstance(prop_schema, dict) and prop_schema.get("__recv_opt__", False)
            has_recv_def = isinstance(prop_schema, dict) and "__recv_def__" in prop_schema
            recv_def = prop_schema.get("__recv_def__") if has_recv_def else None

            desc = prop_schema.get("description") if isinstance(prop_schema, dict) else None
            lines.extend(rust_doc(desc, indent))

            field_hint = f"{parent_name}{to_upper_camel(prop_name)}"
            ty = self.type_expr(prop_schema, owner, field_hint, src_cls, f"{site}.{prop_name}", False)

            serde_attrs: list[str] = []
            # Rename if wire key differs from Rust field name (strip `r#` for comparison)
            rust_wire_name = ident[2:] if ident.startswith("r#") else ident
            if rust_wire_name != prop_name or ident.startswith("r#"):
                serde_attrs.append(f"rename = {rust_str_lit(prop_name)}")

            if not is_req:
                # Optional field: wrap in Option<T> unless already Option<...>
                if not (ty.startswith("Option<") and ty.endswith(">")):
                    ty = f"Option<{ty}>"
                serde_attrs.append("default")
                serde_attrs.append('skip_serializing_if = "Option::is_none"')
            elif recv_opt:
                # Required in output, but optional on the wire per receiver schema!
                if ty.startswith("Option<") and ty.endswith(">"):
                    serde_attrs.append("default")
                    serde_attrs.append('skip_serializing_if = "Option::is_none"')
                else:
                    def_attr = self._make_default_attr(owner, f"{parent_name}_{prop_name}", ty, recv_def)
                    serde_attrs.append(def_attr)
            elif isinstance(prop_schema, dict) and "const" in prop_schema and isinstance(prop_schema["const"], str):
                # Const tag field inside a standalone struct (e.g. A2aChanged.type, PendingPrompts.type)
                def_attr = self._make_default_attr(owner, f"{parent_name}_{prop_name}", ty, prop_schema["const"])
                serde_attrs.append(def_attr)
            elif ty.startswith("Option<") and ty.endswith(">"):
                # Nullable field even if in required: accept omission too via default
                serde_attrs.append("default")
                serde_attrs.append('skip_serializing_if = "Option::is_none"')

            if serde_attrs:
                lines.append(f"{indent}#[serde({', '.join(serde_attrs)})]")
            lines.append(f"{indent}{vis}{ident}: {ty},")
            field_types.append(ty)

        return lines, field_types

    def _emit_struct(
        self,
        name: str,
        owner: str,
        node: dict[str, Any],
        src_cls: str | None,
        site: str,
        flatten_enum_name: str | None = None,
    ) -> None:
        props = node.get("properties", {})
        required = set(node.get("required", []))
        doc_lines = rust_doc(node.get("description"))
        field_lines, field_types = self._build_field_lines(
            props, required, owner, name, src_cls, site, "    ", pub_fields=True
        )
        if flatten_enum_name:
            field_lines.append("    #[serde(flatten)]")
            field_lines.append(f"    pub variant: {flatten_enum_name},")
            field_types.append(flatten_enum_name)

        self.stats["structs"] += 1
        self.owner_items[owner].append({
            "kind": "struct",
            "name": name,
            "doc": doc_lines,
            "fields": field_lines,
            "field_types": field_types,
        })
        self.type_info[name] = {
            "kind": "struct",
            "field_types": field_types,
        }

    def _emit_string_enum(
        self,
        name: str,
        owner: str,
        values: list[str],
        desc: str | None,
        variant_docs: dict[str, str] | None = None,
    ) -> None:
        doc_lines = rust_doc(desc)
        lines: list[str] = []
        used: set[str] = set()
        variant_map: dict[str, str] = {}
        for val in values:
            vident = to_upper_camel(val)
            if vident in used:
                i = 2
                while f"{vident}{i}" in used:
                    i += 1
                vident = f"{vident}{i}"
            used.add(vident)
            variant_map[val] = vident
            if variant_docs and val in variant_docs:
                lines.extend(rust_doc(variant_docs[val], "    "))
            if vident != val:
                lines.append(f"    #[serde(rename = {rust_str_lit(val)})]")
            lines.append(f"    {vident},")

        self.stats["string_enums"] += 1
        self.owner_items[owner].append({
            "kind": "string_enum",
            "name": name,
            "doc": doc_lines,
            "body": lines,
        })
        self.type_info[name] = {
            "kind": "string_enum",
            "variants": variant_map,
        }

    def _emit_internally_tagged_enum(
        self,
        name: str,
        owner: str,
        tag_field: str,
        branches: list[dict[str, Any]],
        desc: str | None,
        src_cls: str | None,
        site: str,
    ) -> None:
        doc_lines = rust_doc(desc)
        lines: list[str] = []
        used_variants: set[str] = set()

        for i, b in enumerate(branches):
            props = b.get("properties", {})
            tag_val = props[tag_field]["const"]
            vident = to_upper_camel(tag_val)
            if vident in used_variants:
                n = 2
                while f"{vident}{n}" in used_variants:
                    n += 1
                vident = f"{vident}{n}"
            used_variants.add(vident)

            lines.extend(rust_doc(b.get("description"), "    "))
            if vident != tag_val:
                lines.append(f"    #[serde(rename = {rust_str_lit(tag_val)})]")

            other_props = {pk: pv for pk, pv in props.items() if pk != tag_field}
            if "allOf" in b and len(b["allOf"]) == 1 and "$ref" in b["allOf"][0] and not other_props:
                ref_ty = self.type_expr(b["allOf"][0], owner, f"{name}{vident}", src_cls, f"{site}[{i}]", False)
                lines.append(f"    {vident}({ref_ty}),")
            elif not other_props:
                lines.append(f"    {vident},")
            else:
                req = set(b.get("required", []))
                flines, _ = self._build_field_lines(
                    other_props, req, owner, f"{name}{vident}", src_cls, f"{site}[{i}]", "        ", pub_fields=False
                )
                lines.append(f"    {vident} {{")
                lines.extend(flines)
                lines.append("    },")

        self.stats["tagged_enums"] += 1
        self.owner_items[owner].append({
            "kind": "tagged_enum",
            "name": name,
            "tag": tag_field,
            "doc": doc_lines,
            "body": lines,
        })
        self.type_info[name] = {"kind": "tagged_enum"}

    def _emit_externally_tagged_enum(
        self,
        name: str,
        owner: str,
        branches: list[dict[str, Any]],
        desc: str | None,
        src_cls: str | None,
        site: str,
    ) -> None:
        doc_lines = rust_doc(desc)
        lines: list[str] = []
        used_variants: set[str] = set()

        def alloc_v(raw: str) -> str:
            v = to_upper_camel(raw)
            if v in used_variants:
                n = 2
                while f"{v}{n}" in used_variants:
                    n += 1
                v = f"{v}{n}"
            used_variants.add(v)
            return v

        for i, b in enumerate(branches):
            if "const" in b and isinstance(b["const"], str) and "properties" not in b:
                raw = b["const"]
                vident = alloc_v(raw)
                lines.extend(rust_doc(b.get("description"), "    "))
                if vident != raw:
                    lines.append(f"    #[serde(rename = {rust_str_lit(raw)})]")
                lines.append(f"    {vident},")
            elif "enum" in b and isinstance(b["enum"], list) and all(isinstance(x, str) for x in b["enum"]) and "properties" not in b:
                for raw in b["enum"]:
                    vident = alloc_v(raw)
                    if vident != raw:
                        lines.append(f"    #[serde(rename = {rust_str_lit(raw)})]")
                    lines.append(f"    {vident},")
            elif isinstance(b.get("properties"), dict) and len(b["properties"]) == 1:
                raw = next(iter(b["properties"].keys()))
                payload = b["properties"][raw]
                vident = alloc_v(raw)
                lines.extend(rust_doc(b.get("description"), "    "))
                if vident != raw:
                    lines.append(f"    #[serde(rename = {rust_str_lit(raw)})]")
                # Inline struct variant if payload is an object with properties (and not a $ref)
                if (
                    isinstance(payload, dict)
                    and "$ref" not in payload
                    and "allOf" not in payload
                    and "oneOf" not in payload
                    and "anyOf" not in payload
                    and "properties" in payload
                    and isinstance(payload["properties"], dict)
                ):
                    req = set(payload.get("required", []))
                    flines, _ = self._build_field_lines(
                        payload["properties"], req, owner, f"{name}{vident}", src_cls, f"{site}[{i}].{raw}", "        ", pub_fields=False
                    )
                    lines.append(f"    {vident} {{")
                    lines.extend(flines)
                    lines.append("    },")
                elif (
                    isinstance(payload, dict)
                    and payload.get("type") == "object"
                    and not any(k in payload for k in ("properties", "additionalProperties", "patternProperties", "$ref", "oneOf", "anyOf", "allOf"))
                ):
                    # Bare empty object `{}` variant (e.g. ElementFormAnswer::Cancel {})
                    lines.append(f"    {vident} {{}},")
                else:
                    pty = self.type_expr(payload, owner, f"{name}{vident}", src_cls, f"{site}[{i}].{raw}", False)
                    lines.append(f"    {vident}({pty}),")

        self.stats["ext_tagged_enums"] += 1
        self.owner_items[owner].append({
            "kind": "ext_tagged_enum",
            "name": name,
            "doc": doc_lines,
            "body": lines,
        })
        self.type_info[name] = {"kind": "ext_tagged_enum"}

    def _emit_untagged_enum(
        self,
        name: str,
        owner: str,
        branches: list[Any],
        desc: str | None,
        src_cls: str | None,
        site: str,
    ) -> None:
        doc_lines = rust_doc(desc)
        lines: list[str] = []
        used_variants: set[str] = set()

        def pick_variant_name(b: Any, idx: int) -> str:
            ub = strip_allof_ref(b)
            if isinstance(ub, dict):
                if "$ref" in ub:
                    _, rname = self.resolve_ref_name(ub["$ref"])
                    return rname
                if "properties" in ub and isinstance(ub["properties"], dict):
                    keys = list(ub["properties"].keys())
                    if "headline" in keys:
                        return "Story"
                    if "feeds" in keys:
                        return "Item"
                    if "stories" in keys and "briefs" in keys:
                        return "Edition"
                    if "why" in keys and "status" in keys:
                        return "NotFound"
                    if keys:
                        return to_upper_camel(keys[0])
                t = ub.get("type")
                if t == "boolean":
                    return "Bool"
                if t == "integer":
                    return "Int"
                if t == "number":
                    return "Number"
                if t == "string":
                    return "String"
                if t == "array":
                    return "List"
                if t == "object":
                    return "Object"
            return f"Variant{idx + 1}"

        for i, b in enumerate(branches):
            vident = to_upper_camel(pick_variant_name(b, i))
            if vident in used_variants:
                n = 2
                while f"{vident}{n}" in used_variants:
                    n += 1
                vident = f"{vident}{n}"
            used_variants.add(vident)

            b_desc = b.get("description") if isinstance(b, dict) else None
            lines.extend(rust_doc(b_desc, "    "))

            ub = strip_allof_ref(b)
            if (
                isinstance(ub, dict)
                and "$ref" not in ub
                and "oneOf" not in ub
                and "anyOf" not in ub
                and "properties" in ub
                and isinstance(ub["properties"], dict)
            ):
                req = set(ub.get("required", []))
                flines, _ = self._build_field_lines(
                    ub["properties"], req, owner, f"{name}{vident}", src_cls, f"{site}.anyOf[{i}]", "        ", pub_fields=False
                )
                lines.append(f"    {vident} {{")
                lines.extend(flines)
                lines.append("    },")
            else:
                pty = self.type_expr(ub, owner, f"{name}{vident}", src_cls, f"{site}.anyOf[{i}]", False)
                lines.append(f"    {vident}({pty}),")

        self.stats["untagged_enums"] += 1
        self.owner_items[owner].append({
            "kind": "untagged_enum",
            "name": name,
            "doc": doc_lines,
            "body": lines,
        })
        self.type_info[name] = {"kind": "untagged_enum"}

    def _classify_oneof(self, branches: list[Any]) -> tuple[str, Any]:
        """Classify a `oneOf` list into string_enum / int_tagged / ext_tagged / untagged."""
        if all(isinstance(b, dict) and "const" in b and isinstance(b["const"], str) and "properties" not in b for b in branches):
            return "string_enum", None

        # Check internally tagged
        cprops: list[dict[str, str]] = []
        for b in branches:
            cp: dict[str, str] = {}
            if isinstance(b, dict) and isinstance(b.get("properties"), dict):
                for pk, pv in b["properties"].items():
                    if isinstance(pv, dict) and "const" in pv and isinstance(pv["const"], str):
                        cp[pk] = pv["const"]
            cprops.append(cp)
        common = set.intersection(*(set(c.keys()) for c in cprops)) if cprops else set()
        if common:
            # Prefer "type" or "kind" if multiple const fields happen to be shared
            for preferred in ("type", "kind", "state", "op", "direction"):
                if preferred in common:
                    tag = preferred
                    break
            else:
                tag = sorted(common)[0]
            vals = [c[tag] for c in cprops]
            if len(vals) == len(set(vals)):
                return "int_tagged", tag

        # Check externally tagged (including collapsed `{"enum": [...]}` unit branch like `Key`)
        ext_ok = True
        ext_names: set[str] = set()
        for b in branches:
            if not isinstance(b, dict):
                ext_ok = False
                break
            if "const" in b and isinstance(b["const"], str) and "properties" not in b:
                if b["const"] in ext_names:
                    ext_ok = False
                    break
                ext_names.add(b["const"])
            elif "enum" in b and isinstance(b["enum"], list) and all(isinstance(x, str) for x in b["enum"]) and "properties" not in b:
                for x in b["enum"]:
                    if x in ext_names:
                        ext_ok = False
                        break
                    ext_names.add(x)
            elif isinstance(b.get("properties"), dict) and len(b["properties"]) == 1:
                k = next(iter(b["properties"].keys()))
                if k in ext_names:
                    ext_ok = False
                    break
                ext_names.add(k)
            else:
                ext_ok = False
                break
        if ext_ok and ext_names:
            return "ext_tagged", None

        return "untagged", None

    def _emit_top_level_schema(
        self,
        name: str,
        owner: str,
        node: Any,
        src_cls: str | None,
        site: str,
    ) -> None:
        """Emit a top-level named Rust type definition (struct, enum, or type alias)."""
        if not isinstance(node, dict):
            ty = self.type_expr(node, owner, name, src_cls, site, False)
            self._emit_alias(name, owner, ty, None)
            return

        desc = node.get("description")

        # 1. Struct with flattened oneOf (e.g. Advisory, ContactFile)
        if "properties" in node and "oneOf" in node:
            enum_name = self.alloc_name(f"{name}Variant")
            kind, tag = self._classify_oneof(node["oneOf"])
            if kind == "int_tagged":
                self._emit_internally_tagged_enum(enum_name, owner, tag, node["oneOf"], None, src_cls, f"{site}.oneOf")
            elif kind == "ext_tagged":
                self._emit_externally_tagged_enum(enum_name, owner, node["oneOf"], None, src_cls, f"{site}.oneOf")
            else:
                self._emit_untagged_enum(enum_name, owner, node["oneOf"], None, src_cls, f"{site}.oneOf")
            self._emit_struct(name, owner, node, src_cls, site, flatten_enum_name=enum_name)
            return

        # 2. oneOf
        if "oneOf" in node:
            branches = node["oneOf"]
            kind, tag = self._classify_oneof(branches)
            if kind == "string_enum":
                vals = [b["const"] for b in branches]
                vdocs = {b["const"]: b["description"] for b in branches if isinstance(b.get("description"), str)}
                self._emit_string_enum(name, owner, vals, desc, vdocs)
            elif kind == "int_tagged":
                self._emit_internally_tagged_enum(name, owner, tag, branches, desc, src_cls, site)
            elif kind == "ext_tagged":
                self._emit_externally_tagged_enum(name, owner, branches, desc, src_cls, site)
            else:
                self._emit_untagged_enum(name, owner, branches, desc, src_cls, site)
            return

        # 3. enum (string enum)
        if "enum" in node and isinstance(node["enum"], list) and all(isinstance(v, str) for v in node["enum"]):
            self._emit_string_enum(name, owner, node["enum"], desc)
            return

        # 4. anyOf
        if "anyOf" in node:
            inner, nullable = unwrap_nullable(node)
            if nullable:
                ty = self.type_expr(inner, owner, f"{name}Inner", src_cls, site, False)
                self._emit_alias(name, owner, f"Option<{ty}>", desc)
            else:
                self._emit_untagged_enum(name, owner, node["anyOf"], desc, src_cls, site)
            return

        # 5. Object with properties -> struct
        if "properties" in node and isinstance(node["properties"], dict):
            self._emit_struct(name, owner, node, src_cls, site)
            return

        # 6. Everything else (primitives, arrays, maps, refs, Value) -> type alias
        ty = self.type_expr(node, owner, name, src_cls, site, False)
        self._emit_alias(name, owner, ty, desc)

    def _emit_alias(self, name: str, owner: str, target_ty: str, desc: str | None) -> None:
        self.stats["aliases"] += 1
        self.owner_items[owner].append({
            "kind": "alias",
            "name": name,
            "doc": rust_doc(desc),
            "target": target_ty,
        })
        self.type_info[name] = {
            "kind": "alias",
            "target": target_ty,
        }

    def compute_default_eligible(self) -> set[str]:
        """Compute fixed-point set of generated type names that implement `Default`."""
        default_types: set[str] = set(PRIMITIVE_RUST_TYPES) | {"serde_json::Value"}

        def ty_is_default(ty: str) -> bool:
            ty = ty.strip()
            if ty in default_types:
                return True
            if ty.startswith("Option<") and ty.endswith(">"):
                return True
            if ty.startswith("Vec<") and ty.endswith(">"):
                return True
            if ty.startswith("std::collections::BTreeMap<") and ty.endswith(">"):
                return True
            if ty.startswith("Box<") and ty.endswith(">"):
                return ty_is_default(ty[4:-1])
            if ty.startswith("(") and ty.endswith(")"):
                inner = ty[1:-1].strip()
                if not inner:
                    return True
                # Split top-level tuple elements
                elems = split_top_level_commas(inner)
                return all(ty_is_default(e) for e in elems if e.strip())
            return False

        changed = True
        while changed:
            changed = False
            for name, info in self.type_info.items():
                if name in default_types:
                    continue
                if info["kind"] == "alias":
                    if ty_is_default(info["target"]):
                        default_types.add(name)
                        changed = True
                elif info["kind"] == "struct":
                    if all(ty_is_default(ft) for ft in info["field_types"]):
                        default_types.add(name)
                        changed = True
        return default_types

    def generate_all(self, out_dir: Path) -> None:
        # 1. Generate all deduplicated schema types
        for c in sorted(self.classes, key=lambda cid: (self.cls_to_owner[cid], self.cls_to_name[cid])):
            rep = self.cls_to_rep[c]
            name = self.cls_to_name[c]
            owner = self.cls_to_owner[c]
            self._emit_top_level_schema(name, owner, self.merged[rep], c, rep)

        # 2. Generate methods (may hoist inline types if any existed — none currently, but safe)
        method_defs = self._build_methods()

        # 3. Compute which structs can derive `Default`
        default_types = self.compute_default_eligible()

        # 4. Write files cleanly
        if out_dir.exists():
            shutil.rmtree(out_dir)
        types_dir = out_dir / "types"
        types_dir.mkdir(parents=True, exist_ok=True)

        # Write types/<owner>.rs
        owners_sorted = sorted(self.owner_items.keys())
        for owner in owners_sorted:
            chunks: list[str] = [
                "// Generated by rune-ui/tools/gen_wire.py from openrpc-v1.json. Do not edit.",
                "",
                "use serde::{Deserialize, Serialize};",
                "#[allow(unused_imports)]",
                "use super::*;",
                "",
            ]
            for item in self.owner_items[owner]:
                kind = item["kind"]
                name = item["name"]
                doc = item["doc"]
                if kind == "struct":
                    derives = ["Debug", "Clone", "PartialEq", "Serialize", "Deserialize"]
                    if name in default_types:
                        derives.append("Default")
                    chunks.extend(doc)
                    chunks.append(f"#[derive({', '.join(derives)})]")
                    if item["fields"]:
                        chunks.append(f"pub struct {name} {{")
                        chunks.extend(item["fields"])
                        chunks.append("}")
                    else:
                        chunks.append(f"pub struct {name} {{}}")
                    chunks.append("")
                elif kind == "string_enum":
                    chunks.extend(doc)
                    chunks.append("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]")
                    chunks.append(f"pub enum {name} {{")
                    chunks.extend(item["body"])
                    chunks.append("}")
                    chunks.append("")
                elif kind == "tagged_enum":
                    chunks.extend(doc)
                    chunks.append("#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]")
                    chunks.append(f'#[serde(tag = {rust_str_lit(item["tag"])})]')
                    chunks.append(f"pub enum {name} {{")
                    chunks.extend(item["body"])
                    chunks.append("}")
                    chunks.append("")
                elif kind == "ext_tagged_enum":
                    chunks.extend(doc)
                    chunks.append("#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]")
                    chunks.append(f"pub enum {name} {{")
                    chunks.extend(item["body"])
                    chunks.append("}")
                    chunks.append("")
                elif kind == "untagged_enum":
                    chunks.extend(doc)
                    chunks.append("#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]")
                    chunks.append("#[serde(untagged)]")
                    chunks.append(f"pub enum {name} {{")
                    chunks.extend(item["body"])
                    chunks.append("}")
                    chunks.append("")
                elif kind == "alias":
                    chunks.extend(doc)
                    chunks.append(f"pub type {name} = {item['target']};")
                    chunks.append("")

            if self.owner_helpers.get(owner):
                chunks.append("// Receiver-schema default helpers.")
                for h in self.owner_helpers[owner]:
                    chunks.append(h)
                    chunks.append("")

            (types_dir / f"{owner}.rs").write_text("\n".join(chunks), encoding="utf-8")

        # Write types/mod.rs
        mod_lines = [
            "// Generated by rune-ui/tools/gen_wire.py from openrpc-v1.json. Do not edit.",
            "",
        ]
        for owner in owners_sorted:
            mod_lines.append(f"pub mod {owner};")
        mod_lines.append("")
        for owner in owners_sorted:
            mod_lines.append(f"pub use {owner}::*;")
        mod_lines.append("")
        (types_dir / "mod.rs").write_text("\n".join(mod_lines), encoding="utf-8")

        # Write methods.rs
        (out_dir / "methods.rs").write_text(method_defs, encoding="utf-8")

        # Write event.rs
        event_code, event_variants = self._build_event_rs()
        (out_dir / "event.rs").write_text(event_code, encoding="utf-8")

        # Write mod.rs
        (out_dir / "mod.rs").write_text(self._build_wire_mod_rs(), encoding="utf-8")

        # Write NAMES.md
        (out_dir / "NAMES.md").write_text(self._build_names_md(event_variants), encoding="utf-8")

    def _build_wire_mod_rs(self) -> str:
        return """// Generated by rune-ui/tools/gen_wire.py from openrpc-v1.json. Do not edit.
#![allow(
    dead_code,
    unused_imports,
    clippy::all,
    non_camel_case_types,
    non_snake_case
)]

use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub mod event;
pub mod methods;
pub mod types;

pub use event::Event;

/// One JSON-RPC 2.0 method with positional parameters (`paramStructure: "by-position"`).
///
/// For zero-parameter methods, `Params` is `()`. Note that `serde_json` serializes `()`
/// as `null`; the RPC transport should convert `Value::Null` params to `[]` before sending
/// to jsonrpsee.
pub trait Method {
    const NAME: &'static str;
    type Params: Serialize;
    type Result: DeserializeOwned;
}

/// JSON value that is either an integer or a string (e.g. JSON-RPC subscription IDs).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IntOrString {
    Int(i64),
    Str(String),
}

pub(crate) fn default_true() -> bool {
    true
}
"""

    def _build_methods(self) -> str:
        lines = [
            "// Generated by rune-ui/tools/gen_wire.py from openrpc-v1.json. Do not edit.",
            "",
            "use super::{Method, types};",
            "",
        ]
        methods = [m for m in self.doc["methods"] if not m.get("x-theuth-aliasOf")]
        methods.sort(key=lambda m: m["name"])

        for m in methods:
            mname = m["name"]
            struct_name = to_upper_camel(mname)
            owner = to_mod_name(m.get("x-theuth-owner", "agent"))
            params = m.get("params", [])

            param_types: list[str] = []
            for p in params:
                pname = p["name"]
                preq = p.get("required", False)
                pschema = p["schema"]
                pty = self.type_expr(
                    pschema,
                    owner,
                    f"{struct_name}{to_upper_camel(pname)}",
                    src_cls=None,
                    site=f"param:{mname}.{pname}",
                    in_heap=False,
                    qualify_types=True,
                )
                if not preq and not (pty.startswith("Option<") and pty.endswith(">")):
                    pty = f"Option<{pty}>"
                param_types.append(pty)

            if len(param_types) == 0:
                params_tuple = "()"
            elif len(param_types) == 1:
                params_tuple = f"({param_types[0]},)"
            else:
                params_tuple = "(" + ", ".join(param_types) + ")"

            result_schema = m["result"]["schema"]
            result_ty = self.type_expr(
                result_schema,
                owner,
                f"{struct_name}Result",
                src_cls=None,
                site=f"result:{mname}",
                in_heap=False,
                qualify_types=True,
            )

            desc = m.get("summary") or m.get("description")
            lines.extend(rust_doc(desc))
            if params:
                param_sig = ", ".join(
                    f"`{p['name']}`" + ("" if p.get("required", False) else "?")
                    for p in params
                )
                lines.append(f"/// Positional params: ({param_sig}).")
            lines.append("#[derive(Debug, Clone, Copy, Default)]")
            lines.append(f"pub struct {struct_name};")
            lines.append(f"impl Method for {struct_name} {{")
            lines.append(f"    const NAME: &'static str = {rust_str_lit(mname)};")
            lines.append(f"    type Params = {params_tuple};")
            lines.append(f"    type Result = {result_ty};")
            lines.append("}")
            lines.append("")
            self.stats["methods"] += 1

        return "\n".join(lines)

    def _extract_event_tags(self, schema: Any) -> list[tuple[str, int]]:
        """Extract `(wire_tag, num_required_fields)` pairs from an event schema."""
        def deref(s: Any) -> Any:
            while isinstance(s, dict) and "$ref" in s:
                s = self.schemas[s["$ref"].replace("#/components/schemas/", "")]
            return s

        s = deref(schema)
        if not isinstance(s, dict):
            return []
        tags: list[tuple[str, int]] = []
        props = s.get("properties", {})
        req_count = len(s.get("required", []))
        if isinstance(props, dict) and "type" in props:
            tp = deref(props["type"])
            if isinstance(tp, dict):
                if "const" in tp and isinstance(tp["const"], str):
                    tags.append((tp["const"], req_count))
                elif "enum" in tp and isinstance(tp["enum"], list):
                    tags.extend((x, req_count) for x in tp["enum"] if isinstance(x, str))
        for k in ("oneOf", "anyOf", "allOf"):
            if isinstance(s.get(k), list):
                for sub in s[k]:
                    tags.extend(self._extract_event_tags(sub))
        return tags

    def _build_event_rs(self) -> tuple[str, list[tuple[str, int, str, str]]]:
        """Generate `event.rs` supporting both `subscribe_events` (flat) and `subscribe_topics` (enveloped)."""
        events = sorted(self.doc["x-theuth"]["events"], key=lambda e: (e["topic"], e["version"]))
        variant_entries: list[tuple[str, int, str, str]] = []  # (topic, ver, variant_name, rust_type)
        tag_to_variants: dict[str, list[tuple[int, str, str]]] = defaultdict(list)

        used_v: set[str] = set()
        for e in events:
            topic = e["topic"]
            ver = int(e["version"])
            ref = e["schema"]["$ref"]
            _, rtype = self.resolve_ref_name(ref)
            vname = to_upper_camel(topic)
            if ver != 1:
                vname = f"{vname}V{ver}"
            if vname in used_v:
                n = 2
                while f"{vname}{n}" in used_v:
                    n += 1
                vname = f"{vname}{n}"
            used_v.add(vname)
            variant_entries.append((topic, ver, vname, rtype))
            seen_tags_for_topic: dict[str, int] = {}
            for tag, req_count in self._extract_event_tags(e["schema"]):
                seen_tags_for_topic[tag] = max(seen_tags_for_topic.get(tag, 0), req_count)
            for tag, req_count in seen_tags_for_topic.items():
                tag_to_variants[tag].append((req_count, vname, rtype))

        lines = [
            "// Generated by rune-ui/tools/gen_wire.py from openrpc-v1.json. Do not edit.",
            "",
            "use serde::{Deserialize, Deserializer, Serialize, Serializer};",
            "use super::types;",
            "",
            "/// Notification payload delivered by `subscribe_events` (flat `{\"type\": ...}`)",
            "/// and `subscribe_topics` (enveloped `{\"topic\": ..., \"version\": ..., \"event\": ...}`).",
            "///",
            "/// Unknown topics, versions, or variants deserialize into `Event::Unknown` per",
            "/// `x-theuth.delivery.unknownTopicVersionVariant = \"ignore\"`.",
            "#[derive(Debug, Clone, PartialEq)]",
            "pub enum Event {",
        ]
        for topic, ver, vname, rtype in variant_entries:
            lines.append(f"    /// Topic `{topic}@{ver}`.")
            lines.append(f"    {vname}(types::{rtype}),")
        lines.append("    /// Forward-compatibility fallback for unrecognized topics, versions, or variants.")
        lines.append("    Unknown(serde_json::Value),")
        lines.append("}")
        lines.append("")

        # Helper methods
        lines.append("impl Event {")
        lines.append("    /// Canonical topic name (without `@version`) if recognized.")
        lines.append("    pub fn topic(&self) -> Option<&'static str> {")
        lines.append("        match self {")
        for topic, _ver, vname, _rtype in variant_entries:
            lines.append(f"            Self::{vname}(_) => Some({rust_str_lit(topic)}),")
        lines.append("            Self::Unknown(_) => None,")
        lines.append("        }")
        lines.append("    }")
        lines.append("")
        lines.append("    /// Shortcut for `agent.events@1` notifications.")
        lines.append("    pub fn as_agent(&self) -> Option<&types::AgentEvent> {")
        lines.append("        match self {")
        lines.append("            Self::AgentEvents(e) => Some(e),")
        lines.append("            _ => None,")
        lines.append("        }")
        lines.append("    }")
        lines.append("")
        lines.append("    /// Shortcut for `rpc.stream@1` control items (`PendingPrompts` / `Lagged`).")
        lines.append("    pub fn as_stream_control(&self) -> Option<&types::StreamControl> {")
        lines.append("        match self {")
        lines.append("            Self::RpcStream(e) => Some(e),")
        lines.append("            _ => None,")
        lines.append("        }")
        lines.append("    }")
        lines.append("}")
        lines.append("")

        # Serialize (emits inner flat event payload)
        lines.append("impl Serialize for Event {")
        lines.append("    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {")
        lines.append("        match self {")
        for _topic, _ver, vname, _rtype in variant_entries:
            lines.append(f"            Self::{vname}(v) => v.serialize(serializer),")
        lines.append("            Self::Unknown(v) => v.serialize(serializer),")
        lines.append("        }")
        lines.append("    }")
        lines.append("}")
        lines.append("")

        # Deserialize (supports both subscribe_topics envelope AND subscribe_events flat payload)
        lines.append("impl<'de> Deserialize<'de> for Event {")
        lines.append("    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {")
        lines.append("        let raw = serde_json::Value::deserialize(deserializer)?;")
        lines.append("        let Some(obj) = raw.as_object() else {")
        lines.append("            return Ok(Self::Unknown(raw));")
        lines.append("        };")
        lines.append("")
        lines.append("        // 1. Enveloped `subscribe_topics` format: `{ topic, version, event }`.")
        lines.append('        if let (Some(topic), Some(version), Some(payload)) = (')
        lines.append('            obj.get("topic").and_then(|v| v.as_str()),')
        lines.append('            obj.get("version").and_then(|v| v.as_u64()),')
        lines.append('            obj.get("event"),')
        lines.append("        ) {")
        lines.append("            return Ok(match (topic, version) {")
        for topic, ver, vname, rtype in variant_entries:
            lines.append(
                f"                ({rust_str_lit(topic)}, {ver}) => serde_json::from_value::<types::{rtype}>(payload.clone())"
                f".map(Self::{vname}).unwrap_or_else(|_| Self::Unknown(raw)),"
            )
        lines.append("                _ => Self::Unknown(raw),")
        lines.append("            });")
        lines.append("        }")
        lines.append("")
        lines.append("        // 2. Flat `subscribe_events` format: `{ \"type\": \"...\", ... }`.")
        lines.append('        if let Some(tag) = obj.get("type").and_then(|v| v.as_str()) {')
        lines.append("            match tag {")
        for tag in sorted(tag_to_variants):
            # Sort descending by required field count so specific payloads match before unit-only ones.
            cands = sorted(tag_to_variants[tag], key=lambda item: (-item[0], item[1]))
            if len(cands) == 1:
                _rc, vname, rtype = cands[0]
                lines.append(
                    f"                {rust_str_lit(tag)} => return Ok(serde_json::from_value::<types::{rtype}>(raw.clone())"
                    f".map(Self::{vname}).unwrap_or(Self::Unknown(raw))),"
                )
            else:
                lines.append(f"                {rust_str_lit(tag)} => {{")
                for _rc, vname, rtype in cands:
                    lines.append(
                        f"                    if let Ok(v) = serde_json::from_value::<types::{rtype}>(raw.clone()) {{ return Ok(Self::{vname}(v)); }}"
                    )
                lines.append("                    return Ok(Self::Unknown(raw));")
                lines.append("                }")
        lines.append("                _ => return Ok(Self::Unknown(raw)),")
        lines.append("            }")
        lines.append("        }")
        lines.append("")
        lines.append("        Ok(Self::Unknown(raw))")
        lines.append("    }")
        lines.append("}")
        lines.append("")

        return "\n".join(lines), variant_entries

    def _build_names_md(self, event_variants: list[tuple[str, int, str, str]]) -> str:
        lines = [
            "# OpenRPC Wire Schema → Rust Type Map",
            "",
            "Generated by `rune-ui/tools/gen_wire.py` from `crates/theuth/tests/fixtures/wire/openrpc-v1.json`.",
            "",
            "Structurally identical schemas across scopes (e.g. `SessionId`, `ModelInfo`, `MemoryMode`) are",
            "deduplicated into a single Rust type. `.receiver.` schemas are merged into their `.output.`",
            "counterparts as `#[serde(default)]` / `#[serde(default = \"...\")]` field attributes.",
            "",
            "## Summary",
            "",
            f"- OpenRPC methods: **{self.stats['methods']}** (`crate::wire::methods::*`)",
            f"- OpenRPC component schemas: **{len(self.schemas)}** ({len(self.non_recv)} input/output + {len(self.schemas) - len(self.non_recv)} receiver)",
            f"- Unique Rust types emitted: **{len(self.type_info)}** "
            f"({self.stats['structs']} structs, {self.stats['string_enums']} string enums, "
            f"{self.stats['tagged_enums']} tagged enums, {self.stats['ext_tagged_enums']} ext-tagged enums, "
            f"{self.stats['untagged_enums']} untagged enums, {self.stats['aliases']} type aliases)",
            f"- Event topics: **{len(event_variants)}** (`crate::wire::Event`)",
            f"- Boxed direct `$ref` cycle edges: **{self.stats['boxed_cycle_edges']}**",
            f"- `serde_json::Value` fields/types: **{self.stats['value_genuine']}** genuine untyped JSON + **{self.stats['value_unmappable']}** unmappable fallbacks",
            "",
            "## Schema Key → Rust Type",
            "",
            "| OpenRPC Schema Key | Rust Type (`crate::wire::types::*`) | Owner Module |",
            "|---|---|---|",
        ]
        for k in sorted(self.non_recv):
            c = self.key_to_cls[k]
            rname = self.cls_to_name[c]
            owner = self.cls_to_owner[c]
            lines.append(f"| `{k}` | `{rname}` | `types/{owner}.rs` |")

        lines.extend([
            "",
            "## Event Topics → `crate::wire::Event` Variants",
            "",
            "| Topic | Version | `Event` Variant | Payload Type |",
            "|---|---|---|---|",
        ])
        for topic, ver, vname, rtype in event_variants:
            lines.append(f"| `{topic}` | {ver} | `Event::{vname}` | `types::{rtype}` |")
        lines.append("")
        return "\n".join(lines)


def split_top_level_commas(s: str) -> list[str]:
    """Split a Rust type list by commas at nesting depth 0."""
    parts: list[str] = []
    depth = 0
    start = 0
    for i, ch in enumerate(s):
        if ch in "<([":
            depth += 1
        elif ch in ">)]":
            depth -= 1
        elif ch == "," and depth == 0:
            parts.append(s[start:i])
            start = i + 1
    parts.append(s[start:])
    return parts


def self_check_generated(out_dir: Path) -> list[str]:
    """Verify syntax invariants of all generated Rust files without invoking rustc."""
    errors: list[str] = []
    rs_files = sorted(out_dir.rglob("*.rs"))

    # 1. Check balanced delimiters (stripping comments and strings)
    def strip_strings_and_comments(src: str) -> str:
        out: list[str] = []
        i = 0
        n = len(src)
        while i < n:
            if src[i:i + 2] == "//":
                while i < n and src[i] != "\n":
                    i += 1
            elif src[i] == '"':
                i += 1
                while i < n and src[i] != '"':
                    if src[i] == "\\":
                        i += 2
                    else:
                        i += 1
                i += 1
                out.append('""')
            else:
                out.append(src[i])
                i += 1
        return "".join(out)

    defined_types: dict[str, str] = {}
    defined_methods: dict[str, str] = {}
    defined_helpers_per_file: dict[Path, set[str]] = defaultdict(set)
    referenced_helpers_per_file: dict[Path, set[str]] = defaultdict(set)

    # Builtins + standard library names allowed in type positions
    builtin_type_names = {
        "bool", "i8", "i16", "i32", "i64", "i128", "isize",
        "u8", "u16", "u32", "u64", "u128", "usize",
        "f32", "f64", "String", "Option", "Vec", "Box",
        "BTreeMap", "Value", "IntOrString", "Event", "Method",
        "Serialize", "Deserialize", "DeserializeOwned", "Serializer", "Deserializer",
        "Result", "Self", "Ok", "Some", "None",
    }

    for f in rs_files:
        text = f.read_text(encoding="utf-8")
        cleaned = strip_strings_and_comments(text)

        # Balance check
        stack: list[tuple[str, int]] = []
        pairs = {")": "(", "]": "[", "}": "{"}
        line_no = 1
        for ch in cleaned:
            if ch == "\n":
                line_no += 1
            elif ch in "([{":
                stack.append((ch, line_no))
            elif ch in ")]}":
                if not stack or stack[-1][0] != pairs[ch]:
                    errors.append(f"{f}:{line_no}: unbalanced closing '{ch}'")
                    break
                stack.pop()
        if stack:
            errors.append(f"{f}:{stack[-1][1]}: unclosed '{stack[-1][0]}'")

        # Check illegal raw keywords (`r#self`, `r#Self`, `r#super`, `r#crate`)
        for bad in ("r#self", "r#Self", "r#super", "r#crate"):
            if re.search(rf"\b{re.escape(bad)}\b", cleaned):
                errors.append(f"{f}: illegal raw keyword '{bad}'")

        # Check invalid Rust string escape sequences (`\uXXXX`, `\b`, `\f`)
        for lineno, line in enumerate(text.splitlines(), 1):
            if line.lstrip().startswith("//"):
                continue
            for sm in re.finditer(r'"((?:[^"\\]|\\.)*)"', line):
                if re.search(r"\\(u[0-9a-fA-F]{4}|b|f)", sm.group(1)):
                    errors.append(f"{f}:{lineno}: invalid Rust string escape in {sm.group(0)[:60]}")

        # Collect definitions
        rel = str(f.relative_to(out_dir))
        if rel.startswith("types/") and rel != "types/mod.rs":
            for m in re.finditer(r"^\s*pub\s+(?:struct|enum|type)\s+([A-Za-z_][A-Za-z0-9_]*)\b", cleaned, re.M):
                tname = m.group(1)
                if tname in RUST_PRELUDE_NAMES:
                    errors.append(f"{rel}: type '{tname}' shadows Rust prelude/serde name")
                if tname in defined_types:
                    errors.append(f"Duplicate type name '{tname}' in {rel} and {defined_types[tname]}")
                defined_types[tname] = rel

            # Check duplicate fields within structs
            for m in re.finditer(r"^\s*pub\s+struct\s+([A-Za-z0-9_]+)\s*\{([^}]*)\}", cleaned, re.M | re.S):
                sname, body = m.group(1), m.group(2)
                fseen: set[str] = set()
                for fm in re.finditer(r"^\s*pub\s+(r#[A-Za-z0-9_]+|[A-Za-z_][A-Za-z0-9_]*)\s*:", body, re.M):
                    fn = fm.group(1)
                    if fn in RUST_ALL_KEYWORDS:
                        errors.append(f"{rel}: unescaped keyword field '{fn}' in struct {sname}")
                    if fn in fseen:
                        errors.append(f"{rel}: duplicate field '{fn}' in struct {sname}")
                    fseen.add(fn)

            # Check duplicate variants and variant fields within enums
            enum_lines = text.splitlines()
            ei = 0
            while ei < len(enum_lines):
                em = re.match(r"^pub enum ([A-Za-z0-9_]+) \{", enum_lines[ei])
                if em:
                    ename = em.group(1)
                    vseen: set[str] = set()
                    ei += 1
                    depth = 1
                    vfseen: set[str] = set()
                    while ei < len(enum_lines) and depth > 0:
                        ln = enum_lines[ei]
                        if depth == 1:
                            vm = re.match(r"^\s{4}([A-Za-z0-9_]+)\s*([,{(\n]|$)", ln)
                            if vm and not ln.lstrip().startswith(("//", "#")):
                                vn = vm.group(1)
                                if vn in vseen:
                                    errors.append(f"{rel}: duplicate variant '{vn}' in enum {ename}")
                                vseen.add(vn)
                                if "{" in ln and "}" not in ln:
                                    vfseen = set()
                        elif depth == 2:
                            vfm = re.match(r"^\s{8}(r#[A-Za-z0-9_]+|[a-z_][A-Za-z0-9_]*)\s*:", ln)
                            if vfm:
                                vfn = vfm.group(1)
                                if vfn in RUST_ALL_KEYWORDS:
                                    errors.append(f"{rel}: unescaped keyword variant field '{vfn}' in enum {ename}")
                                if vfn in vfseen:
                                    errors.append(f"{rel}: duplicate variant field '{vfn}' in enum {ename}")
                                vfseen.add(vfn)
                        if not ln.lstrip().startswith("//"):
                            depth += ln.count("{") - ln.count("}")
                        ei += 1
                else:
                    ei += 1

            for m in re.finditer(r"^\s*fn\s+([a-zA-Z_][a-zA-Z0-9_]*)\s*\(", cleaned, re.M):
                defined_helpers_per_file[f].add(m.group(1))
            for m in re.finditer(r'default\s*=\s*"([a-zA-Z_][a-zA-Z0-9_:]*)"', text):
                ref_fn = m.group(1)
                if not ref_fn.startswith("crate::"):
                    referenced_helpers_per_file[f].add(ref_fn)

        elif rel == "methods.rs":
            for m in re.finditer(r"^\s*pub\s+struct\s+([A-Za-z_][A-Za-z0-9_]*)\s*;", cleaned, re.M):
                mname = m.group(1)
                if mname in defined_methods:
                    errors.append(f"Duplicate method struct '{mname}' in methods.rs")
                defined_methods[mname] = rel

    # Check every default helper referenced exists in its file
    for f, refs in referenced_helpers_per_file.items():
        defs = defined_helpers_per_file[f]
        for r in sorted(refs - defs):
            errors.append(f"{f}: undefined serde default helper fn '{r}'")

    # Check every `types::Foo` reference in methods.rs and event.rs is defined in types/
    for fname in ("methods.rs", "event.rs"):
        f = out_dir / fname
        cleaned = strip_strings_and_comments(f.read_text(encoding="utf-8"))
        for m in re.finditer(r"\btypes::([A-Z][A-Za-z0-9_]*)\b", cleaned):
            t = m.group(1)
            if t not in defined_types:
                errors.append(f"{fname}: references undefined types::{t}")

    # Check every UpperCamel type identifier inside types/*.rs is defined (either builtin or in defined_types)
    for f in sorted((out_dir / "types").glob("*.rs")):
        if f.name == "mod.rs":
            continue
        cleaned = strip_strings_and_comments(f.read_text(encoding="utf-8"))
        # Scan type positions: `: <Type>,`, `= <Type>;`, `(<Type>),`, `-> <Type> {`
        type_exprs: list[str] = []
        for m in re.finditer(r"^\s*(?:pub\s+)?(?:r#[a-zA-Z0-9_]+|[a-z_][a-zA-Z0-9_]*)\s*:\s*([^,\n]+),", cleaned, re.M):
            type_exprs.append(m.group(1))
        for m in re.finditer(r"^\s*pub\s+type\s+[A-Za-z0-9_]+\s*=\s*([^;\n]+);", cleaned, re.M):
            type_exprs.append(m.group(1))
        for m in re.finditer(r"^\s*[A-Z][A-Za-z0-9_]*\(([^)\n]+)\),", cleaned, re.M):
            type_exprs.append(m.group(1))
        for m in re.finditer(r"^\s*fn\s+[a-zA-Z0-9_]+\(\)\s*->\s*([^{\n]+)\{", cleaned, re.M):
            type_exprs.append(m.group(1))

        for expr in type_exprs:
            for tok in re.findall(r"\b([A-Z][A-Za-z0-9_]*)\b", expr):
                if tok not in defined_types and tok not in builtin_type_names:
                    errors.append(f"{f.relative_to(out_dir)}: references undefined type '{tok}' in '{expr.strip()}'")

    return errors


def main() -> int:
    script_dir = Path(__file__).resolve().parent
    repo_root = script_dir.parent.parent
    in_path = Path(sys.argv[1]) if len(sys.argv) > 1 else repo_root / "crates/theuth/tests/fixtures/wire/openrpc-v1.json"
    out_dir = Path(sys.argv[2]) if len(sys.argv) > 2 else repo_root / "rune-ui/src/wire"

    with in_path.open("r", encoding="utf-8") as f:
        doc = json.load(f)

    if doc.get("openrpc") != "1.3.2" or "x-theuth" not in doc:
        print(f"ERROR: unexpected OpenRPC document at {in_path}", file=sys.stderr)
        return 1

    gen = Generator(doc)
    gen.generate_all(out_dir)

    errors = self_check_generated(out_dir)

    print("=== gen_wire.py summary ===")
    print(f"Input:              {in_path}")
    print(f"Output:             {out_dir}")
    print(f"Methods:            {gen.stats['methods']}")
    print(f"Input/output keys:  {len(gen.non_recv)} (+ {len(gen.schemas) - len(gen.non_recv)} receiver twins merged)")
    print(f"Unique Rust types:  {len(gen.type_info)}")
    print(f"  Structs:          {gen.stats['structs']}")
    print(f"  String enums:     {gen.stats['string_enums']}")
    print(f"  Tagged enums:     {gen.stats['tagged_enums']}")
    print(f"  Ext-tagged enums: {gen.stats['ext_tagged_enums']}")
    print(f"  Untagged enums:   {gen.stats['untagged_enums']}")
    print(f"  Type aliases:     {gen.stats['aliases']}")
    print(f"Owner files:        {len(gen.owner_items)}")
    print(f"Event topics:       {len(doc['x-theuth']['events'])}")
    print(f"Boxed cycle edges:  {gen.stats['boxed_cycle_edges']}")
    print(f"Value (genuine):    {gen.stats['value_genuine']}")
    print(f"Value (unmappable): {gen.stats['value_unmappable']}")
    if gen.unmappable_value_sites:
        print("  Unmappable sites:", gen.unmappable_value_sites[:10])

    if errors:
        print(f"\nSELF-CHECK FAILED ({len(errors)} errors):", file=sys.stderr)
        for err in errors[:30]:
            print("  -", err, file=sys.stderr)
        return 1
    else:
        print("\nSELF-CHECK PASSED: balanced delimiters, 0 duplicate names, all referenced types & helpers defined.")
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
