//! A small read-only SQLite file reader (pure Rust): table B-trees, record format, overflow pages.
//! Enough to scan GeoPackage tables without linking SQLite. No SQL, no indexes, no WAL replay.

use formats::FmtError;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Val {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Val::Int(i) => Some(*i),
            Val::Real(f) => Some(*f as i64),
            Val::Text(s) => s.trim().parse().ok(),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Val::Int(i) => Some(*i as f64),
            Val::Real(f) => Some(*f),
            Val::Text(s) => s.trim().parse().ok(),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Val::Text(s) => Some(s),
            _ => None,
        }
    }
}

pub struct Db {
    data: Vec<u8>,
    page_size: usize,
    usable: usize,
}

/// Callback for [`Db::scan`]: (rowid, record payload) → keep going?
pub type CellVisitor<'a> = dyn FnMut(i64, &[u8]) -> Result<bool, FmtError> + 'a;

/// A table: column names (declared order), rowid-alias column index, root page.
#[derive(Debug, Clone)]
pub struct Table {
    pub name: String,
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rowid_col: Option<usize>,
    pub root: u32,
}

fn err(s: impl Into<String>) -> FmtError {
    FmtError::Parse(format!("sqlite: {}", s.into()))
}

fn varint(b: &[u8], mut i: usize) -> Result<(i64, usize), FmtError> {
    let mut v: u64 = 0;
    for n in 0..9 {
        let c = *b.get(i).ok_or_else(|| err("truncated varint"))?;
        i += 1;
        if n == 8 {
            v = (v << 8) | c as u64;
            return Ok((v as i64, i));
        }
        v = (v << 7) | (c & 0x7f) as u64;
        if c & 0x80 == 0 {
            return Ok((v as i64, i));
        }
    }
    unreachable!("loop returns by the 9th byte")
}

fn be(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, x| (a << 8) | *x as u64)
}

impl Db {
    pub fn open(path: &std::path::Path) -> Result<Self, FmtError> {
        let data = std::fs::read(path)?;
        if data.len() < 100 || &data[..16] != b"SQLite format 3\0" {
            return Err(err("not an SQLite 3 database"));
        }
        let ps = u16::from_be_bytes([data[16], data[17]]) as usize;
        let page_size = if ps == 1 { 65536 } else { ps };
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(err(format!("bad page size {page_size}")));
        }
        if data[56..60] != [0, 0, 0, 1] && data[56..60] != [0, 0, 0, 0] {
            return Err(err("only UTF-8 databases are supported"));
        }
        let usable = page_size - data[20] as usize;
        Ok(Self {
            data,
            page_size,
            usable,
        })
    }

    /// Whether a non-empty `-wal` file sits next to the database (its changes are not read).
    pub fn has_wal(path: &std::path::Path) -> bool {
        let mut p = path.as_os_str().to_owned();
        p.push("-wal");
        std::fs::metadata(std::path::PathBuf::from(p))
            .map(|m| m.len() > 0)
            .unwrap_or(false)
    }

    fn page(&self, n: u32) -> Result<&[u8], FmtError> {
        let start = (n as usize).checked_sub(1).ok_or_else(|| err("page 0"))? * self.page_size;
        self.data
            .get(start..start + self.page_size)
            .ok_or_else(|| err(format!("page {n} beyond end of file")))
    }

    /// Payload bytes of a leaf cell (following overflow pages).
    fn payload(&self, page: &[u8], at: usize, len: usize) -> Result<Vec<u8>, FmtError> {
        let u = self.usable;
        let x = u - 35;
        if len <= x {
            return page
                .get(at..at + len)
                .map(|s| s.to_vec())
                .ok_or_else(|| err("cell out of page"));
        }
        let m = ((u - 12) * 32 / 255) - 23;
        let k = m + ((len - m) % (u - 4));
        let local = if k <= x { k } else { m };
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(
            page.get(at..at + local)
                .ok_or_else(|| err("cell out of page"))?,
        );
        let mut next = be(page
            .get(at + local..at + local + 4)
            .ok_or_else(|| err("overflow pointer"))?) as u32;
        let mut guard = 0usize;
        while out.len() < len {
            if next == 0 || guard > self.data.len() / self.page_size {
                return Err(err("broken overflow chain"));
            }
            let p = self.page(next)?;
            next = be(&p[..4]) as u32;
            let take = (len - out.len()).min(u - 4);
            out.extend_from_slice(&p[4..4 + take]);
            guard += 1;
        }
        Ok(out)
    }

    /// Visit every (rowid, record payload) of a table B-tree in rowid order; the visitor returns `false` to stop.
    pub fn scan(&self, root: u32, f: &mut CellVisitor<'_>) -> Result<(), FmtError> {
        let mut stack = vec![root];
        let mut order: Vec<u32> = Vec::new();
        // Depth-first, left to right.
        while let Some(n) = stack.pop() {
            let page = self.page(n)?;
            let h = if n == 1 { 100 } else { 0 };
            let kind = page[h];
            let ncells = u16::from_be_bytes([page[h + 3], page[h + 4]]) as usize;
            match kind {
                0x05 => {
                    let right = be(&page[h + 8..h + 12]) as u32;
                    let mut kids = Vec::with_capacity(ncells + 1);
                    for c in 0..ncells {
                        let off = u16::from_be_bytes([page[h + 12 + 2 * c], page[h + 13 + 2 * c]])
                            as usize;
                        kids.push(be(&page[off..off + 4]) as u32);
                    }
                    kids.push(right);
                    for k in kids.into_iter().rev() {
                        stack.push(k);
                    }
                }
                0x0d => order.push(n),
                k => {
                    return Err(err(format!(
                        "page {n}: not a table b-tree page (type {k:#x})"
                    )));
                }
            }
            if order.len() > 1_000_000 {
                return Err(err("table too large"));
            }
            // Emit leaves as soon as they are reached so callers can stop early.
            while let Some(leaf) = order.pop() {
                let page = self.page(leaf)?;
                let h = if leaf == 1 { 100 } else { 0 };
                let ncells = u16::from_be_bytes([page[h + 3], page[h + 4]]) as usize;
                for c in 0..ncells {
                    let off =
                        u16::from_be_bytes([page[h + 8 + 2 * c], page[h + 9 + 2 * c]]) as usize;
                    let (len, i) = varint(page, off)?;
                    let (rowid, i) = varint(page, i)?;
                    let p = self.payload(page, i, len as usize)?;
                    if !f(rowid, &p)? {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    /// Decode a record into values.
    pub fn record(p: &[u8]) -> Result<Vec<Val>, FmtError> {
        let (hlen, mut i) = varint(p, 0)?;
        let mut types = Vec::new();
        while i < hlen as usize {
            let (t, j) = varint(p, i)?;
            types.push(t);
            i = j;
        }
        let mut at = hlen as usize;
        let mut out = Vec::with_capacity(types.len());
        for t in types {
            let need = |n: usize| p.get(at..at + n).ok_or_else(|| err("record truncated"));
            let int = |b: &[u8]| -> i64 {
                let v = be(b);
                let bits = b.len() * 8;
                if bits == 64 {
                    v as i64
                } else {
                    ((v << (64 - bits)) as i64) >> (64 - bits)
                }
            };
            let (v, n) = match t {
                0 => (Val::Null, 0),
                1..=4 => {
                    let n = t as usize;
                    (Val::Int(int(need(n)?)), n)
                }
                5 => (Val::Int(int(need(6)?)), 6),
                6 => (Val::Int(int(need(8)?)), 8),
                7 => (Val::Real(f64::from_bits(be(need(8)?))), 8),
                8 => (Val::Int(0), 0),
                9 => (Val::Int(1), 0),
                t if t >= 12 && t % 2 == 0 => {
                    let n = ((t - 12) / 2) as usize;
                    (Val::Blob(need(n)?.to_vec()), n)
                }
                t if t >= 13 => {
                    let n = ((t - 13) / 2) as usize;
                    (Val::Text(String::from_utf8_lossy(need(n)?).into_owned()), n)
                }
                t => return Err(err(format!("bad serial type {t}"))),
            };
            at += n;
            out.push(v);
        }
        Ok(out)
    }

    /// Tables from sqlite_master.
    pub fn tables(&self) -> Result<HashMap<String, Table>, FmtError> {
        let mut out = HashMap::new();
        self.scan(1, &mut |_, p| {
            let r = Self::record(p)?;
            if r.first().and_then(Val::as_str) == Some("table")
                && let (Some(name), Some(root), Some(sql)) = (
                    r.get(1).and_then(Val::as_str),
                    r.get(3).and_then(Val::as_i64),
                    r.get(4).and_then(Val::as_str),
                )
                && root > 0
            {
                let (columns, types, rowid_col) = parse_columns(sql);
                if !sql.to_ascii_uppercase().contains("WITHOUT ROWID") {
                    out.insert(
                        name.to_string(),
                        Table {
                            name: name.to_string(),
                            columns,
                            types,
                            rowid_col,
                            root: root as u32,
                        },
                    );
                }
            }
            Ok(true)
        })?;
        Ok(out)
    }

    /// Rows of a table as column-name → value maps (rowid alias filled in), up to `limit`.
    pub fn rows(
        &self,
        t: &Table,
        limit: usize,
        f: &mut dyn FnMut(i64, Vec<Val>) -> Result<(), FmtError>,
    ) -> Result<(), FmtError> {
        let mut n = 0usize;
        self.scan(t.root, &mut |rowid, p| {
            let mut vals = Self::record(p)?;
            // Columns added by ALTER TABLE may be missing from older records.
            vals.resize(t.columns.len().max(vals.len()), Val::Null);
            if let Some(i) = t.rowid_col
                && matches!(vals[i], Val::Null)
            {
                vals[i] = Val::Int(rowid);
            }
            f(rowid, vals)?;
            n += 1;
            Ok(n < limit)
        })
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() >= 2
        && ((b[0] == b'"' && b[b.len() - 1] == b'"')
            || (b[0] == b'`' && b[b.len() - 1] == b'`')
            || (b[0] == b'[' && b[b.len() - 1] == b']')
            || (b[0] == b'\'' && b[b.len() - 1] == b'\''))
    {
        s[1..s.len() - 1].replace("\"\"", "\"")
    } else {
        s.to_string()
    }
}

/// First token of a column definition, honouring quotes.
fn first_token(def: &str) -> (String, &str) {
    let d = def.trim_start();
    let close = match d.chars().next() {
        Some('"') => Some('"'),
        Some('`') => Some('`'),
        Some('[') => Some(']'),
        _ => None,
    };
    if let Some(c) = close
        && let Some(end) = d[1..].find(c)
    {
        return (unquote(&d[..end + 2]), &d[end + 2..]);
    }
    let end = d.find(|c: char| c.is_whitespace()).unwrap_or(d.len());
    (d[..end].to_string(), &d[end..])
}

/// Column names, declared types and the INTEGER PRIMARY KEY column from a CREATE TABLE statement.
pub fn parse_columns(sql: &str) -> (Vec<String>, Vec<String>, Option<usize>) {
    let Some(open) = sql.find('(') else {
        return (vec![], vec![], None);
    };
    let body = &sql[open + 1..sql.rfind(')').unwrap_or(sql.len())];
    let mut parts = Vec::new();
    let (mut depth, mut start, mut quote) = (0i32, 0usize, None::<char>);
    for (i, c) in body.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => quote = Some(c),
            (None, '[') => quote = Some(']'),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&body[start..]);
    let (mut cols, mut types, mut pk) = (vec![], vec![], None);
    for p in parts {
        let up = p.trim().to_ascii_uppercase();
        let kw = up
            .split(|c: char| c.is_whitespace() || c == '(')
            .next()
            .unwrap_or("");
        if ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"].contains(&kw) {
            continue;
        }
        let (name, rest) = first_token(p);
        if name.is_empty() {
            continue;
        }
        let ty = rest.split_whitespace().next().unwrap_or("").to_string();
        let rest_up = rest.to_ascii_uppercase();
        if ty.eq_ignore_ascii_case("INTEGER") && rest_up.contains("PRIMARY KEY") {
            pk = Some(cols.len());
        }
        cols.push(name);
        types.push(ty);
    }
    (cols, types, pk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_table_columns() {
        let (c, t, pk) = parse_columns(
            r#"CREATE TABLE "poly" ( "fid" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, "geom" POLYGON, "AREA" REAL, "PRFEDEA" TEXT(16), CONSTRAINT x UNIQUE (fid, "AREA"))"#,
        );
        assert_eq!(c, ["fid", "geom", "AREA", "PRFEDEA"]);
        assert_eq!(t, ["INTEGER", "POLYGON", "REAL", "TEXT(16)"]);
        assert_eq!(pk, Some(0));
    }
}
