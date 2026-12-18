//! A1 references: `B7`, `$B$7`, `A1:D9`, `B:D`, `Sheet!A2:A9`, `'My sheet'!A2`.

use formats::FmtError;

/// Excel's last row (0-based 1_048_575) and column (0-based 16_383).
pub const MAX_ROW: u32 = 1_048_575;
/// Excel's last column, 0-based.
pub const MAX_COL: u16 = 16_383;

/// 0-based column index of letters `A`..`XFD`.
pub fn col_index(letters: &str) -> Result<u16, FmtError> {
    let letters = letters.trim().trim_start_matches('$');
    if letters.is_empty() || letters.len() > 3 || !letters.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return Err(FmtError::Args(format!("bad column {letters:?}")));
    }
    let mut n: u32 = 0;
    for b in letters.bytes() {
        n = n * 26 + u32::from(b.to_ascii_uppercase() - b'A' + 1);
    }
    let n = n - 1;
    if n > u32::from(MAX_COL) {
        return Err(FmtError::Args(format!("column {letters:?} is past XFD")));
    }
    Ok(n as u16)
}

/// Letters of a 0-based column index.
pub fn col_name(mut col: u32) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (col % 26) as u8);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// `A1` name of a 0-based cell.
pub fn cell_name(row: u32, col: u32) -> String {
    format!("{}{}", col_name(col), row + 1)
}

/// 0-based (row, col) of `B7` / `$B$7`.
pub fn cell(r: &str) -> Result<(u32, u16), FmtError> {
    let r = r.trim();
    let split = r
        .find(|c: char| c.is_ascii_digit())
        .ok_or_else(|| FmtError::Args(format!("bad cell {r:?}")))?;
    let (letters, digits) = r.split_at(split);
    let letters = letters.trim_end_matches('$');
    let col = col_index(letters)?;
    let row: u32 = digits
        .parse()
        .map_err(|_| FmtError::Args(format!("bad cell {r:?}")))?;
    if row == 0 || row - 1 > MAX_ROW {
        return Err(FmtError::Args(format!("bad row in {r:?}")));
    }
    Ok((row - 1, col))
}

/// A rectangle of cells, 0-based and inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// First row.
    pub r0: u32,
    /// First column.
    pub c0: u16,
    /// Last row.
    pub r1: u32,
    /// Last column.
    pub c1: u16,
}

impl Rect {
    /// Number of rows.
    pub fn rows(&self) -> u32 {
        self.r1 - self.r0 + 1
    }
    /// Number of columns.
    pub fn cols(&self) -> u16 {
        self.c1 - self.c0 + 1
    }
    /// `A1:D9`.
    pub fn name(&self) -> String {
        format!(
            "{}:{}",
            cell_name(self.r0, self.c0.into()),
            cell_name(self.r1, self.c1.into())
        )
    }
}

/// Split `Sheet!A1:B2` / `'My sheet'!A1` into (sheet, rest).
pub fn split_sheet(r: &str) -> (Option<String>, &str) {
    match r.rfind('!') {
        Some(i) => {
            let s = r[..i].trim().trim_start_matches('=');
            let s = s
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .map(|s| s.replace("''", "'"));
            let s = s.unwrap_or_else(|| r[..i].trim().trim_start_matches('=').to_string());
            (Some(s), &r[i + 1..])
        }
        None => (None, r.trim_start_matches('=')),
    }
}

/// A cell range `A1:D9` or a single cell `B2` (sheet prefix not allowed here).
pub fn rect(r: &str) -> Result<Rect, FmtError> {
    let r = r.trim();
    let (a, b) = r.split_once(':').unwrap_or((r, r));
    let (r0, c0) = cell(a)?;
    let (r1, c1) = cell(b)?;
    Ok(Rect {
        r0: r0.min(r1),
        c0: c0.min(c1),
        r1: r0.max(r1),
        c1: c0.max(c1),
    })
}

/// A column span `B` or `B:D` (also accepts a cell span's columns, `B1:D1`).
pub fn cols(r: &str) -> Result<(u16, u16), FmtError> {
    let r = r.trim();
    let (a, b) = r.split_once(':').unwrap_or((r, r));
    let strip = |s: &str| {
        s.trim()
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .trim_end_matches('$')
            .to_string()
    };
    let (x, y) = (col_index(&strip(a))?, col_index(&strip(b))?);
    Ok((x.min(y), x.max(y)))
}

/// Quote a sheet name for a formula/chart reference when needed.
pub fn quote_sheet(name: &str) -> String {
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
    {
        name.to_string()
    } else {
        format!("'{}'", name.replace('\'', "''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_parse() {
        assert_eq!(cell("A1").unwrap(), (0, 0));
        assert_eq!(cell("$AA$10").unwrap(), (9, 26));
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(16_383), "XFD");
        assert_eq!(rect("D9:A1").unwrap().name(), "A1:D9");
        assert_eq!(cols("B:D").unwrap(), (1, 3));
        assert_eq!(
            split_sheet("'My s''t'!A1:B2"),
            (Some("My s't".into()), "A1:B2")
        );
        assert!(cell("A0").is_err());
        assert!(cell("1A").is_err());
        assert!(col_index("XFE").is_err());
    }
}
