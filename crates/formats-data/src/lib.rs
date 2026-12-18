//! Scientific and tabular data formats for the `formats` registry: Parquet, Arrow IPC / Feather v2, CSV/TSV,
//! HDF5, NetCDF 3/4, MATLAB `.mat` (v5/v7 and v7.3) and Zarr v2/v3 (directory or zip store, Blosc included through
//! a pure-Rust decoder). Pure Rust except the bundled zstd codec.

mod arrays;
mod blosc;
mod h5;
mod mat;
mod nc;
mod tabular;
mod util;
mod zarr;

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use serde_json::{Value, json};

use crate::arrays::ArrayStore;
use crate::tabular::{FileSource, TableKind};

/// Register every data format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(TableFormat {
        kind: TableKind::Parquet,
        info: &PARQUET,
    }));
    reg.add(Box::new(TableFormat {
        kind: TableKind::Ipc,
        info: &ARROW,
    }));
    reg.add(Box::new(TableFormat {
        kind: TableKind::Csv,
        info: &CSV,
    }));
    reg.add(Box::new(ArrayFormat {
        kind: ArrayKind::Hdf5,
        info: &HDF5,
    }));
    reg.add(Box::new(ArrayFormat {
        kind: ArrayKind::NetCdf,
        info: &NETCDF,
    }));
    reg.add(Box::new(ArrayFormat {
        kind: ArrayKind::Mat,
        info: &MAT,
    }));
    reg.add(Box::new(ArrayFormat {
        kind: ArrayKind::Zarr,
        info: &ZARR,
    }));
}

const TABLE_OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];
const TARGETS: &[&str] = &[
    "csv", "tsv", "parquet", "json", "jsonl", "arrow", "feather", "svg", "png",
];

static PARQUET: FormatInfo = FormatInfo {
    id: "parquet",
    name: "Apache Parquet",
    family: "data",
    extensions: &["parquet", "parq", "pq"],
    used_for: "Columnar analytics tables (data lakes, pandas/Spark/DuckDB exports, sensor and test logs)",
    ops: TABLE_OPS,
    convert_to: TARGETS,
};

static ARROW: FormatInfo = FormatInfo {
    id: "arrow",
    name: "Apache Arrow IPC / Feather v2",
    family: "data",
    extensions: &["arrow", "feather", "ipc", "arrows"],
    used_for: "Arrow IPC file/stream tables (Feather v2 from pandas/R/polars), zero-copy columnar exchange",
    ops: TABLE_OPS,
    convert_to: TARGETS,
};

static CSV: FormatInfo = FormatInfo {
    id: "csv",
    name: "CSV / TSV",
    family: "data",
    extensions: &["csv", "tsv", "tab"],
    used_for: "Delimited text tables (comma, tab or semicolon; header row; types inferred)",
    ops: TABLE_OPS,
    convert_to: TARGETS,
};

static HDF5: FormatInfo = FormatInfo {
    id: "hdf5",
    name: "HDF5 (Hierarchical Data Format 5)",
    family: "data",
    extensions: &["h5", "hdf5", "he5", "hdf", "h5ad"],
    used_for: "Hierarchical scientific arrays: simulation output, instrument data, ML weights, test-rig recordings",
    ops: TABLE_OPS,
    convert_to: TARGETS,
};

static NETCDF: FormatInfo = FormatInfo {
    id: "netcdf",
    name: "NetCDF 3 (classic/64-bit/CDF-5) and NetCDF-4",
    family: "data",
    extensions: &["nc", "nc4", "cdf", "netcdf"],
    used_for: "Gridded climate, ocean, weather and CFD fields with named dimensions, CF units and coordinates",
    ops: TABLE_OPS,
    convert_to: TARGETS,
};

static MAT: FormatInfo = FormatInfo {
    id: "mat",
    name: "MATLAB MAT-file (v5/v7, v7.3)",
    family: "data",
    extensions: &["mat"],
    used_for: "MATLAB/Simulink workspaces: matrices, structs, cells, tables and strings from engineering analyses",
    ops: TABLE_OPS,
    convert_to: TARGETS,
};

static ZARR: FormatInfo = FormatInfo {
    id: "zarr",
    name: "Zarr v2 / v3 (directory or zip store)",
    family: "data",
    extensions: &["zarr", "zip"],
    used_for: "Chunked cloud-native N-d arrays: xarray/climate datasets, microscopy (OME-Zarr), simulation checkpoints",
    ops: TABLE_OPS,
    convert_to: TARGETS,
};

/// A Zarr directory store (v2 `.zgroup`/`.zarray` or v3 `zarr.json` at its root).
fn is_zarr_dir(path: &Path) -> bool {
    path.is_dir()
        && [".zgroup", ".zarray", "zarr.json"]
            .iter()
            .any(|f| path.join(f).is_file())
}

/// A zip whose head names Zarr metadata keys.
fn is_zarr_zip(head: &[u8]) -> bool {
    head.starts_with(b"PK\x03\x04")
        && [&b"zarr.json"[..], b".zgroup", b".zarray"]
            .iter()
            .any(|k| head.windows(k.len()).any(|w| w == *k))
}

fn is_text(head: &[u8]) -> bool {
    !head.is_empty() && !head.contains(&0)
}

const HDF5_MAGIC: &[u8] = b"\x89HDF\r\n\x1a\n";

fn hdf5_magic(head: &[u8]) -> bool {
    [0usize, 512, 1024, 2048, 4096]
        .iter()
        .any(|&o| head.get(o..o + 8) == Some(HDF5_MAGIC))
}

// ---------------------------------------------------------------------------------------------------------------
// Tables

struct TableFormat {
    kind: TableKind,
    info: &'static FormatInfo,
}

/// The table kind of another file (diff accepts Parquet vs CSV etc.).
fn table_kind_of(path: &Path) -> Result<TableKind, FmtError> {
    let head = formats::read_head(path)?;
    Ok(if head.starts_with(b"PAR1") {
        TableKind::Parquet
    } else if head.starts_with(b"ARROW1")
        || matches!(
            util::ext_of(path).as_str(),
            "arrow" | "feather" | "ipc" | "arrows"
        )
    {
        TableKind::Ipc
    } else {
        TableKind::Csv
    })
}

fn filter_schema() -> Value {
    json!({
        "description": "Row filter. A condition {\"col\",\"op\",\"value\"} with op one of eq, ne, lt, le, gt, ge, contains, starts_with, ends_with, in, not_in, is_null, not_null, between (value [low, high]); a list (AND); {\"all\":[...]}, {\"any\":[...]}, {\"not\":cond}; or a string like \"speed > 3 and site == 'A'\". Numbers compare numerically, other types by their display text (ISO dates compare correctly). On Parquet, row groups whose footer min/max/null counts rule out =, <, <=, >, >=, between, in and is_null conditions are skipped.",
        "anyOf": [{"type": "object"}, {"type": "array"}, {"type": "string"}]
    })
}

fn columns_schema() -> Value {
    json!({"type": "array", "items": {"type": "string"}, "description": "Columns to keep, in order (default: all)."})
}

fn table_query_props() -> serde_json::Map<String, Value> {
    let v = json!({
        "columns": columns_schema(),
        "where": filter_schema(),
        "limit": {"type": "integer", "minimum": 0, "description": "Rows to return in head/sort mode (default 10000; JSON rows are further capped, the rest go to a CSV output)."},
        "offset": {"type": "integer", "minimum": 0, "description": "Rows to skip before `limit` (head/sort mode)."},
        "tail": {"type": "integer", "minimum": 1, "description": "Return the last N matching rows instead of the first."},
        "sample": {"type": "integer", "minimum": 1, "description": "Return a uniform random sample of N matching rows (reservoir sampling)."},
        "seed": {"type": "integer", "description": "Seed for `sample` (default 42)."},
        "sort": {"description": "Sort before limiting: \"col\", \"-col\" (descending), {\"col\",\"desc\"} or a list of those. Group-by results sort by an aggregate label such as \"mean(x)\".", "anyOf": [{"type": "string"}, {"type": "object"}, {"type": "array"}]},
        "group_by": {"description": "Group rows by these columns.", "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
        "agg": {"description": "Aggregates per group: \"count\", \"sum(col)\", \"mean(col)\", \"min(col)\", \"max(col)\", \"std(col)\", \"nunique(col)\" or {\"fn\",\"col\"}; default count.", "anyOf": [{"type": "string"}, {"type": "array"}]},
        "stats": {"description": "true: per-column stats (count, nulls, min, max, mean, std, sum; distinct and top values for text) over the filtered rows; or a list of columns.", "anyOf": [{"type": "boolean"}, {"type": "array", "items": {"type": "string"}}]},
        "count": {"type": "boolean", "description": "Head mode: keep scanning after `limit` to count every match."},
        "csv": {"type": "boolean", "description": "Always write the result rows to a CSV output."}
    });
    v.as_object().cloned().unwrap_or_default()
}

fn render_props() -> serde_json::Map<String, Value> {
    let v = json!({
        "kind": {"type": "string", "enum": ["line", "scatter", "bar", "hist"], "description": "line (default), scatter, bar (category column `x`, count or sum of `y`), hist (histogram of one numeric column)."},
        "x": {"type": "string", "description": "X column (numeric or timestamp; category for bar). Default: row index."},
        "y": {"description": "Y column(s). Default: the first three numeric columns.", "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
        "where": filter_schema(),
        "bins": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Histogram bins (default 30)."},
        "max_points": {"type": "integer", "minimum": 10, "description": "Points per series before stride decimation (default 4000)."},
        "limit": {"type": "integer", "description": "Bars to show for kind=bar (default 40, largest first)."},
        "title": {"type": "string"},
        "width": {"type": "integer", "description": "PNG width in px (default 1600)."}
    });
    v.as_object().cloned().unwrap_or_default()
}

fn convert_props() -> serde_json::Map<String, Value> {
    let v = json!({
        "columns": columns_schema(),
        "where": filter_schema(),
        "limit": {"type": "integer", "minimum": 0, "description": "Rows to write (json/jsonl default 100000, others unlimited)."},
        "compression": {"type": "string", "enum": ["zstd", "snappy", "gzip", "lz4", "none"], "description": "Parquet compression (default zstd)."},
        "row_group_size": {"type": "integer", "minimum": 1, "description": "Parquet rows per row group (default 1M); smaller groups prune better on filtered reads."}
    });
    v.as_object().cloned().unwrap_or_default()
}

fn obj(props: serde_json::Map<String, Value>) -> Value {
    json!({"type": "object", "properties": props, "additionalProperties": false})
}

impl Format for TableFormat {
    fn info(&self) -> &'static FormatInfo {
        self.info
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = util::ext_of(path);
        match self.kind {
            TableKind::Parquet => {
                if head.starts_with(b"PAR1") {
                    100
                } else {
                    0
                }
            }
            TableKind::Ipc => {
                if head.starts_with(b"ARROW1") {
                    100
                } else if head.starts_with(&[0xFF, 0xFF, 0xFF, 0xFF])
                    && self.info.extensions.contains(&ext.as_str())
                {
                    80
                } else {
                    0
                }
            }
            TableKind::Csv => {
                if self.info.extensions.contains(&ext.as_str())
                    && (head.is_empty() || is_text(head))
                {
                    70
                } else {
                    0
                }
            }
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "preview": {"type": "integer", "minimum": 0, "description": "Preview rows (default 5)."}
            }, "additionalProperties": false}),
            Op::Query => obj(table_query_props()),
            Op::Render => obj(render_props()),
            Op::Convert => obj(convert_props()),
            Op::Diff => json!({"type": "object", "properties": {
                "key": {"description": "Key column(s) to match rows; reports added, removed and changed rows with per-cell before/after. Without a key, rows are compared by position.", "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
                "where": filter_schema(),
                "columns": columns_schema()
            }, "additionalProperties": false}),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        tabular::inspect(ctx, self.kind, path, args)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        tabular::query(
            ctx,
            &FileSource {
                kind: self.kind,
                path,
            },
            args,
            &tabular::out_stem(path),
        )
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("table")
            .to_string();
        tabular::render(
            ctx,
            &FileSource {
                kind: self.kind,
                path,
            },
            args,
            &tabular::out_stem(path),
            &title,
        )
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        if matches!(to, "png" | "svg") {
            return self.render(ctx, path, args);
        }
        tabular::convert(
            ctx,
            &FileSource {
                kind: self.kind,
                path,
            },
            to,
            args,
            &tabular::out_stem(path),
        )
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let kb = table_kind_of(b)?;
        tabular::diff(
            ctx,
            &FileSource {
                kind: self.kind,
                path: a,
            },
            &FileSource { kind: kb, path: b },
            args,
            &tabular::out_stem(a),
        )
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Arrays

#[derive(Clone, Copy)]
enum ArrayKind {
    Hdf5,
    NetCdf,
    Mat,
    Zarr,
}

struct ArrayFormat {
    kind: ArrayKind,
    info: &'static FormatInfo,
}

fn open_store(kind: ArrayKind, path: &Path) -> Result<Box<dyn ArrayStore>, FmtError> {
    Ok(match kind {
        ArrayKind::Hdf5 => Box::new(h5::H5Store::open(path)?),
        ArrayKind::NetCdf => Box::new(nc::NcStore::open(path)?),
        ArrayKind::Mat => Box::new(mat::MatStore::open(path)?),
        ArrayKind::Zarr => Box::new(zarr::ZarrStore::open(path)?),
    })
}

/// The store kind of another file (diff accepts e.g. a NetCDF-4 file against an HDF5 one).
fn array_kind_of(path: &Path, fallback: ArrayKind) -> Result<ArrayKind, FmtError> {
    if is_zarr_dir(path) {
        return Ok(ArrayKind::Zarr);
    }
    let head = formats::read_head(path)?;
    let ext = util::ext_of(path);
    Ok(if is_zarr_zip(&head) {
        ArrayKind::Zarr
    } else if head.starts_with(b"MATLAB") {
        ArrayKind::Mat
    } else if head.starts_with(b"CDF")
        || (hdf5_magic(&head) && NETCDF.extensions.contains(&ext.as_str()))
    {
        ArrayKind::NetCdf
    } else if hdf5_magic(&head) {
        ArrayKind::Hdf5
    } else {
        fallback
    })
}

fn var_props() -> serde_json::Map<String, Value> {
    let v = json!({
        "var": {"type": "string", "description": "Array path (\"/group/dataset\"; MATLAB \"/s/field\", \"/s(2)/f\", \"/c{3}\") or a unique leaf name. Default: the first 2-D numeric array, else the largest."},
        "vars": {"type": "array", "items": {"type": "string"}, "description": "Several arrays of the same shape, side by side as columns."},
        "slice": {"description": "Hyperslab per dimension, numpy-style: \"0:100, 5, ::4, :\" or a list of index | null | [start, stop, step]. Negative indices count from the end; missing trailing dims select all.", "anyOf": [{"type": "string"}, {"type": "array"}]}
    });
    v.as_object().cloned().unwrap_or_default()
}

impl Format for ArrayFormat {
    fn info(&self) -> &'static FormatInfo {
        self.info
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = util::ext_of(path);
        let nc_ext = NETCDF.extensions.contains(&ext.as_str());
        match self.kind {
            ArrayKind::Mat => {
                if head.starts_with(b"MATLAB") {
                    100
                } else {
                    0
                }
            }
            ArrayKind::NetCdf => {
                if head.starts_with(b"CDF\x01")
                    || head.starts_with(b"CDF\x02")
                    || head.starts_with(b"CDF\x05")
                {
                    100
                } else if hdf5_magic(head) && nc_ext {
                    95
                } else {
                    0
                }
            }
            ArrayKind::Zarr => {
                if is_zarr_dir(path) {
                    100
                } else if is_zarr_zip(head) {
                    90
                } else {
                    0
                }
            }
            ArrayKind::Hdf5 => {
                if head.starts_with(b"MATLAB") {
                    20
                } else if hdf5_magic(head) {
                    if nc_ext { 40 } else { 90 }
                } else {
                    0
                }
            }
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({"type": "object", "properties": {
                "preview": {"type": "integer", "minimum": 0, "maximum": 64, "description": "Leading values previewed per array (default 8)."}
            }, "additionalProperties": false}),
            Op::Query => {
                let mut p = var_props();
                p.extend(table_query_props());
                p.insert("columns".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Columns of the long-format selection to keep: dimension names (coordinate values when the file has them, else indices) and variable names."}));
                p.insert("stats".into(), json!({"description": "true without `var`: min/max/mean/std/nulls(NaN) of every numeric array; with `var`: stats of the selection.", "anyOf": [{"type": "boolean"}, {"type": "array", "items": {"type": "string"}}]}));
                obj(p)
            }
            Op::Render => {
                let mut p = var_props();
                p.extend(render_props());
                p.insert("kind".into(), json!({"type": "string", "enum": ["heatmap", "line", "scatter", "hist"], "description": "Default: heatmap when two dimensions remain after slicing (leading dims fixed at 0, large dims strided), else a line chart against the coordinate or index."}));
                p.insert("origin".into(), json!({"type": "string", "enum": ["upper", "lower"], "description": "Heatmap row 0 at the top (upper, default) or bottom (lower; default for lat/y rows)."}));
                p.remove("x");
                p.remove("y");
                obj(p)
            }
            Op::Convert => {
                let mut p = var_props();
                p.extend(convert_props());
                obj(p)
            }
            Op::Diff => json!({"type": "object", "properties": {
                "var": {"type": "string", "description": "Also draw this array before/after (2-D: two heatmaps on one colour scale; 1-D: one chart)."},
                "slice": {"description": "Hyperslab for the `var` view.", "anyOf": [{"type": "string"}, {"type": "array"}]},
                "metadata_only": {"type": "boolean", "description": "Skip comparing array values (tree, dtypes, shapes and attributes only)."}
            }, "additionalProperties": false}),
            Op::Edit => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        arrays::inspect(ctx, open_store(self.kind, path)?.as_ref(), args)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        arrays::query(
            ctx,
            open_store(self.kind, path)?.as_ref(),
            args,
            &tabular::out_stem(path),
        )
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        arrays::render(
            ctx,
            open_store(self.kind, path)?.as_ref(),
            args,
            &tabular::out_stem(path),
        )
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        if matches!(to, "png" | "svg") {
            return self.render(ctx, path, args);
        }
        arrays::convert(
            ctx,
            open_store(self.kind, path)?.as_ref(),
            to,
            args,
            &tabular::out_stem(path),
        )
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let sa = open_store(self.kind, a)?;
        let sb = open_store(array_kind_of(b, self.kind)?, b)?;
        arrays::diff(ctx, sa.as_ref(), sb.as_ref(), args, &tabular::out_stem(a))
    }
}
