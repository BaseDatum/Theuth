//! Microsoft Access .mdb/.accdb (Jet3 … ACE17) through `jetdb`: inspect the schema, query table rows, convert
//! tables to CSV or the whole database to JSON. Password-protected files need `args.password`.

use crate::{arg_str, arg_usize, guarded, stem, write_json};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, TextUnit};
use jetdb::{
    CatalogEntry, CsvOptions, FileError, PageReader, TableDef, TableRows, Value as JValue,
    calculated_column_types_in, find_table, query_to_sql, read_catalog, read_queries_in,
    read_relationships_in, read_table_def, table_names,
};
use serde_json::{Map, Value, json};
use std::path::Path;

/// Access database.
pub struct Access;

static INFO: FormatInfo = FormatInfo {
    id: "access",
    name: "Microsoft Access database (.mdb/.accdb)",
    family: "office",
    extensions: &["mdb", "accdb"],
    used_for: "Access databases: tables, columns, row counts, relationships, saved queries; table rows as JSON/CSV",
    ops: &[Op::Inspect, Op::Query, Op::Convert],
    convert_to: &["csv", "json"],
};

/// Bytes 4..19 of a Jet (.mdb) / ACE (.accdb) file.
const JET_SIG: &[u8] = b"Standard Jet DB";
const ACE_SIG: &[u8] = b"Standard ACE DB";
/// Binary values longer than this are summarised in JSON, not hex-dumped.
const MAX_BINARY_HEX: usize = 64;

fn file_err(e: FileError) -> FmtError {
    match e {
        FileError::PasswordRequired => FmtError::Args(
            "this Access database is password-protected; pass its password as `args.password`"
                .into(),
        ),
        FileError::InvalidPassword => {
            FmtError::Args("wrong password for this Access database (`args.password`)".into())
        }
        FileError::TableNotFound { name } => FmtError::Args(format!("no table `{name}`")),
        FileError::Io(e) => FmtError::Io(e),
        other => FmtError::Parse(format!("access: {other}")),
    }
}

fn open(path: &Path, args: &Value) -> Result<PageReader, FmtError> {
    let head = formats::read_head(path)?;
    let sig = head.get(4..19);
    if sig != Some(JET_SIG) && sig != Some(ACE_SIG) {
        return Err(FmtError::Parse(
            "not an Access database: no `Standard Jet DB`/`Standard ACE DB` signature".into(),
        ));
    }
    let pw = arg_str(args, "password");
    guarded("access", || {
        match pw {
            Some(p) => PageReader::open_with_password(path, Some(p)),
            None => PageReader::open(path),
        }
        .map_err(file_err)
    })
}

/// User tables (system and hidden tables left out), in catalog order.
fn user_tables(reader: &mut PageReader) -> Result<Vec<String>, FmtError> {
    table_names(reader).map_err(file_err)
}

fn table_def(
    reader: &mut PageReader,
    catalog: &[CatalogEntry],
    name: &str,
) -> Result<TableDef, FmtError> {
    let entry = find_table(catalog, name).map_err(file_err)?;
    read_table_def(reader, &entry.name, entry.table_page).map_err(file_err)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A cell as JSON: numbers stay numbers, Money/Numeric stay exact strings, dates become `YYYY-MM-DD[ hh:mm:ss]`.
fn cell(v: &JValue) -> Value {
    match v {
        JValue::Null => Value::Null,
        JValue::Bool(b) => json!(b),
        JValue::Byte(n) => json!(n),
        JValue::Int(n) => json!(n),
        JValue::Long(n) => json!(n),
        JValue::BigInt(n) => json!(n),
        JValue::Float(f) => {
            serde_json::Number::from_f64(f64::from(*f)).map_or(Value::Null, Value::Number)
        }
        JValue::Double(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        JValue::Text(s)
        | JValue::Money(s)
        | JValue::Numeric(s)
        | JValue::Guid(s)
        | JValue::DateTimeExtended(s) => {
            json!(s)
        }
        JValue::Timestamp(t) => json!(jetdb::timestamp::format_default(*t)),
        JValue::Binary(b) if b.len() <= MAX_BINARY_HEX => json!(hex(b)),
        JValue::Binary(b) => json!(format!("<{} bytes>", b.len())),
        other => json!(format!("{other:?}")),
    }
}

/// `where` equality: numbers compare as numbers, everything else as case-insensitive text (as Access compares).
fn same(cell: &Value, want: &Value) -> bool {
    match (cell, want) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Null, Value::Null) => true,
        (Value::Null, _) | (_, Value::Null) => false,
        (a, b) => {
            let s = |v: &Value| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            s(a).eq_ignore_ascii_case(&s(b))
        }
    }
}

/// Rows of `table` as JSON objects: only `columns` (all when None), only rows matching `filter`, at most `limit`.
/// Returns (rows, more, skipped).
fn rows(
    ctx: &Ctx,
    reader: &mut PageReader,
    catalog: &[CatalogEntry],
    table: &TableDef,
    columns: Option<&[String]>,
    filter: &Map<String, Value>,
    limit: usize,
) -> Result<(Vec<Value>, bool, usize), FmtError> {
    let idx = |name: &str| {
        table
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    };
    let pick: Vec<usize> = match columns {
        Some(cols) => cols
            .iter()
            .map(|c| {
                idx(c).ok_or_else(|| {
                    FmtError::Args(format!("table `{}` has no column `{c}`", table.name))
                })
            })
            .collect::<Result<_, _>>()?,
        None => (0..table.columns.len()).collect(),
    };
    let conds: Vec<(usize, &Value)> = filter
        .iter()
        .map(|(k, v)| {
            idx(k).map(|i| (i, v)).ok_or_else(|| {
                FmtError::Args(format!("table `{}` has no column `{k}`", table.name))
            })
        })
        .collect::<Result<_, _>>()?;
    let calculated = calculated_column_types_in(catalog, table);
    let mut it = TableRows::new(table, &calculated);
    let mut out = Vec::new();
    let mut more = false;
    while let Some(row) = it.next_row(reader).map_err(file_err)? {
        ctx.check_deadline()?;
        if !conds
            .iter()
            .all(|(i, want)| row.values.get(*i).is_some_and(|v| same(&cell(v), want)))
        {
            continue;
        }
        if out.len() >= limit {
            more = true;
            break;
        }
        let mut obj = Map::new();
        for &i in &pick {
            obj.insert(
                table.columns[i].name.clone(),
                row.values.get(i).map_or(Value::Null, cell),
            );
        }
        out.push(Value::Object(obj));
    }
    Ok((out, more, it.skipped_rows()))
}

/// A cell as display text for `text`: None for nulls and blobs.
fn cell_text(v: &JValue) -> Option<String> {
    match v {
        JValue::Null | JValue::Binary(_) => None,
        other => match cell(other) {
            Value::String(s) => Some(s),
            Value::Null => None,
            v => Some(v.to_string()),
        },
    }
}

/// One `table <name>, row <n>` unit per row of every user table, text `col=value | col=value`.
fn text_units(ctx: &Ctx, reader: &mut PageReader) -> Result<Vec<TextUnit>, FmtError> {
    let catalog = read_catalog(reader).map_err(file_err)?;
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for name in user_tables(reader)? {
        let def = table_def(reader, &catalog, &name)?;
        let calculated = calculated_column_types_in(&catalog, &def);
        let mut it = TableRows::new(&def, &calculated);
        let mut n = 0usize;
        while let Some(row) = it.next_row(reader).map_err(file_err)? {
            ctx.check_deadline()?;
            if bytes > ctx.max_text {
                return Ok(out);
            }
            n += 1;
            let text = def
                .columns
                .iter()
                .zip(&row.values)
                .filter_map(|(c, v)| cell_text(v).map(|s| format!("{}={s}", c.name)))
                .collect::<Vec<_>>()
                .join(" | ");
            if text.is_empty() {
                continue;
            }
            bytes += text.len();
            out.push(TextUnit::at(format!("table {name}, row {n}"), text));
        }
    }
    Ok(out)
}

fn string_list(args: &Value, key: &str) -> Result<Option<Vec<String>>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| FmtError::Args(format!("`{key}` holds strings")))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(Value::String(s)) => Ok(Some(
            s.split(',')
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect(),
        )),
        Some(_) => Err(FmtError::Args(format!(
            "`{key}` must be an array of column names"
        ))),
    }
}

impl Format for Access {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn has_text(&self) -> bool {
        true
    }

    fn text(&self, ctx: &Ctx, path: &Path) -> Result<Vec<TextUnit>, FmtError> {
        let mut reader = open(path, &Value::Null).map_err(|e| match e {
            FmtError::Args(m) if m.contains("password") => FmtError::Encrypted(m),
            e => e,
        })?;
        guarded("access", || text_units(ctx, &mut reader))
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match head.get(4..19) {
            Some(s) if s == JET_SIG || s == ACE_SIG => 95,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let pw = json!({"type": "string", "description": "Database password, for a password-protected file"});
        match op {
            Op::Query => json!({"type": "object", "required": ["table"], "properties": {
                "table": {"type": "string", "description": "Table name as inspect lists it"},
                "columns": {"type": "array", "items": {"type": "string"}, "description": "Columns to return (default all)"},
                "where": {"type": "object", "description": "Equality filter {column: value}; all must match (text compares case-insensitively)"},
                "limit": {"type": "integer", "minimum": 1, "description": "Most rows returned (default 500)"},
                "password": pw}}),
            Op::Convert => json!({"type": "object", "properties": {
                "table": {"type": "string", "description": "Only this table (default: every user table, one CSV each)"},
                "password": pw}}),
            _ => json!({"type": "object", "properties": {"password": pw}}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut reader = open(path, args)?;
        guarded("access", || {
            let version = format!("{:?}", reader.header().version);
            let catalog = read_catalog(&mut reader).map_err(file_err)?;
            let names = user_tables(&mut reader)?;
            let truncated = names.len() > ctx.max_rows;
            let mut tables = Vec::new();
            for name in names.iter().take(ctx.max_rows) {
                ctx.check_deadline()?;
                let t = match table_def(&mut reader, &catalog, name) {
                    Ok(t) => t,
                    Err(e) => {
                        tables.push(json!({"name": name, "error": e.to_string()}));
                        continue;
                    }
                };
                let cols: Vec<Value> = t
                    .columns
                    .iter()
                    .map(|c| json!({"name": c.name, "type": c.col_type.to_string(), "size": t.shown_size(c)}))
                    .collect();
                tables.push(json!({"name": t.name, "rows": t.num_rows, "columns": cols}));
            }
            // Relationships and queries live in system tables a damaged or stripped file may lack: report, not fail.
            let relationships = match read_relationships_in(&mut reader, &catalog) {
                Ok(r) => Value::Array(
                    // Access's own navigation-pane relationships (MSys… tables) are left out with the system tables.
                    r.iter()
                        .filter(|r| !r.from_table.starts_with("MSys") && !r.to_table.starts_with("MSys"))
                        .map(|r| {
                            json!({
                                "name": r.name,
                                "from_table": r.from_table,
                                "to_table": r.to_table,
                                "columns": r.columns.iter().map(|c| json!({"from": c.from_column, "to": c.to_column})).collect::<Vec<_>>(),
                                "referential_integrity": r.has_referential_integrity(),
                            })
                        })
                        .collect(),
                ),
                Err(e) => json!({"error": e.to_string()}),
            };
            let queries = match read_queries_in(&mut reader, &catalog) {
                Ok(q) => Value::Array(
                    q.iter()
                        .map(|q| {
                            let mut sql = query_to_sql(q);
                            ctx.cap_text(&mut sql);
                            json!({"name": q.name, "type": format!("{:?}", q.query_type), "sql": sql})
                        })
                        .collect(),
                ),
                Err(e) => json!({"error": e.to_string()}),
            };
            let summary = json!({
                "version": version,
                "container": if version == "Jet3" || version == "Jet4" { "mdb" } else { "accdb" },
                "table_count": names.len(),
                "tables": tables,
                "relationships": relationships,
                "queries": queries,
            });
            Ok(OpResult {
                summary,
                outputs: vec![],
                truncated,
            })
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let Some(table) = arg_str(args, "table") else {
            return Err(FmtError::Args(
                "`table` is required (inspect lists the tables)".into(),
            ));
        };
        let columns = string_list(args, "columns")?;
        let filter = match args.get("where") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => {
                return Err(FmtError::Args(
                    "`where` must be an object {column: value}".into(),
                ));
            }
        };
        let limit = arg_usize(args, "limit")?
            .unwrap_or(ctx.max_rows)
            .clamp(1, ctx.max_rows.max(1));
        let mut reader = open(path, args)?;
        guarded("access", || {
            let catalog = read_catalog(&mut reader).map_err(file_err)?;
            let t = table_def(&mut reader, &catalog, table)?;
            let (rows, more, skipped) = rows(
                ctx,
                &mut reader,
                &catalog,
                &t,
                columns.as_deref(),
                &filter,
                limit,
            )?;
            let summary = json!({
                "table": t.name,
                "count": rows.len(),
                "more": more,
                "skipped_rows": skipped,
                "rows": rows,
            });
            Ok(OpResult {
                summary,
                outputs: vec![],
                truncated: more,
            })
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let to = to.trim().trim_start_matches('.').to_ascii_lowercase();
        if to != "csv" && to != "json" {
            return Err(FmtError::Unsupported(format!(
                "access converts to csv, json; not `{to}`"
            )));
        }
        let mut reader = open(path, args)?;
        let only = arg_str(args, "table").map(str::to_string);
        guarded("access", || {
            let catalog = read_catalog(&mut reader).map_err(file_err)?;
            let names = match &only {
                Some(t) => vec![find_table(&catalog, t).map_err(file_err)?.name.clone()],
                None => user_tables(&mut reader)?,
            };
            let st = stem(path);
            let mut outputs = Vec::new();
            let mut written = Vec::new();
            if to == "csv" {
                for name in &names {
                    ctx.check_deadline()?;
                    let t = table_def(&mut reader, &catalog, name)?;
                    let out = ctx.out_path(&format!("{st}-{name}"), "csv");
                    let mut f = std::io::BufWriter::new(std::fs::File::create(&out)?);
                    let n = jetdb::write_csv(
                        &mut reader,
                        &catalog,
                        &t,
                        &CsvOptions::default(),
                        &mut f,
                        None,
                    )
                    .map_err(file_err)?;
                    std::io::Write::flush(&mut f)?;
                    written
                        .push(json!({"table": name, "rows": n, "path": out.display().to_string()}));
                    outputs.push(Output::file(&out).with_role(name.clone()));
                }
            } else {
                let mut tables = Map::new();
                for name in &names {
                    let t = table_def(&mut reader, &catalog, name)?;
                    let (rows, _, _) = rows(
                        ctx,
                        &mut reader,
                        &catalog,
                        &t,
                        None,
                        &Map::new(),
                        usize::MAX,
                    )?;
                    let cols: Vec<Value> = t
                        .columns
                        .iter()
                        .map(|c| json!({"name": c.name, "type": c.col_type.to_string()}))
                        .collect();
                    written.push(json!({"table": name, "rows": rows.len()}));
                    tables.insert(name.clone(), json!({"columns": cols, "rows": rows}));
                }
                let out = ctx.out_path(&st, "json");
                write_json(
                    &json!({"version": format!("{:?}", reader.header().version), "tables": tables}),
                    &out,
                )?;
                outputs.push(Output::file(&out));
            }
            Ok(OpResult {
                summary: json!({"to": to, "tables": written}),
                outputs,
                truncated: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_text_units_per_row() {
        let dir = tempfile::tempdir().unwrap();
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/testV1997.mdb");
        let c = Ctx::new(dir.path().join("out"), std::time::Duration::from_secs(60)).unwrap();
        let units = Access.text(&c, &p).unwrap();
        assert!(!units[0].numbered);
        assert_eq!(units[0].loc.as_deref(), Some("table Table1, row 1"));
        assert_eq!(
            units[0].text,
            "A=a | B=b | C=0 | D=0 | E=0 | F=0.0 | G=1981-12-12 | H=0.0000 | I=false"
        );
        assert_eq!(units[1].loc.as_deref(), Some("table Table1, row 2"));
    }
}
