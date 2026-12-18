//! Columnar tables (Parquet, Arrow IPC / Feather v2, CSV/TSV) on Arrow record batches, and the shared table engine:
//! filters, head/tail/sample/sort, group-by, column stats, charts, conversion and diff. Array formats feed their
//! hyperslabs through the same engine as one-batch tables.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, BooleanArray, Float64Array, UInt32Array};
use arrow::compute::{
    SortColumn, SortOptions, cast, concat_batches, filter_record_batch, lexsort_to_indices, take,
};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use arrow::util::display::{ArrayFormatter, FormatOptions};
use formats::{Ctx, FmtError, OpResult, Output};
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde_json::{Map, Value, json};

use crate::util::{
    Rng, Stats, arg_bool, arg_str, arg_strs, arg_usize, num, oerr, perr, short_num, stem_of,
};

pub(crate) const BATCH: usize = 8192;
/// Rows a sort or a keyed diff may hold in memory.
const MATERIALIZE_CAP: usize = 5_000_000;
/// Default rows written by a row query (JSON rows are capped further by `ctx.max_rows`).
const DEFAULT_LIMIT: usize = 10_000;
const MAX_GROUPS: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableKind {
    Parquet,
    Ipc,
    Csv,
}

pub(crate) type Batches = Box<dyn Iterator<Item = Result<RecordBatch, FmtError>>>;

/// An opened table: its full (unprojected) schema, the projected batch stream and, for Parquet,
/// (row groups read, row groups in the file) after statistics pruning.
pub(crate) struct Table {
    pub schema: SchemaRef,
    pub batches: Batches,
    pub row_groups: Option<(usize, usize)>,
}

fn csv_delimiter(path: &Path) -> u8 {
    match crate::util::ext_of(path).as_str() {
        "tsv" | "tab" => b'\t',
        _ => {
            // Sniff: more tabs than commas on the first line means TSV; semicolons for European CSV.
            let mut head = [0u8; 4096];
            let n = File::open(path)
                .and_then(|mut f| f.read(&mut head))
                .unwrap_or(0);
            let line = head[..n].split(|b| *b == b'\n').next().unwrap_or(&[]);
            let count = |c: u8| line.iter().filter(|b| **b == c).count();
            let (c, t, s) = (count(b','), count(b'\t'), count(b';'));
            if t > c && t >= s {
                b'\t'
            } else if s > c {
                b';'
            } else {
                b','
            }
        }
    }
}

fn csv_schema(path: &Path) -> Result<(SchemaRef, u8), FmtError> {
    let delim = csv_delimiter(path);
    let fmt = arrow::csv::reader::Format::default()
        .with_header(true)
        .with_delimiter(delim);
    let (schema, _) = fmt
        .infer_schema(BufReader::new(File::open(path)?), Some(2000))
        .map_err(perr)?;
    Ok((Arc::new(schema), delim))
}

fn is_ipc_file(path: &Path) -> Result<bool, FmtError> {
    let mut magic = [0u8; 6];
    let mut f = File::open(path)?;
    let n = f.read(&mut magic)?;
    f.seek(SeekFrom::Start(0))?;
    Ok(n == 6 && &magic == b"ARROW1")
}

/// Open `path`, reading only the top-level columns `cols` (indices into the full schema) when given. For Parquet,
/// row groups whose footer statistics prove that `prune` cannot match are skipped.
pub(crate) fn open(
    kind: TableKind,
    path: &Path,
    cols: Option<&[usize]>,
    prune: Option<&Cond>,
) -> Result<Table, FmtError> {
    match kind {
        TableKind::Parquet => {
            let b = ParquetRecordBatchReaderBuilder::try_new(File::open(path)?).map_err(perr)?;
            let schema = b.schema().clone();
            let total = b.metadata().num_row_groups();
            let keep: Vec<usize> = match prune {
                Some(c) => (0..total)
                    .filter(|&i| {
                        rg_may_match(c, b.metadata().row_group(i), b.parquet_schema(), &schema)
                    })
                    .collect(),
                None => (0..total).collect(),
            };
            let row_groups = Some((keep.len(), total));
            let b = b.with_batch_size(BATCH).with_row_groups(keep);
            let b = match cols {
                Some(c) => {
                    let mask = ProjectionMask::roots(b.parquet_schema(), c.iter().copied());
                    b.with_projection(mask)
                }
                None => b,
            };
            let r = b.build().map_err(perr)?;
            Ok(Table {
                schema,
                batches: Box::new(r.map(|b| b.map_err(perr))),
                row_groups,
            })
        }
        TableKind::Ipc => {
            if is_ipc_file(path)? {
                let r = arrow::ipc::reader::FileReader::try_new(
                    BufReader::new(File::open(path)?),
                    cols.map(<[usize]>::to_vec),
                )
                .map_err(perr)?;
                // The reader's schema is projected; keep the full one for column lookups.
                let full = arrow::ipc::reader::FileReader::try_new(
                    BufReader::new(File::open(path)?),
                    None,
                )
                .map_err(perr)?;
                Ok(Table {
                    schema: full.schema(),
                    batches: Box::new(r.map(|b| b.map_err(perr))),
                    row_groups: None,
                })
            } else {
                let r = arrow::ipc::reader::StreamReader::try_new(
                    BufReader::new(File::open(path)?),
                    cols.map(<[usize]>::to_vec),
                )
                .map_err(perr)?;
                let full = arrow::ipc::reader::StreamReader::try_new(
                    BufReader::new(File::open(path)?),
                    None,
                )
                .map_err(perr)?;
                Ok(Table {
                    schema: full.schema(),
                    batches: Box::new(r.map(|b| b.map_err(perr))),
                    row_groups: None,
                })
            }
        }
        TableKind::Csv => {
            let (schema, delim) = csv_schema(path)?;
            let mut b = arrow::csv::ReaderBuilder::new(schema.clone())
                .with_header(true)
                .with_delimiter(delim)
                .with_batch_size(BATCH);
            if let Some(c) = cols {
                b = b.with_projection(c.to_vec());
            }
            let r = b.build(BufReader::new(File::open(path)?)).map_err(perr)?;
            Ok(Table {
                schema,
                batches: Box::new(r.map(|b| b.map_err(perr))),
                row_groups: None,
            })
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Cells

fn is_numeric(dt: &DataType) -> bool {
    dt.is_numeric()
}

fn is_temporal(dt: &DataType) -> bool {
    dt.is_temporal()
}

/// A column as f64 (numbers; temporal values as their integer representation), or None for other types.
pub(crate) fn as_f64(a: &ArrayRef) -> Option<Float64Array> {
    let dt = a.data_type();
    if is_numeric(dt) {
        return cast(a, &DataType::Float64)
            .ok()
            .map(|c| c.as_primitive::<arrow::datatypes::Float64Type>().clone());
    }
    if is_temporal(dt) {
        let i = cast(a, &DataType::Int64).ok()?;
        return cast(&i, &DataType::Float64)
            .ok()
            .map(|c| c.as_primitive::<arrow::datatypes::Float64Type>().clone());
    }
    if matches!(dt, DataType::Boolean) {
        let i = cast(a, &DataType::UInt8).ok()?;
        return cast(&i, &DataType::Float64)
            .ok()
            .map(|c| c.as_primitive::<arrow::datatypes::Float64Type>().clone());
    }
    None
}

fn display_opts() -> FormatOptions<'static> {
    FormatOptions::default().with_null("")
}

/// Every value of a column as display text (None for null).
pub(crate) fn as_strings(a: &dyn Array) -> Result<Vec<Option<String>>, FmtError> {
    let opts = display_opts();
    let f = ArrayFormatter::try_new(a, &opts).map_err(oerr)?;
    Ok((0..a.len())
        .map(|i| (!a.is_null(i)).then(|| f.value(i).to_string()))
        .collect())
}

/// One cell as JSON: numbers and booleans native, everything else as display text.
fn cell_json(a: &ArrayRef, f: &ArrayFormatter<'_>, i: usize) -> Value {
    use arrow::datatypes::*;
    if a.is_null(i) {
        return Value::Null;
    }
    match a.data_type() {
        DataType::Boolean => Value::Bool(a.as_boolean().value(i)),
        DataType::Int8 => a.as_primitive::<Int8Type>().value(i).into(),
        DataType::Int16 => a.as_primitive::<Int16Type>().value(i).into(),
        DataType::Int32 => a.as_primitive::<Int32Type>().value(i).into(),
        DataType::Int64 => a.as_primitive::<Int64Type>().value(i).into(),
        DataType::UInt8 => a.as_primitive::<UInt8Type>().value(i).into(),
        DataType::UInt16 => a.as_primitive::<UInt16Type>().value(i).into(),
        DataType::UInt32 => a.as_primitive::<UInt32Type>().value(i).into(),
        DataType::UInt64 => a.as_primitive::<UInt64Type>().value(i).into(),
        DataType::Float32 => num(a.as_primitive::<Float32Type>().value(i) as f64),
        DataType::Float64 => num(a.as_primitive::<Float64Type>().value(i)),
        _ => Value::String(f.value(i).to_string()),
    }
}

/// Up to `max` rows of a batch as JSON objects.
pub(crate) fn rows_json(batch: &RecordBatch, max: usize) -> Result<Vec<Value>, FmtError> {
    let opts = display_opts();
    let fmts = batch
        .columns()
        .iter()
        .map(|c| ArrayFormatter::try_new(c.as_ref(), &opts))
        .collect::<Result<Vec<_>, _>>()
        .map_err(oerr)?;
    let schema = batch.schema();
    Ok((0..batch.num_rows().min(max))
        .map(|i| {
            let mut m = Map::new();
            for (j, c) in batch.columns().iter().enumerate() {
                m.insert(schema.field(j).name().clone(), cell_json(c, &fmts[j], i));
            }
            Value::Object(m)
        })
        .collect())
}

pub(crate) fn schema_json(schema: &Schema) -> Value {
    Value::Array(
        schema
            .fields()
            .iter()
            .map(|f| {
                let mut m = Map::new();
                m.insert("name".into(), f.name().clone().into());
                m.insert("type".into(), f.data_type().to_string().into());
                m.insert("nullable".into(), f.is_nullable().into());
                if !f.metadata().is_empty() {
                    m.insert("metadata".into(), meta_json(f.metadata().iter()));
                }
                Value::Object(m)
            })
            .collect(),
    )
}

fn meta_json<'a>(it: impl Iterator<Item = (&'a String, &'a String)>) -> Value {
    Value::Object(
        it.map(|(k, v)| (k.clone(), Value::String(v.chars().take(2000).collect())))
            .collect(),
    )
}

fn col_index(schema: &Schema, name: &str) -> Result<usize, FmtError> {
    schema.index_of(name).map_err(|_| {
        let names: Vec<_> = schema
            .fields()
            .iter()
            .map(|f| f.name().as_str())
            .take(40)
            .collect();
        FmtError::Args(format!("no column {name:?}; columns: {}", names.join(", ")))
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Filters

#[derive(Debug)]
pub(crate) enum Cond {
    All(Vec<Cond>),
    Any(Vec<Cond>),
    Not(Box<Cond>),
    Cmp {
        col: String,
        op: CmpOp,
        value: Value,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    StartsWith,
    EndsWith,
    In,
    NotIn,
    IsNull,
    NotNull,
    /// Inclusive range: `value` is `[low, high]`.
    Between,
}

fn parse_op(s: &str) -> Result<CmpOp, FmtError> {
    Ok(match s {
        "eq" | "==" | "=" => CmpOp::Eq,
        "ne" | "!=" | "<>" => CmpOp::Ne,
        "lt" | "<" => CmpOp::Lt,
        "le" | "<=" => CmpOp::Le,
        "gt" | ">" => CmpOp::Gt,
        "ge" | ">=" => CmpOp::Ge,
        "contains" => CmpOp::Contains,
        "starts_with" => CmpOp::StartsWith,
        "ends_with" => CmpOp::EndsWith,
        "in" => CmpOp::In,
        "not_in" => CmpOp::NotIn,
        "is_null" => CmpOp::IsNull,
        "not_null" => CmpOp::NotNull,
        "between" => CmpOp::Between,
        o => return Err(FmtError::Args(format!("unknown filter op {o:?}"))),
    })
}

fn parse_cond(v: &Value) -> Result<Cond, FmtError> {
    match v {
        Value::Array(a) => Ok(Cond::All(
            a.iter().map(parse_cond).collect::<Result<_, _>>()?,
        )),
        Value::Object(o) => {
            if let Some(a) = o.get("all").or_else(|| o.get("and")) {
                return parse_cond(a);
            }
            if let Some(Value::Array(a)) = o.get("any").or_else(|| o.get("or")) {
                return Ok(Cond::Any(
                    a.iter().map(parse_cond).collect::<Result<_, _>>()?,
                ));
            }
            if let Some(n) = o.get("not") {
                return Ok(Cond::Not(Box::new(parse_cond(n)?)));
            }
            let col = o
                .get("col")
                .or_else(|| o.get("column"))
                .and_then(Value::as_str)
                .ok_or_else(|| FmtError::Args("filter needs `col`, or `all`/`any`/`not`".into()))?;
            let op = parse_op(o.get("op").and_then(Value::as_str).unwrap_or("eq"))?;
            let value = o.get("value").cloned().unwrap_or(Value::Null);
            if op == CmpOp::Between && value.as_array().is_none_or(|a| a.len() != 2) {
                return Err(FmtError::Args(
                    "`between` needs `value: [low, high]`".into(),
                ));
            }
            if matches!(op, CmpOp::In | CmpOp::NotIn) && !value.is_array() {
                return Err(FmtError::Args("`in`/`not_in` need an array `value`".into()));
            }
            Ok(Cond::Cmp {
                col: col.to_string(),
                op,
                value,
            })
        }
        Value::String(s) => parse_cond_text(s),
        _ => Err(FmtError::Args(
            "`where` must be an object, an array of conditions or a string".into(),
        )),
    }
}

/// `"col >= 3"`, `"name == 'abc'"`, `"a > 1 and b < 2"`, `"x is_null"` (no parentheses; `or` binds looser than `and`).
fn parse_cond_text(s: &str) -> Result<Cond, FmtError> {
    let ors: Vec<&str> = split_kw(s, " or ");
    if ors.len() > 1 {
        return Ok(Cond::Any(
            ors.into_iter()
                .map(parse_cond_text)
                .collect::<Result<_, _>>()?,
        ));
    }
    let ands: Vec<&str> = split_kw(s, " and ");
    if ands.len() > 1 {
        return Ok(Cond::All(
            ands.into_iter()
                .map(parse_cond_text)
                .collect::<Result<_, _>>()?,
        ));
    }
    let t = s.trim();
    for op in ["is_null", "not_null"] {
        if let Some(c) = t.strip_suffix(op) {
            return Ok(Cond::Cmp {
                col: c.trim().to_string(),
                op: parse_op(op)?,
                value: Value::Null,
            });
        }
    }
    for op in [
        ">=",
        "<=",
        "!=",
        "==",
        "<>",
        ">",
        "<",
        "=",
        " contains ",
        " starts_with ",
        " ends_with ",
    ] {
        if let Some(p) = t.find(op) {
            let col = t[..p].trim().to_string();
            let raw = t[p + op.len()..].trim();
            let value = if let Some(q) = raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
                Value::String(q.to_string())
            } else if let Some(q) = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
                Value::String(q.to_string())
            } else if let Ok(n) = raw.parse::<f64>() {
                num(n)
            } else {
                Value::String(raw.to_string())
            };
            return Ok(Cond::Cmp {
                col,
                op: parse_op(op.trim())?,
                value,
            });
        }
    }
    Err(FmtError::Args(format!(
        "cannot parse filter {s:?}; use e.g. \"col >= 3 and name == 'x'\""
    )))
}

fn split_kw<'a>(s: &'a str, kw: &str) -> Vec<&'a str> {
    let lower = s.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut start = 0;
    while let Some(p) = lower[start..].find(kw) {
        out.push(&s[start..start + p]);
        start += p + kw.len();
    }
    out.push(&s[start..]);
    out
}

impl Cond {
    fn cols(&self, out: &mut Vec<String>) {
        match self {
            Cond::All(v) | Cond::Any(v) => v.iter().for_each(|c| c.cols(out)),
            Cond::Not(c) => c.cols(out),
            Cond::Cmp { col, .. } => {
                if !out.contains(col) {
                    out.push(col.clone())
                }
            }
        }
    }
}

struct ColView {
    nums: Option<Float64Array>,
    strs: Option<Vec<Option<String>>>,
    array: ArrayRef,
}

impl ColView {
    fn strs(&mut self) -> Result<&Vec<Option<String>>, FmtError> {
        if self.strs.is_none() {
            self.strs = Some(as_strings(self.array.as_ref())?);
        }
        Ok(self.strs.as_ref().expect("set above"))
    }
}

fn value_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as u8 as f64),
        _ => None,
    }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn eval(
    c: &Cond,
    batch: &RecordBatch,
    views: &mut HashMap<String, ColView>,
) -> Result<Vec<bool>, FmtError> {
    let n = batch.num_rows();
    match c {
        Cond::All(v) => {
            let mut m = vec![true; n];
            for c in v {
                let r = eval(c, batch, views)?;
                m.iter_mut().zip(r).for_each(|(a, b)| *a &= b);
            }
            Ok(m)
        }
        Cond::Any(v) => {
            let mut m = vec![v.is_empty(); n];
            for c in v {
                let r = eval(c, batch, views)?;
                m.iter_mut().zip(r).for_each(|(a, b)| *a |= b);
            }
            Ok(m)
        }
        Cond::Not(c) => Ok(eval(c, batch, views)?.into_iter().map(|b| !b).collect()),
        Cond::Cmp { col, op, value } => {
            let view = match views.get_mut(col) {
                Some(v) => v,
                None => {
                    let idx = col_index(&batch.schema(), col)?;
                    let array = batch.column(idx).clone();
                    let nums = if matches!(array.data_type(), DataType::Boolean)
                        || is_temporal(array.data_type())
                    {
                        None
                    } else {
                        as_f64(&array)
                    };
                    views.entry(col.clone()).or_insert(ColView {
                        nums,
                        strs: None,
                        array,
                    })
                }
            };
            let array = view.array.clone();
            match op {
                CmpOp::IsNull => return Ok((0..n).map(|i| array.is_null(i)).collect()),
                CmpOp::NotNull => return Ok((0..n).map(|i| !array.is_null(i)).collect()),
                _ => {}
            }
            let ord = |o: std::cmp::Ordering| match op {
                CmpOp::Eq => o.is_eq(),
                CmpOp::Ne => o.is_ne(),
                CmpOp::Lt => o.is_lt(),
                CmpOp::Le => o.is_le(),
                CmpOp::Gt => o.is_gt(),
                CmpOp::Ge => o.is_ge(),
                _ => false,
            };
            let numeric_rhs = value_f64(value);
            if let (Some(nums), true) = (
                &view.nums,
                matches!(
                    op,
                    CmpOp::Eq | CmpOp::Ne | CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge
                ),
            ) && let Some(rhs) = numeric_rhs
            {
                return Ok((0..n)
                    .map(|i| {
                        !nums.is_null(i)
                            && nums.value(i).partial_cmp(&rhs).map(ord).unwrap_or(false)
                    })
                    .collect());
            }
            if let (Some(nums), CmpOp::Between) = (&view.nums, op) {
                let b = value.as_array().expect("checked at parse");
                if let (Some(lo), Some(hi)) = (value_f64(&b[0]), value_f64(&b[1])) {
                    return Ok((0..n)
                        .map(|i| !nums.is_null(i) && (lo..=hi).contains(&nums.value(i)))
                        .collect());
                }
            }
            if let (Some(nums), CmpOp::In | CmpOp::NotIn) = (&view.nums, op) {
                let set: Vec<f64> = value
                    .as_array()
                    .map(|a| a.iter().filter_map(value_f64).collect())
                    .unwrap_or_default();
                let want = *op == CmpOp::In;
                return Ok((0..n)
                    .map(|i| !nums.is_null(i) && (set.contains(&nums.value(i)) == want))
                    .collect());
            }
            let strs = view.strs()?;
            let rhs = value_text(value);
            let set: Vec<String> = value
                .as_array()
                .map(|a| a.iter().map(value_text).collect())
                .unwrap_or_default();
            Ok(strs
                .iter()
                .map(|s| match s {
                    None => false,
                    Some(s) => match op {
                        CmpOp::Contains => s.contains(&rhs),
                        CmpOp::StartsWith => s.starts_with(&rhs),
                        CmpOp::EndsWith => s.ends_with(&rhs),
                        CmpOp::In => set.contains(s),
                        CmpOp::NotIn => !set.contains(s),
                        CmpOp::Between => {
                            set.len() == 2
                                && set[0].as_str() <= s.as_str()
                                && s.as_str() <= set[1].as_str()
                        }
                        _ => ord(s.as_str().cmp(rhs.as_str())),
                    },
                })
                .collect())
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Parquet row-group pruning

/// A footer min/max bound in the same domain the filter compares in.
#[derive(Clone, Debug, PartialEq, PartialOrd)]
enum Bound {
    Num(f64),
    Text(String),
}

/// Footer statistics of one top-level column in one row group.
struct RgStats {
    /// (min, max) when both are present.
    range: Option<(Bound, Bound)>,
    nulls: Option<u64>,
    rows: u64,
}

fn rg_stats(
    rg: &parquet::file::metadata::RowGroupMetaData,
    descr: &parquet::schema::types::SchemaDescriptor,
    arrow: &Schema,
    col: &str,
) -> Option<RgStats> {
    use parquet::file::statistics::Statistics as S;
    // Only columns whose Arrow value domain equals the physical statistics domain: signed integers, floats and
    // UTF-8 (unsigned, decimal, temporal and dictionary-encoded logical types compare differently).
    let numeric = match arrow.field_with_name(col).ok()?.data_type() {
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::Float32
        | DataType::Float64 => true,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => false,
        _ => return None,
    };
    let leaf = descr
        .columns()
        .iter()
        .position(|c| c.path().parts().len() == 1 && c.path().parts()[0] == col)?;
    let st = rg.column(leaf).statistics()?;
    let nulls = st.null_count_opt();
    let num =
        |a: Option<f64>, b: Option<f64>| a.zip(b).map(|(a, b)| (Bound::Num(a), Bound::Num(b)));
    let range = match (st, numeric) {
        (S::Int32(v), true) => num(
            v.min_opt().map(|x| *x as f64),
            v.max_opt().map(|x| *x as f64),
        ),
        (S::Int64(v), true) => num(
            v.min_opt().map(|x| *x as f64),
            v.max_opt().map(|x| *x as f64),
        ),
        (S::Float(v), true) => num(
            v.min_opt().map(|x| *x as f64),
            v.max_opt().map(|x| *x as f64),
        ),
        (S::Double(v), true) => num(v.min_opt().copied(), v.max_opt().copied()),
        (S::ByteArray(v), false) => {
            let t = |b: Option<&parquet::data_type::ByteArray>| {
                b.and_then(|b| b.as_utf8().ok().map(str::to_string))
            };
            t(v.min_opt())
                .zip(t(v.max_opt()))
                .map(|(a, b)| (Bound::Text(a), Bound::Text(b)))
        }
        _ => None,
    };
    let range = range.filter(
        |(a, b)| !matches!((a, b), (Bound::Num(x), Bound::Num(y)) if x.is_nan() || y.is_nan()),
    );
    Some(RgStats {
        range,
        nulls,
        rows: rg.num_rows().max(0) as u64,
    })
}

/// False only when the row group's statistics prove no row can satisfy `c`.
fn rg_may_match(
    c: &Cond,
    rg: &parquet::file::metadata::RowGroupMetaData,
    descr: &parquet::schema::types::SchemaDescriptor,
    arrow: &Schema,
) -> bool {
    match c {
        Cond::All(v) => v.iter().all(|c| rg_may_match(c, rg, descr, arrow)),
        Cond::Any(v) => v.is_empty() || v.iter().any(|c| rg_may_match(c, rg, descr, arrow)),
        Cond::Not(_) => true,
        Cond::Cmp { col, op, value } => {
            let Some(RgStats { range, nulls, rows }) = rg_stats(rg, descr, arrow, col) else {
                return true;
            };
            match op {
                CmpOp::IsNull => return nulls != Some(0),
                CmpOp::NotNull => return nulls.is_none_or(|n| n < rows),
                _ => {}
            }
            if nulls == Some(rows) && rows > 0 {
                // All null: no comparison matches.
                return false;
            }
            let Some((lo, hi)) = range else {
                return true;
            };
            let rhs = |v: &Value| -> Option<Bound> {
                match lo {
                    Bound::Num(_) => value_f64(v).map(Bound::Num),
                    Bound::Text(_) => Some(Bound::Text(value_text(v))),
                }
            };
            let cmp = |v: &Value, f: &dyn Fn(&Bound) -> bool| rhs(v).is_none_or(|r| f(&r));
            match op {
                CmpOp::Eq => cmp(value, &|r| lo <= *r && *r <= hi),
                CmpOp::Lt => cmp(value, &|r| lo < *r),
                CmpOp::Le => cmp(value, &|r| lo <= *r),
                CmpOp::Gt => cmp(value, &|r| hi > *r),
                CmpOp::Ge => cmp(value, &|r| hi >= *r),
                CmpOp::Between => match value.as_array().map(|a| (rhs(&a[0]), rhs(&a[1]))) {
                    Some((Some(a), Some(b))) => hi >= a && lo <= b,
                    _ => true,
                },
                CmpOp::In => value
                    .as_array()
                    .is_none_or(|a| a.iter().any(|v| rhs(v).is_none_or(|r| lo <= r && r <= hi))),
                _ => true,
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Pipeline: projection + filter over a table stream

/// The parsed common arguments: projected columns and the row filter.
pub(crate) struct Plan {
    /// Output column names (None = all).
    pub select: Option<Vec<String>>,
    cond: Option<Cond>,
}

impl Plan {
    pub fn parse(args: &Value) -> Result<Self, FmtError> {
        let select = arg_strs(args, "columns")?;
        let cond = match args.get("where").or_else(|| args.get("filter")) {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_cond(v)?),
        };
        Ok(Plan { select, cond })
    }

    /// Columns the reader must load: the selection, the filter's columns and `extra`.
    pub fn needed(
        &self,
        schema: &Schema,
        extra: &[String],
    ) -> Result<Option<Vec<usize>>, FmtError> {
        let Some(sel) = &self.select else {
            return Ok(None);
        };
        let mut names = sel.clone();
        if let Some(c) = &self.cond {
            c.cols(&mut names);
        }
        for e in extra {
            if !names.contains(e) {
                names.push(e.clone());
            }
        }
        let mut idx = names
            .iter()
            .map(|n| col_index(schema, n))
            .collect::<Result<Vec<_>, _>>()?;
        idx.sort_unstable();
        idx.dedup();
        Ok(Some(idx))
    }

    /// Filter a batch, then keep `select` (plus `extra`) columns in the requested order.
    pub fn apply(&self, batch: &RecordBatch, extra: &[String]) -> Result<RecordBatch, FmtError> {
        let batch = match &self.cond {
            Some(c) => {
                let mut views = HashMap::new();
                let mask = BooleanArray::from(eval(c, batch, &mut views)?);
                filter_record_batch(batch, &mask).map_err(oerr)?
            }
            None => batch.clone(),
        };
        match &self.select {
            None => Ok(batch),
            Some(sel) => {
                let schema = batch.schema();
                let mut idx = Vec::new();
                for n in sel.iter().chain(extra) {
                    let i = col_index(&schema, n)?;
                    if !idx.contains(&i) {
                        idx.push(i);
                    }
                }
                batch.project(&idx).map_err(oerr)
            }
        }
    }
}

/// A source that can be (re)opened with a column projection.
pub(crate) trait Source {
    fn open(&self, cols: Option<&[usize]>, prune: Option<&Cond>) -> Result<Table, FmtError>;
}

pub(crate) struct FileSource<'a> {
    pub kind: TableKind,
    pub path: &'a Path,
}

impl Source for FileSource<'_> {
    fn open(&self, cols: Option<&[usize]>, prune: Option<&Cond>) -> Result<Table, FmtError> {
        open(self.kind, self.path, cols, prune)
    }
}

/// In-memory batches (array hyperslabs).
pub(crate) struct MemSource {
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
}

impl Source for MemSource {
    fn open(&self, cols: Option<&[usize]>, _prune: Option<&Cond>) -> Result<Table, FmtError> {
        let batches = match cols {
            None => self.batches.clone(),
            Some(c) => self
                .batches
                .iter()
                .map(|b| b.project(c).map_err(oerr))
                .collect::<Result<_, _>>()?,
        };
        Ok(Table {
            schema: self.schema.clone(),
            batches: Box::new(batches.into_iter().map(Ok)),
            row_groups: None,
        })
    }
}

/// What a scan read: the full schema and, for Parquet, row groups scanned / total.
pub(crate) struct Scanned {
    pub schema: SchemaRef,
    pub row_groups: Option<(usize, usize)>,
}

impl Scanned {
    /// Add `row_groups_scanned` / `row_groups_total` to a summary.
    pub fn annotate(&self, summary: &mut Value) {
        if let (Some((scanned, total)), Some(o)) = (self.row_groups, summary.as_object_mut()) {
            o.insert("row_groups_scanned".into(), scanned.into());
            o.insert("row_groups_total".into(), total.into());
        }
    }
}

/// The full schema of a source, without reading data.
pub(crate) fn schema_of(src: &dyn Source) -> Result<SchemaRef, FmtError> {
    Ok(src.open(Some(&[]), None)?.schema)
}

/// Stream filtered, projected batches through `f` until it returns false.
pub(crate) fn scan(
    ctx: &Ctx,
    src: &dyn Source,
    plan: &Plan,
    extra: &[String],
    mut f: impl FnMut(RecordBatch) -> Result<bool, FmtError>,
) -> Result<Scanned, FmtError> {
    let full = schema_of(src)?;
    let need = plan.needed(&full, extra)?;
    let t = src.open(need.as_deref(), plan.cond.as_ref())?;
    let row_groups = t.row_groups;
    for b in t.batches {
        ctx.check_deadline()?;
        let b = plan.apply(&b?, extra)?;
        if b.num_rows() > 0 && !f(b)? {
            break;
        }
    }
    Ok(Scanned {
        schema: full,
        row_groups,
    })
}

fn write_csv_batches(path: &Path, batches: &[RecordBatch], delim: u8) -> Result<(), FmtError> {
    let mut w = arrow::csv::WriterBuilder::new()
        .with_delimiter(delim)
        .build(BufWriter::new(File::create(path)?));
    for b in batches {
        w.write(b).map_err(oerr)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Inspect

pub(crate) fn inspect(
    ctx: &Ctx,
    kind: TableKind,
    path: &Path,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let preview_n = arg_usize(args, "preview")?.unwrap_or(5).min(ctx.max_rows);
    let mut summary = Map::new();
    summary.insert("format".into(), format!("{kind:?}").to_lowercase().into());
    summary.insert("file_bytes".into(), crate::util::file_size(path).into());
    match kind {
        TableKind::Parquet => {
            let b = ParquetRecordBatchReaderBuilder::try_new(File::open(path)?).map_err(perr)?;
            let md = b.metadata().clone();
            let fm = md.file_metadata();
            summary.insert("rows".into(), fm.num_rows().into());
            summary.insert("row_groups".into(), md.num_row_groups().into());
            summary.insert("parquet_version".into(), fm.version().into());
            if let Some(c) = fm.created_by() {
                summary.insert("created_by".into(), c.into());
            }
            if let Some(kv) = fm.key_value_metadata() {
                let mut m = Map::new();
                for e in kv {
                    let mut v = e.value.clone().unwrap_or_default();
                    if e.key == "ARROW:schema" {
                        v = format!("<{} bytes>", v.len());
                    } else {
                        ctx.cap_text(&mut v);
                        if v.len() > 2000 {
                            v.truncate(2000);
                            v.push('…');
                        }
                    }
                    m.insert(e.key.clone(), v.into());
                }
                summary.insert("key_value_metadata".into(), Value::Object(m));
            }
            // Per-column chunk statistics from the footer (no data scan).
            let schema = md.file_metadata().schema_descr();
            let mut cols = Vec::new();
            for (ci, c) in schema.columns().iter().enumerate() {
                let mut comp = std::collections::BTreeSet::new();
                let (mut nulls, mut csize, mut usize_) = (0i64, 0i64, 0i64);
                let (mut lo, mut hi): (Option<String>, Option<String>) = (None, None);
                for rg in md.row_groups() {
                    let cc = rg.column(ci);
                    comp.insert(format!("{:?}", cc.compression()));
                    csize += cc.compressed_size();
                    usize_ += cc.uncompressed_size();
                    if let Some(s) = cc.statistics() {
                        nulls += s.null_count_opt().unwrap_or(0) as i64;
                        if let (Some(a), Some(b)) = (stat_text(s, true), stat_text(s, false)) {
                            lo = Some(lo.map_or(a.clone(), |l| min_text(&l, &a, true)));
                            hi = Some(hi.map_or(b.clone(), |h| min_text(&h, &b, false)));
                        }
                    }
                }
                let mut m = Map::new();
                m.insert("path".into(), c.path().string().into());
                m.insert(
                    "physical_type".into(),
                    format!("{:?}", c.physical_type()).into(),
                );
                m.insert(
                    "logical_type".into(),
                    c.logical_type_ref()
                        .map(|l| format!("{l:?}"))
                        .unwrap_or_default()
                        .into(),
                );
                m.insert(
                    "compression".into(),
                    comp.into_iter().collect::<Vec<_>>().join(",").into(),
                );
                m.insert("compressed_bytes".into(), csize.into());
                m.insert("uncompressed_bytes".into(), usize_.into());
                m.insert("null_count".into(), nulls.into());
                if let Some(l) = lo {
                    m.insert("min".into(), l.into());
                }
                if let Some(h) = hi {
                    m.insert("max".into(), h.into());
                }
                cols.push(Value::Object(m));
                if cols.len() >= ctx.max_rows {
                    break;
                }
            }
            summary.insert("column_chunks".into(), Value::Array(cols));
            summary.insert("schema".into(), schema_json(b.schema()));
        }
        TableKind::Ipc => {
            let file = is_ipc_file(path)?;
            summary.insert(
                "ipc_layout".into(),
                if file { "file (Feather v2)" } else { "stream" }.into(),
            );
            let t = open(kind, path, None, None)?;
            summary.insert("schema".into(), schema_json(&t.schema));
            if !t.schema.metadata().is_empty() {
                summary.insert("metadata".into(), meta_json(t.schema.metadata().iter()));
            }
            // IPC has no row count in the footer; count batch rows (metadata-only cost per batch for files).
            let mut rows = 0u64;
            let mut nb = 0u64;
            let t2 = open(kind, path, Some(&[]), None)?;
            for b in t2.batches {
                ctx.check_deadline()?;
                rows += b?.num_rows() as u64;
                nb += 1;
            }
            summary.insert("rows".into(), rows.into());
            summary.insert("batches".into(), nb.into());
        }
        TableKind::Csv => {
            let (schema, delim) = csv_schema(path)?;
            summary.insert("delimiter".into(), (delim as char).to_string().into());
            summary.insert("schema".into(), schema_json(&schema));
            summary.insert("schema_inferred_from_rows".into(), 2000.into());
            let mut rows = 0u64;
            let mut r = BufReader::new(File::open(path)?);
            let mut buf = vec![0u8; 1 << 20];
            loop {
                ctx.check_deadline()?;
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                rows += buf[..n].iter().filter(|b| **b == b'\n').count() as u64;
            }
            summary.insert("rows".into(), rows.saturating_sub(1).into());
            summary.insert(
                "rows_note".into(),
                "line count minus header; quoted newlines count as rows".into(),
            );
        }
    }
    let t = open(kind, path, None, None)?;
    summary.insert("columns".into(), t.schema.fields().len().into());
    let mut preview = Vec::new();
    for b in t.batches {
        let b = b?;
        preview.extend(rows_json(&b, preview_n - preview.len())?);
        if preview.len() >= preview_n {
            break;
        }
    }
    summary.insert("preview".into(), Value::Array(preview));
    Ok(OpResult {
        summary: Value::Object(summary),
        outputs: vec![],
        truncated: false,
    })
}

fn stat_text(s: &parquet::file::statistics::Statistics, min: bool) -> Option<String> {
    use parquet::file::statistics::Statistics as S;
    macro_rules! pick {
        ($v:expr) => {
            if min {
                $v.min_opt().map(|x| format!("{x:?}"))
            } else {
                $v.max_opt().map(|x| format!("{x:?}"))
            }
        };
    }
    match s {
        S::Boolean(v) => pick!(v),
        S::Int32(v) => pick!(v),
        S::Int64(v) => pick!(v),
        S::Int96(v) => pick!(v),
        S::Float(v) => pick!(v),
        S::Double(v) => pick!(v),
        S::ByteArray(v) => {
            let b = if min { v.min_opt() } else { v.max_opt() }?;
            Some(
                b.as_utf8()
                    .map(str::to_string)
                    .unwrap_or_else(|_| format!("{:?}", b.data())),
            )
        }
        S::FixedLenByteArray(v) => {
            let b = if min { v.min_opt() } else { v.max_opt() }?;
            Some(format!("{:?}", b.data()))
        }
    }
    .map(|mut t| {
        if t.len() > 80 {
            t.truncate(80);
            t.push('…');
        }
        t
    })
}

/// Combine footer min/max texts across row groups numerically when both parse, else lexically.
fn min_text(a: &str, b: &str, min: bool) -> String {
    let pick_a = match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => (x <= y) == min,
        _ => (a <= b) == min,
    };
    if pick_a { a.to_string() } else { b.to_string() }
}

// ---------------------------------------------------------------------------------------------------------------
// Query

pub(crate) fn query(
    ctx: &Ctx,
    src: &dyn Source,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let plan = Plan::parse(args)?;
    if args.get("group_by").is_some() || args.get("agg").is_some() {
        return group_query(ctx, src, &plan, args, stem);
    }
    if let Some(s) = args.get("stats")
        && (s.as_bool() == Some(true) || s.is_array() || s.is_string())
    {
        return stats_query(ctx, src, &plan, args);
    }
    rows_query(ctx, src, &plan, args, stem)
}

fn rows_query(
    ctx: &Ctx,
    src: &dyn Source,
    plan: &Plan,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let limit = arg_usize(args, "limit")?
        .or(arg_usize(args, "head")?)
        .unwrap_or(DEFAULT_LIMIT);
    let offset = arg_usize(args, "offset")?.unwrap_or(0);
    let tail = arg_usize(args, "tail")?;
    let sample = arg_usize(args, "sample")?;
    let sort = parse_sort(args)?;
    let sort_cols: Vec<String> = sort.iter().map(|s| s.0.clone()).collect();
    let mut matched = 0u64;
    let mut complete = true;
    let mut kept: Vec<RecordBatch> = Vec::new();
    let mode;
    let scanned;
    if !sort.is_empty() {
        mode = "sort";
        let mut held = 0usize;
        scanned = scan(ctx, src, plan, &sort_cols, |b| {
            matched += b.num_rows() as u64;
            held += b.num_rows();
            if held > MATERIALIZE_CAP {
                return Err(FmtError::TooLarge(format!(
                    "sorting more than {MATERIALIZE_CAP} rows; add a `where` filter or use group_by"
                )));
            }
            kept.push(b);
            Ok(true)
        })?;
        if let Some(first) = kept.first() {
            let all = concat_batches(&first.schema(), &kept).map_err(oerr)?;
            let cols = sort
                .iter()
                .map(|(c, desc)| {
                    Ok(SortColumn {
                        values: all.column(col_index(&all.schema(), c)?).clone(),
                        options: Some(SortOptions {
                            descending: *desc,
                            nulls_first: false,
                        }),
                    })
                })
                .collect::<Result<Vec<_>, FmtError>>()?;
            let idx = lexsort_to_indices(&cols, Some(offset + limit)).map_err(oerr)?;
            let idx = idx.slice(offset.min(idx.len()), idx.len().saturating_sub(offset));
            let cols = all
                .columns()
                .iter()
                .map(|c| take(c.as_ref(), &idx, None))
                .collect::<Result<Vec<_>, _>>()
                .map_err(oerr)?;
            let out = RecordBatch::try_new(all.schema(), cols).map_err(oerr)?;
            // Drop sort-only helper columns that were not selected.
            kept = vec![drop_extra(out, plan)?];
        }
    } else if let Some(n) = tail {
        mode = "tail";
        let mut q: VecDeque<RecordBatch> = VecDeque::new();
        let mut held = 0usize;
        scanned = scan(ctx, src, plan, &[], |b| {
            matched += b.num_rows() as u64;
            held += b.num_rows();
            q.push_back(b);
            while let Some(f) = q.front() {
                if held - f.num_rows() >= n {
                    held -= f.num_rows();
                    q.pop_front();
                } else {
                    break;
                }
            }
            Ok(true)
        })?;
        let mut v: Vec<RecordBatch> = q.into_iter().collect();
        if held > n {
            let first = v[0].clone();
            v[0] = first.slice(held - n, first.num_rows() - (held - n));
        }
        kept = v;
    } else if let Some(n) = sample {
        mode = "sample";
        let mut rng = Rng::new(args.get("seed").and_then(Value::as_u64).unwrap_or(42));
        let mut res: Option<RecordBatch> = None;
        scanned = scan(ctx, src, plan, &[], |b| {
            let base = res.as_ref().map_or(0, RecordBatch::num_rows);
            let mut idx: Vec<u32> = (0..base as u32).collect();
            for i in 0..b.num_rows() {
                matched += 1;
                if idx.len() < n {
                    idx.push((base + i) as u32);
                } else {
                    let j = rng.below(matched) as usize;
                    if j < n {
                        idx[j] = (base + i) as u32;
                    }
                }
            }
            let combined = match &res {
                Some(r) => concat_batches(&b.schema(), [r, &b]).map_err(oerr)?,
                None => b,
            };
            let ia = UInt32Array::from(idx);
            let cols = combined
                .columns()
                .iter()
                .map(|c| take(c.as_ref(), &ia, None))
                .collect::<Result<Vec<_>, _>>()
                .map_err(oerr)?;
            res = Some(RecordBatch::try_new(combined.schema(), cols).map_err(oerr)?);
            Ok(true)
        })?;
        kept = res.into_iter().collect();
    } else {
        mode = "head";
        let mut skip = offset;
        let mut got = 0usize;
        let count_all = arg_bool(args, "count");
        scanned = scan(ctx, src, plan, &[], |b| {
            matched += b.num_rows() as u64;
            if got < limit {
                let mut b = b;
                if skip > 0 {
                    let s = skip.min(b.num_rows());
                    skip -= s;
                    b = b.slice(s, b.num_rows() - s);
                }
                let take_n = (limit - got).min(b.num_rows());
                if take_n > 0 {
                    kept.push(b.slice(0, take_n));
                    got += take_n;
                }
            }
            if got >= limit && !count_all {
                complete = false;
                return Ok(false);
            }
            Ok(true)
        })?;
    }
    let returned: usize = kept.iter().map(RecordBatch::num_rows).sum();
    let mut rows = Vec::new();
    for b in &kept {
        if rows.len() >= ctx.max_rows {
            break;
        }
        rows.extend(rows_json(b, ctx.max_rows - rows.len())?);
    }
    let truncated = returned > rows.len() || !complete;
    let mut outputs = Vec::new();
    if returned > ctx.max_rows || arg_bool(args, "csv") {
        let p = ctx.out_path(&format!("{stem}-query"), "csv");
        write_csv_batches(&p, &kept, b',')?;
        outputs.push(Output::file(p));
    }
    let columns: Vec<String> = match kept.first() {
        Some(b) => b
            .schema()
            .fields()
            .iter()
            .map(|f| f.name().clone())
            .collect(),
        None => plan.select.clone().unwrap_or_else(|| {
            scanned
                .schema
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .collect()
        }),
    };
    let mut s = Map::new();
    s.insert("mode".into(), mode.into());
    s.insert("columns".into(), json!(columns));
    if complete {
        s.insert("matched".into(), matched.into());
    } else {
        s.insert("matched_at_least".into(), matched.into());
        s.insert(
            "note".into(),
            "stopped after `limit` rows; pass \"count\": true to count every match".into(),
        );
    }
    s.insert("returned".into(), returned.into());
    s.insert("rows".into(), Value::Array(rows));
    let mut summary = Value::Object(s);
    scanned.annotate(&mut summary);
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

fn drop_extra(b: RecordBatch, plan: &Plan) -> Result<RecordBatch, FmtError> {
    match &plan.select {
        None => Ok(b),
        Some(sel) => {
            let schema = b.schema();
            let idx = sel
                .iter()
                .map(|n| col_index(&schema, n))
                .collect::<Result<Vec<_>, _>>()?;
            b.project(&idx).map_err(oerr)
        }
    }
}

/// `sort`: "col", "-col" (descending), {"col","desc"}, or a list of those.
fn parse_sort(args: &Value) -> Result<Vec<(String, bool)>, FmtError> {
    let one = |v: &Value| -> Result<(String, bool), FmtError> {
        match v {
            Value::String(s) => Ok(match s.strip_prefix('-') {
                Some(c) => (c.to_string(), true),
                None => (s.clone(), false),
            }),
            Value::Object(o) => Ok((
                o.get("col")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FmtError::Args("sort entry needs `col`".into()))?
                    .to_string(),
                o.get("desc").and_then(Value::as_bool).unwrap_or(false),
            )),
            _ => Err(FmtError::Args("bad `sort` entry".into())),
        }
    };
    match args.get("sort") {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(a)) => a.iter().map(one).collect(),
        Some(v) => Ok(vec![one(v)?]),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AggFn {
    Count,
    Sum,
    Mean,
    Min,
    Max,
    Std,
    Nunique,
}

struct AggSpec {
    func: AggFn,
    col: Option<String>,
}

impl AggSpec {
    fn label(&self) -> String {
        let f = format!("{:?}", self.func).to_lowercase();
        match &self.col {
            Some(c) => format!("{f}({c})"),
            None => f,
        }
    }
}

fn parse_aggs(args: &Value) -> Result<Vec<AggSpec>, FmtError> {
    let func = |s: &str| -> Result<AggFn, FmtError> {
        Ok(match s {
            "count" => AggFn::Count,
            "sum" => AggFn::Sum,
            "mean" | "avg" => AggFn::Mean,
            "min" => AggFn::Min,
            "max" => AggFn::Max,
            "std" => AggFn::Std,
            "nunique" | "count_distinct" => AggFn::Nunique,
            o => return Err(FmtError::Args(format!("unknown aggregate {o:?}"))),
        })
    };
    let one = |v: &Value| -> Result<AggSpec, FmtError> {
        match v {
            Value::String(s) => {
                // "count", "mean(x)", "x:mean"
                if let Some((f, rest)) = s.split_once('(') {
                    Ok(AggSpec {
                        func: func(f.trim())?,
                        col: Some(rest.trim_end_matches(')').trim().to_string()),
                    })
                } else if let Some((c, f)) = s.split_once(':') {
                    Ok(AggSpec {
                        func: func(f.trim())?,
                        col: Some(c.trim().to_string()),
                    })
                } else {
                    Ok(AggSpec {
                        func: func(s.trim())?,
                        col: None,
                    })
                }
            }
            Value::Object(o) => Ok(AggSpec {
                func: func(
                    o.get("fn")
                        .or_else(|| o.get("func"))
                        .and_then(Value::as_str)
                        .unwrap_or("count"),
                )?,
                col: o.get("col").and_then(Value::as_str).map(str::to_string),
            }),
            _ => Err(FmtError::Args("bad `agg` entry".into())),
        }
    };
    let aggs = match args.get("agg") {
        None | Some(Value::Null) => vec![AggSpec {
            func: AggFn::Count,
            col: None,
        }],
        Some(Value::Array(a)) => a.iter().map(one).collect::<Result<_, _>>()?,
        Some(v) => vec![one(v)?],
    };
    for a in &aggs {
        if a.col.is_none() && !matches!(a.func, AggFn::Count) {
            return Err(FmtError::Args(format!(
                "aggregate {:?} needs a column",
                a.func
            )));
        }
    }
    Ok(aggs)
}

#[derive(Default, Clone)]
struct Acc {
    rows: u64,
    stats: Vec<Stats>,
    distinct: Vec<std::collections::HashSet<String>>,
}

fn group_query(
    ctx: &Ctx,
    src: &dyn Source,
    plan: &Plan,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let keys = arg_strs(args, "group_by")?.unwrap_or_default();
    let aggs = parse_aggs(args)?;
    let mut extra = keys.clone();
    for a in &aggs {
        if let Some(c) = &a.col
            && !extra.contains(c)
        {
            extra.push(c.clone());
        }
    }
    let mut groups: HashMap<Vec<String>, Acc> = HashMap::new();
    let mut order: Vec<Vec<String>> = Vec::new();
    let mut matched = 0u64;
    // Read only the key and aggregate columns (plus the filter's).
    let plan = Plan {
        select: Some(extra),
        cond: plan.cond.as_ref().map(clone_cond),
    };
    let scanned = scan(ctx, src, &plan, &[], |b| {
        let schema = b.schema();
        let key_cols = keys
            .iter()
            .map(|k| as_strings(b.column(col_index(&schema, k)?).as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        let agg_nums: Vec<Option<Float64Array>> = aggs
            .iter()
            .map(|a| match &a.col {
                Some(c) => Ok(as_f64(b.column(col_index(&schema, c)?))),
                None => Ok(None),
            })
            .collect::<Result<_, FmtError>>()?;
        let agg_strs: Vec<Option<Vec<Option<String>>>> = aggs
            .iter()
            .map(|a| match (&a.col, a.func) {
                (Some(c), AggFn::Nunique) => {
                    Ok(Some(as_strings(b.column(col_index(&schema, c)?).as_ref())?))
                }
                _ => Ok(None),
            })
            .collect::<Result<_, FmtError>>()?;
        for (a, n) in aggs.iter().zip(&agg_nums) {
            if n.is_none() && !matches!(a.func, AggFn::Count | AggFn::Nunique) {
                return Err(FmtError::Args(format!(
                    "{} needs a numeric column",
                    a.label()
                )));
            }
        }
        for i in 0..b.num_rows() {
            matched += 1;
            let key: Vec<String> = key_cols
                .iter()
                .map(|c| c[i].clone().unwrap_or_else(|| "null".into()))
                .collect();
            let acc = match groups.get_mut(&key) {
                Some(a) => a,
                None => {
                    if groups.len() >= MAX_GROUPS {
                        return Err(FmtError::TooLarge(format!("more than {MAX_GROUPS} groups")));
                    }
                    order.push(key.clone());
                    groups.entry(key).or_insert_with(|| Acc {
                        rows: 0,
                        stats: vec![Stats::default(); aggs.len()],
                        distinct: vec![Default::default(); aggs.len()],
                    })
                }
            };
            acc.rows += 1;
            for (j, a) in aggs.iter().enumerate() {
                if let Some(n) = &agg_nums[j] {
                    acc.stats[j].push((!n.is_null(i)).then(|| n.value(i)));
                }
                if let (AggFn::Nunique, Some(s)) = (a.func, &agg_strs[j])
                    && let Some(v) = &s[i]
                    && acc.distinct[j].len() < 1_000_000
                {
                    acc.distinct[j].insert(v.clone());
                }
                if let (AggFn::Count, Some(_)) = (a.func, &a.col) {
                    // count(col) = non-null values; numeric columns are tracked by stats, others here.
                    if agg_nums[j].is_none() {
                        let c = b.column(col_index(&schema, a.col.as_deref().unwrap_or_default())?);
                        if !c.is_null(i) {
                            acc.stats[j].count += 1;
                        }
                    }
                }
            }
        }
        Ok(true)
    })?;
    // Rows: key columns then one column per aggregate.
    let mut table: Vec<(Vec<String>, Vec<Value>)> = order
        .into_iter()
        .map(|k| {
            let acc = &groups[&k];
            let vals = aggs
                .iter()
                .enumerate()
                .map(|(j, a)| {
                    let s = &acc.stats[j];
                    match a.func {
                        AggFn::Count if a.col.is_none() => acc.rows.into(),
                        AggFn::Count => s.count.into(),
                        AggFn::Sum => num(s.sum),
                        AggFn::Mean => s.mean().map(num).unwrap_or(Value::Null),
                        AggFn::Min => {
                            if s.count > 0 {
                                num(s.min)
                            } else {
                                Value::Null
                            }
                        }
                        AggFn::Max => {
                            if s.count > 0 {
                                num(s.max)
                            } else {
                                Value::Null
                            }
                        }
                        AggFn::Std => s.std().map(num).unwrap_or(Value::Null),
                        AggFn::Nunique => acc.distinct[j].len().into(),
                    }
                })
                .collect();
            (k, vals)
        })
        .collect();
    let labels: Vec<String> = aggs.iter().map(AggSpec::label).collect();
    // Sort: explicit `sort` on a key or aggregate label, else by the first aggregate descending.
    let sort = parse_sort(args)?;
    let (scol, desc) = sort.first().cloned().unwrap_or((labels[0].clone(), true));
    let si = labels.iter().position(|l| *l == scol);
    let ki = keys.iter().position(|k| *k == scol);
    table.sort_by(|a, b| {
        let o = match (si, ki) {
            (Some(i), _) => {
                let x = a.1[i].as_f64().unwrap_or(f64::NEG_INFINITY);
                let y = b.1[i].as_f64().unwrap_or(f64::NEG_INFINITY);
                x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
            }
            (None, Some(i)) => match (a.0[i].parse::<f64>(), b.0[i].parse::<f64>()) {
                (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
                _ => a.0[i].cmp(&b.0[i]),
            },
            _ => std::cmp::Ordering::Equal,
        };
        if desc { o.reverse() } else { o }
    });
    let limit = arg_usize(args, "limit")?.unwrap_or(usize::MAX);
    table.truncate(limit);
    let headers: Vec<String> = keys.iter().cloned().chain(labels.iter().cloned()).collect();
    let rows: Vec<Value> = table
        .iter()
        .take(ctx.max_rows)
        .map(|(k, v)| {
            let mut m = Map::new();
            for (h, x) in keys.iter().zip(k) {
                m.insert(h.clone(), x.clone().into());
            }
            for (h, x) in labels.iter().zip(v) {
                m.insert(h.clone(), x.clone());
            }
            Value::Object(m)
        })
        .collect();
    let mut outputs = Vec::new();
    if table.len() > ctx.max_rows || arg_bool(args, "csv") {
        let p = ctx.out_path(&format!("{stem}-groups"), "csv");
        let body: Vec<Vec<String>> = table
            .iter()
            .map(|(k, v)| {
                k.iter()
                    .cloned()
                    .chain(v.iter().map(|x| match x {
                        Value::Null => String::new(),
                        o => o.to_string(),
                    }))
                    .collect()
            })
            .collect();
        formats::table::write_csv(&headers, &body, &p)?;
        outputs.push(Output::file(p));
    }
    let truncated = table.len() > rows.len();
    let mut summary = json!({"mode": "group_by", "group_by": keys, "aggregates": labels, "matched": matched, "groups": table.len(), "rows": rows});
    scanned.annotate(&mut summary);
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

/// Per-column statistics accumulated over a stream.
pub(crate) struct ColStats {
    pub name: String,
    pub dtype: String,
    pub num: Option<Stats>,
    pub nulls: u64,
    pub rows: u64,
    pub top: HashMap<String, u64>,
    pub top_overflow: bool,
}

impl ColStats {
    fn new(f: &Field) -> Self {
        ColStats {
            name: f.name().clone(),
            dtype: f.data_type().to_string(),
            num: None,
            nulls: 0,
            rows: 0,
            top: HashMap::new(),
            top_overflow: false,
        }
    }
    fn push(&mut self, a: &ArrayRef) -> Result<(), FmtError> {
        self.rows += a.len() as u64;
        self.nulls += a.null_count() as u64;
        let numeric = is_numeric(a.data_type());
        if numeric {
            let f = as_f64(a).expect("numeric casts to f64");
            let s = self.num.get_or_insert_with(Stats::default);
            for i in 0..f.len() {
                if !f.is_null(i) {
                    s.push(Some(f.value(i)));
                }
            }
        } else if !self.top_overflow {
            for v in as_strings(a.as_ref())?.into_iter().flatten() {
                if self.top.len() >= 10_000 && !self.top.contains_key(&v) {
                    self.top_overflow = true;
                    break;
                }
                *self.top.entry(v).or_default() += 1;
            }
        }
        Ok(())
    }
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("type".into(), self.dtype.clone().into());
        m.insert("rows".into(), self.rows.into());
        m.insert("nulls".into(), self.nulls.into());
        if let Some(s) = &self.num {
            if let Value::Object(o) = s.to_json() {
                for (k, v) in o {
                    if k != "nulls" {
                        m.insert(k, v);
                    }
                }
            }
        } else if !self.top.is_empty() || self.top_overflow {
            if self.top_overflow {
                m.insert("distinct_at_least".into(), self.top.len().into());
            } else {
                m.insert("distinct".into(), self.top.len().into());
            }
            let mut top: Vec<_> = self.top.iter().collect();
            top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            m.insert(
                "top".into(),
                Value::Array(
                    top.into_iter()
                        .take(5)
                        .map(|(k, v)| json!({"value": k, "count": v}))
                        .collect(),
                ),
            );
        }
        Value::Object(m)
    }
}

pub(crate) fn column_stats(
    ctx: &Ctx,
    src: &dyn Source,
    plan: &Plan,
) -> Result<(Vec<ColStats>, u64, Scanned), FmtError> {
    let mut stats: Vec<ColStats> = Vec::new();
    let mut rows = 0u64;
    let scanned = scan(ctx, src, plan, &[], |b| {
        if stats.is_empty() {
            stats = b
                .schema()
                .fields()
                .iter()
                .map(|f| ColStats::new(f))
                .collect();
        }
        rows += b.num_rows() as u64;
        for (s, c) in stats.iter_mut().zip(b.columns()) {
            s.push(c)?;
        }
        Ok(true)
    })?;
    Ok((stats, rows, scanned))
}

fn stats_query(
    ctx: &Ctx,
    src: &dyn Source,
    plan: &Plan,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let mut plan_cols = Plan {
        select: plan.select.clone(),
        cond: None,
    };
    if let Some(cols) = arg_strs(args, "stats").ok().flatten() {
        plan_cols.select = Some(cols);
    }
    let plan = Plan {
        select: plan_cols.select,
        cond: Plan::parse(args)?.cond,
    };
    let (stats, rows, scanned) = column_stats(ctx, src, &plan)?;
    let mut m = Map::new();
    for s in stats.iter().take(ctx.max_rows) {
        m.insert(s.name.clone(), s.to_json());
    }
    let mut summary = json!({"mode": "stats", "rows": rows, "columns": Value::Object(m)});
    scanned.annotate(&mut summary);
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated: stats.len() > ctx.max_rows,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Render

pub(crate) fn render(
    ctx: &Ctx,
    src: &dyn Source,
    args: &Value,
    stem: &str,
    title: &str,
) -> Result<OpResult, FmtError> {
    let plan = Plan::parse(args)?;
    let schema = schema_of(src)?;
    let kind = arg_str(args, "kind").unwrap_or("line");
    let width = arg_usize(args, "width")?.unwrap_or(1600) as u32;
    let x = arg_str(args, "x").map(str::to_string);
    let numeric_cols: Vec<String> = schema
        .fields()
        .iter()
        .filter(|f| is_numeric(f.data_type()) && Some(f.name()) != x.as_ref())
        .map(|f| f.name().clone())
        .collect();
    let mut ys = arg_strs(args, "y")?.unwrap_or_default();
    let title = arg_str(args, "title")
        .map(str::to_string)
        .unwrap_or_else(|| title.to_string());
    match kind {
        "hist" | "histogram" => {
            let col = ys
                .first()
                .cloned()
                .or_else(|| numeric_cols.first().cloned())
                .ok_or_else(|| FmtError::Args("no numeric column to plot; pass `y`".into()))?;
            let mut vals = Vec::new();
            collect_f64(ctx, src, &plan, std::slice::from_ref(&col), |row| {
                vals.push(row[0])
            })?;
            let bins = arg_usize(args, "bins")?.unwrap_or(30).clamp(1, 500);
            let (labels, counts, summary) = histogram(&vals, bins);
            let spec = json!({"kind": "bar", "title": title, "x_label": col, "y_label": "count", "x": labels,
                "series": [{"name": col, "values": counts}]});
            let outputs = chart_outputs(ctx, &spec, stem, width)?;
            Ok(OpResult {
                summary: json!({"kind": "histogram", "column": col, "bins": bins, "values": summary}),
                outputs,
                truncated: false,
            })
        }
        "bar" => {
            let x =
                x.ok_or_else(|| FmtError::Args("bar charts need `x` (a category column)".into()))?;
            let agg = match ys.first() {
                Some(y) => json!([format!("sum({y})")]),
                None => json!(["count"]),
            };
            let mut gargs = args.clone();
            gargs["group_by"] = json!([x.clone()]);
            gargs["agg"] = agg;
            gargs["limit"] = json!(arg_usize(args, "limit")?.unwrap_or(40));
            let r = group_query(ctx, src, &plan, &gargs, stem)?;
            let rows = r.summary["rows"].as_array().cloned().unwrap_or_default();
            let label = r.summary["aggregates"][0]
                .as_str()
                .unwrap_or("count")
                .to_string();
            let xs: Vec<Value> = rows.iter().map(|r| r[&x].clone()).collect();
            let vs: Vec<Value> = rows.iter().map(|r| r[&label].clone()).collect();
            let spec = json!({"kind": "bar", "title": title, "x_label": x, "y_label": label, "x": xs, "series": [{"name": label, "values": vs}]});
            let outputs = chart_outputs(ctx, &spec, stem, width)?;
            Ok(OpResult {
                summary: json!({"kind": "bar", "x": x, "value": label, "bars": rows.len(), "groups": r.summary["groups"]}),
                outputs,
                truncated: false,
            })
        }
        "line" | "scatter" => {
            if ys.is_empty() {
                ys = numeric_cols.iter().take(3).cloned().collect();
            }
            if ys.is_empty() {
                return Err(FmtError::Args("no numeric column to plot; pass `y`".into()));
            }
            let mut cols = ys.clone();
            if let Some(x) = &x {
                cols.insert(0, x.clone());
            }
            let max_points = arg_usize(args, "max_points")?.unwrap_or(4000).max(10);
            let mut data: Vec<Vec<f64>> = Vec::new();
            collect_f64(ctx, src, &plan, &cols, |row| data.push(row.to_vec()))?;
            let total = data.len();
            let step = total.div_ceil(max_points).max(1);
            let xs: Vec<Value> = if x.is_some() {
                data.iter().step_by(step).map(|r| num(r[0])).collect()
            } else {
                (0..total)
                    .step_by(step)
                    .map(|i| Value::from(i as u64))
                    .collect()
            };
            let off = usize::from(x.is_some());
            let series: Vec<Value> = ys
                .iter()
                .enumerate()
                .map(|(j, n)| {
                    json!({"name": n, "values": data.iter().step_by(step).map(|r| {
                    let v = r[off + j];
                    if v.is_finite() { num(v) } else { Value::Null }
                }).collect::<Vec<_>>()})
                })
                .collect();
            let x_label = match &x {
                Some(x) => {
                    let f = schema.field_with_name(x).map_err(oerr)?;
                    if is_temporal(f.data_type()) {
                        format!("{x} ({})", f.data_type())
                    } else {
                        x.clone()
                    }
                }
                None => "row".to_string(),
            };
            let spec = json!({"kind": kind, "title": title, "x_label": x_label, "y_label": if ys.len() == 1 { ys[0].clone() } else { String::new() },
                "x": xs, "series": series});
            let outputs = chart_outputs(ctx, &spec, stem, width)?;
            Ok(OpResult {
                summary: json!({"kind": kind, "x": x.unwrap_or_else(|| "row index".into()), "y": ys, "points": total, "plotted": total.div_ceil(step), "step": step}),
                outputs,
                truncated: step > 1,
            })
        }
        o => Err(FmtError::Args(format!(
            "unknown chart kind {o:?}: line, scatter, bar or hist"
        ))),
    }
}

/// Stream rows of `cols` as f64 (null/unparseable = NaN).
pub(crate) fn collect_f64(
    ctx: &Ctx,
    src: &dyn Source,
    plan: &Plan,
    cols: &[String],
    mut f: impl FnMut(&[f64]),
) -> Result<(), FmtError> {
    let plan = Plan {
        select: Some(cols.to_vec()),
        cond: plan.cond.as_ref().map(clone_cond),
    };
    let mut held = 0usize;
    scan(ctx, src, &plan, &[], |b| {
        let arrays: Vec<Float64Array> = b
            .columns()
            .iter()
            .zip(b.schema().fields())
            .map(|(c, fl)| {
                as_f64(c).ok_or_else(|| {
                    FmtError::Args(format!(
                        "column {:?} ({}) is not numeric",
                        fl.name(),
                        fl.data_type()
                    ))
                })
            })
            .collect::<Result<_, _>>()?;
        let mut row = vec![0.0; arrays.len()];
        for i in 0..b.num_rows() {
            for (j, a) in arrays.iter().enumerate() {
                row[j] = if a.is_null(i) { f64::NAN } else { a.value(i) };
            }
            f(&row);
        }
        held += b.num_rows();
        if held > 50_000_000 {
            return Err(FmtError::TooLarge(
                "more than 50M rows to plot; add a `where` filter".into(),
            ));
        }
        Ok(true)
    })?;
    Ok(())
}

fn clone_cond(c: &Cond) -> Cond {
    match c {
        Cond::All(v) => Cond::All(v.iter().map(clone_cond).collect()),
        Cond::Any(v) => Cond::Any(v.iter().map(clone_cond).collect()),
        Cond::Not(c) => Cond::Not(Box::new(clone_cond(c))),
        Cond::Cmp { col, op, value } => Cond::Cmp {
            col: col.clone(),
            op: *op,
            value: value.clone(),
        },
    }
}

/// Bin labels (centres), counts and a stats summary.
pub(crate) fn histogram(vals: &[f64], bins: usize) -> (Vec<String>, Vec<u64>, Value) {
    let mut st = Stats::default();
    vals.iter().for_each(|v| st.push(Some(*v)));
    if st.count == 0 {
        return (vec![], vec![], st.to_json());
    }
    let (lo, hi) = (st.min, st.max);
    let w = if hi > lo {
        (hi - lo) / bins as f64
    } else {
        1.0
    };
    let mut counts = vec![0u64; bins];
    for v in vals.iter().filter(|v| v.is_finite()) {
        let i = (((v - lo) / w) as usize).min(bins - 1);
        counts[i] += 1;
    }
    let labels = (0..bins)
        .map(|i| short_num(lo + (i as f64 + 0.5) * w))
        .collect();
    (labels, counts, st.to_json())
}

pub(crate) fn chart_outputs(
    ctx: &Ctx,
    spec: &Value,
    stem: &str,
    width: u32,
) -> Result<Vec<Output>, FmtError> {
    let svg = formats::render::chart_svg(spec)?;
    let sp = ctx.out_path(&format!("{stem}-chart"), "svg");
    std::fs::write(&sp, &svg)?;
    let pp = ctx.out_path(&format!("{stem}-chart"), "png");
    formats::render::svg_to_png(&svg, &pp, width)?;
    Ok(vec![Output::file(pp), Output::file(sp)])
}

// ---------------------------------------------------------------------------------------------------------------
// Convert

pub(crate) const TABLE_TARGETS: &[&str] =
    &["csv", "tsv", "parquet", "json", "jsonl", "arrow", "feather"];

pub(crate) fn convert(
    ctx: &Ctx,
    src: &dyn Source,
    to: &str,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let plan = Plan::parse(args)?;
    let to = to.to_ascii_lowercase();
    let json_cap = arg_usize(args, "limit")?.unwrap_or(100_000);
    let limit = arg_usize(args, "limit")?;
    let ext = match to.as_str() {
        "feather" | "arrow" | "ipc" => "arrow",
        "csv" | "tsv" | "parquet" | "json" | "jsonl" => to.as_str(),
        o => {
            return Err(FmtError::Unsupported(format!(
                "convert to {o:?}; targets: {}",
                TABLE_TARGETS.join(", ")
            )));
        }
    };
    let out = ctx.out_path(stem, ext);
    let mut rows = 0usize;
    let mut truncated = false;
    let cap = if matches!(ext, "json" | "jsonl") {
        Some(json_cap)
    } else {
        limit
    };
    let mut sink: Option<Sink> = None;
    let scanned = scan(ctx, src, &plan, &[], |b| {
        let mut b = b;
        if let Some(c) = cap
            && rows + b.num_rows() > c
        {
            b = b.slice(0, c - rows);
            truncated = true;
        }
        if sink.is_none() {
            sink = Some(Sink::new(ext, &out, &b.schema(), args)?);
        }
        sink.as_mut().expect("set above").write(&b)?;
        rows += b.num_rows();
        Ok(!truncated)
    })?;
    match sink {
        Some(s) => s.finish()?,
        None => {
            // No rows matched: still write a valid empty file with the projected schema.
            let fields: Vec<Field> = match &plan.select {
                Some(sel) => sel
                    .iter()
                    .map(|n| scanned.schema.field_with_name(n).cloned().map_err(oerr))
                    .collect::<Result<_, _>>()?,
                None => scanned
                    .schema
                    .fields()
                    .iter()
                    .map(|f| f.as_ref().clone())
                    .collect(),
            };
            Sink::new(ext, &out, &Arc::new(Schema::new(fields)), args)?.finish()?;
        }
    }
    let mut summary =
        json!({"to": ext, "rows": rows, "path": out, "bytes": crate::util::file_size(&out)});
    scanned.annotate(&mut summary);
    Ok(OpResult {
        summary,
        outputs: vec![Output::file(out)],
        truncated,
    })
}

enum Sink {
    Csv(arrow::csv::Writer<BufWriter<File>>),
    Parquet(parquet::arrow::ArrowWriter<File>),
    Ipc(arrow::ipc::writer::FileWriter<BufWriter<File>>),
    Json {
        w: BufWriter<File>,
        lines: bool,
        first: bool,
    },
}

impl Sink {
    fn new(ext: &str, out: &Path, schema: &SchemaRef, args: &Value) -> Result<Self, FmtError> {
        let f = File::create(out)?;
        Ok(match ext {
            "csv" | "tsv" => Sink::Csv(
                arrow::csv::WriterBuilder::new()
                    .with_delimiter(if ext == "tsv" { b'\t' } else { b',' })
                    .build(BufWriter::new(f)),
            ),
            "parquet" => {
                use parquet::basic::{Compression, ZstdLevel};
                let comp = match arg_str(args, "compression").unwrap_or("zstd") {
                    "none" | "uncompressed" => Compression::UNCOMPRESSED,
                    "snappy" => Compression::SNAPPY,
                    "gzip" => Compression::GZIP(Default::default()),
                    "lz4" => Compression::LZ4_RAW,
                    "zstd" => Compression::ZSTD(ZstdLevel::default()),
                    o => {
                        return Err(FmtError::Args(format!(
                            "parquet compression {o:?}: none, snappy, gzip, lz4, zstd"
                        )));
                    }
                };
                let mut props =
                    parquet::file::properties::WriterProperties::builder().set_compression(comp);
                if let Some(n) = arg_usize(args, "row_group_size")? {
                    props = props.set_max_row_group_row_count(Some(n.max(1)));
                }
                let props = props.build();
                Sink::Parquet(
                    parquet::arrow::ArrowWriter::try_new(f, schema.clone(), Some(props))
                        .map_err(oerr)?,
                )
            }
            "arrow" => Sink::Ipc(
                arrow::ipc::writer::FileWriter::try_new(BufWriter::new(f), schema).map_err(oerr)?,
            ),
            _ => {
                let mut w = BufWriter::new(f);
                let lines = ext == "jsonl";
                if !lines {
                    w.write_all(b"[")?;
                }
                Sink::Json {
                    w,
                    lines,
                    first: true,
                }
            }
        })
    }
    fn write(&mut self, b: &RecordBatch) -> Result<(), FmtError> {
        match self {
            Sink::Csv(w) => w.write(b).map_err(oerr),
            Sink::Parquet(w) => w.write(b).map_err(oerr),
            Sink::Ipc(w) => w.write(b).map_err(oerr),
            Sink::Json { w, lines, first } => {
                for r in rows_json(b, usize::MAX)? {
                    if *lines {
                        serde_json::to_writer(&mut *w, &r).map_err(oerr)?;
                        w.write_all(b"\n")?;
                    } else {
                        if !*first {
                            w.write_all(b",\n")?;
                        }
                        serde_json::to_writer(&mut *w, &r).map_err(oerr)?;
                    }
                    *first = false;
                }
                Ok(())
            }
        }
    }
    fn finish(self) -> Result<(), FmtError> {
        match self {
            Sink::Csv(w) => {
                w.into_inner().flush()?;
                Ok(())
            }
            Sink::Parquet(w) => w.close().map(|_| ()).map_err(oerr),
            Sink::Ipc(mut w) => w.finish().map_err(oerr),
            Sink::Json { mut w, lines, .. } => {
                if !lines {
                    w.write_all(b"]\n")?;
                }
                w.flush()?;
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Diff

pub(crate) fn diff(
    ctx: &Ctx,
    a: &dyn Source,
    b: &dyn Source,
    args: &Value,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let plan = Plan::parse(args)?;
    let sa = schema_of(a)?;
    let sb = schema_of(b)?;
    let mut schema_changes = Vec::new();
    for f in sa.fields() {
        match sb.field_with_name(f.name()) {
            Err(_) => schema_changes.push(json!({"column": f.name(), "change": "removed", "type": f.data_type().to_string()})),
            Ok(g) if g.data_type() != f.data_type() => schema_changes.push(
                json!({"column": f.name(), "change": "type_changed", "before": f.data_type().to_string(), "after": g.data_type().to_string()}),
            ),
            Ok(g) if g.is_nullable() != f.is_nullable() => schema_changes.push(
                json!({"column": f.name(), "change": "nullability_changed", "before": f.is_nullable(), "after": g.is_nullable()}),
            ),
            Ok(_) => {}
        }
    }
    for g in sb.fields() {
        if sa.field_with_name(g.name()).is_err() {
            schema_changes.push(
                json!({"column": g.name(), "change": "added", "type": g.data_type().to_string()}),
            );
        }
    }
    let (st_a, rows_a, _) = column_stats(ctx, a, &plan)?;
    let (st_b, rows_b, _) = column_stats(ctx, b, &plan)?;
    let mut stat_changes = Map::new();
    for x in &st_a {
        if let Some(y) = st_b.iter().find(|y| y.name == x.name) {
            let (jx, jy) = (x.to_json(), y.to_json());
            if jx != jy {
                let mut d = Map::new();
                for k in [
                    "rows", "nulls", "min", "max", "mean", "std", "sum", "distinct",
                ] {
                    if jx.get(k) != jy.get(k) {
                        let mut e = json!({"before": jx.get(k), "after": jy.get(k)});
                        if let (Some(p), Some(q)) = (
                            jx.get(k).and_then(Value::as_f64),
                            jy.get(k).and_then(Value::as_f64),
                        ) {
                            e["delta"] = num(q - p);
                        }
                        d.insert(k.into(), e);
                    }
                }
                stat_changes.insert(x.name.clone(), Value::Object(d));
            }
        }
    }
    let common: Vec<String> = sa
        .fields()
        .iter()
        .filter(|f| sb.field_with_name(f.name()).is_ok())
        .map(|f| f.name().clone())
        .collect();
    let mut summary = json!({
        "rows": {"before": rows_a, "after": rows_b, "delta": rows_b as i64 - rows_a as i64},
        "schema_changes": schema_changes,
        "column_stat_changes": stat_changes,
    });
    let mut outputs = Vec::new();
    let mut truncated = false;
    let key = arg_strs(args, "key")?;
    let cells = |src: &dyn Source, cols: &[String]| -> Result<Vec<Vec<Option<String>>>, FmtError> {
        let p = Plan {
            select: Some(cols.to_vec()),
            cond: plan.cond.as_ref().map(clone_cond),
        };
        let mut out = Vec::new();
        scan(ctx, src, &p, &[], |bt| {
            let cs = bt
                .columns()
                .iter()
                .map(|c| as_strings(c.as_ref()))
                .collect::<Result<Vec<_>, _>>()?;
            for i in 0..bt.num_rows() {
                out.push(cs.iter().map(|c| c[i].clone()).collect());
            }
            if out.len() > MATERIALIZE_CAP {
                return Err(FmtError::TooLarge(format!(
                    "row diff over {MATERIALIZE_CAP} rows; add a `where` filter"
                )));
            }
            Ok(true)
        })?;
        Ok(out)
    };
    let mut changes: Vec<Vec<String>> = Vec::new();
    let mut samples = Vec::new();
    let value_cols: Vec<String> = match &key {
        Some(k) => common.iter().filter(|c| !k.contains(c)).cloned().collect(),
        None => common.clone(),
    };
    if let Some(k) = &key {
        for c in k {
            col_index(&sa, c)?;
            col_index(&sb, c)?;
        }
        let cols: Vec<String> = k.iter().chain(&value_cols).cloned().collect();
        let nk = k.len();
        let ra = cells(a, &cols)?;
        let mut map: HashMap<Vec<Option<String>>, Vec<Option<String>>> =
            HashMap::with_capacity(ra.len());
        let mut dup = 0u64;
        for r in ra {
            if map.insert(r[..nk].to_vec(), r[nk..].to_vec()).is_some() {
                dup += 1;
            }
        }
        let (mut added, mut changed) = (0u64, 0u64);
        let keytxt = |k: &[Option<String>]| {
            k.iter()
                .map(|x| x.clone().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("|")
        };
        for r in cells(b, &cols)? {
            let kk = r[..nk].to_vec();
            match map.remove(&kk) {
                None => {
                    added += 1;
                    changes.push(vec![
                        keytxt(&kk),
                        "added".into(),
                        String::new(),
                        String::new(),
                        String::new(),
                    ]);
                }
                Some(old) => {
                    let mut diffs = Vec::new();
                    for (j, c) in value_cols.iter().enumerate() {
                        if old[j] != r[nk + j] {
                            diffs.push(json!({"column": c, "before": old[j], "after": r[nk + j]}));
                            changes.push(vec![
                                keytxt(&kk),
                                "changed".into(),
                                c.clone(),
                                old[j].clone().unwrap_or_default(),
                                r[nk + j].clone().unwrap_or_default(),
                            ]);
                        }
                    }
                    if !diffs.is_empty() {
                        changed += 1;
                        if samples.len() < ctx.max_rows {
                            samples.push(
                                json!({"key": keytxt(&kk), "change": "changed", "cells": diffs}),
                            );
                        }
                    }
                }
            }
        }
        let removed = map.len() as u64;
        let mut removed_keys: Vec<String> = map.keys().map(|k| keytxt(k)).collect();
        removed_keys.sort();
        for k in &removed_keys {
            changes.push(vec![
                k.clone(),
                "removed".into(),
                String::new(),
                String::new(),
                String::new(),
            ]);
        }
        let added_keys: Vec<&String> = changes
            .iter()
            .filter(|c| c[1] == "added")
            .map(|c| &c[0])
            .take(ctx.max_rows)
            .collect();
        summary["rows_by_key"] = json!({
            "key": k, "added": added, "removed": removed, "changed": changed, "duplicate_keys_before": dup,
            "added_keys": added_keys, "removed_keys": removed_keys.iter().take(ctx.max_rows).collect::<Vec<_>>(),
            "changed_rows": samples,
        });
        truncated = added as usize > ctx.max_rows
            || removed as usize > ctx.max_rows
            || changed as usize > ctx.max_rows;
    } else if !common.is_empty() {
        // Positional comparison of the common columns.
        let ra = cells(a, &common)?;
        let rb = cells(b, &common)?;
        let mut changed = 0u64;
        for (i, (x, y)) in ra.iter().zip(&rb).enumerate() {
            if x != y {
                changed += 1;
                let diffs: Vec<Value> = common
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| x[*j] != y[*j])
                    .map(|(j, c)| {
                        changes.push(vec![
                            i.to_string(),
                            "changed".into(),
                            c.clone(),
                            x[j].clone().unwrap_or_default(),
                            y[j].clone().unwrap_or_default(),
                        ]);
                        json!({"column": c, "before": x[j], "after": y[j]})
                    })
                    .collect();
                if samples.len() < ctx.max_rows {
                    samples.push(json!({"row": i, "cells": diffs}));
                }
            }
        }
        summary["rows_by_position"] = json!({"compared": ra.len().min(rb.len()), "changed": changed, "changed_rows": samples,
            "note": "rows compared by position over common columns; pass `key` to match rows by key"});
        truncated = changed as usize > ctx.max_rows;
    }
    if !changes.is_empty() {
        let p = ctx.out_path(&format!("{stem}-diff"), "csv");
        let headers = ["key_or_row", "change", "column", "before", "after"]
            .map(String::from)
            .to_vec();
        formats::table::write_csv(&headers, &changes, &p)?;
        outputs.push(Output::file(p));
    }
    summary["identical"] = Value::Bool(
        changes.is_empty()
            && summary["schema_changes"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && rows_a == rows_b,
    );
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

/// The stem used for outputs derived from `path`.
pub(crate) fn out_stem(path: &Path) -> String {
    stem_of(path)
}
