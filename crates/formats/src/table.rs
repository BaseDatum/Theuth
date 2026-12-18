//! Tabular output.

use std::path::Path;

use crate::FmtError;

/// Write `headers` then `rows` as RFC 4180 CSV to `out`. Rows shorter or longer than the header are written as-is.
pub fn write_csv(headers: &[String], rows: &[Vec<String>], out: &Path) -> Result<(), FmtError> {
    let mut w = csv::WriterBuilder::new()
        .flexible(true)
        .from_path(out)
        .map_err(csv_err)?;
    if !headers.is_empty() {
        w.write_record(headers).map_err(csv_err)?;
    }
    for r in rows {
        w.write_record(r).map_err(csv_err)?;
    }
    w.flush()?;
    Ok(())
}

fn csv_err(e: csv::Error) -> FmtError {
    match e.into_kind() {
        csv::ErrorKind::Io(io) => FmtError::Io(io),
        k => FmtError::Other(format!("csv: {k:?}")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn csv_quotes_fields() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.csv");
        super::write_csv(
            &["a".into(), "b".into()],
            &[vec!["1".into(), "x,\"y\"".into()]],
            &p,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "a,b\n1,\"x,\"\"y\"\"\"\n"
        );
    }
}
