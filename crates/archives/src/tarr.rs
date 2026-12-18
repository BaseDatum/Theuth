//! tar (ustar, GNU, PAX long names), streamed: headers are read in order, bodies skipped or handed over.

use std::io::{self, Read};

use crate::{Entry, EntryKind, Limits, Step, Visitor};

/// Walk a tar stream; member paths get `prefix` (`"data/"` inside a deb). Returns `true` when the visitor
/// stopped the walk.
pub(crate) fn walk(
    r: Box<dyn Read + '_>,
    prefix: &str,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<bool> {
    let mut tar = tar::Archive::new(r);
    for entry in tar.entries()? {
        limits.check()?;
        let mut entry = entry?;
        let h = entry.header();
        let t = h.entry_type();
        let kind = if t.is_dir() {
            EntryKind::Dir
        } else if t.is_symlink() {
            EntryKind::Symlink
        } else if t.is_hard_link() {
            EntryKind::Hardlink
        } else if t.is_file() || t.is_contiguous() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        let raw = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let path = format!("{prefix}{}", raw.trim_start_matches("./"));
        if path.is_empty() || path == prefix {
            continue;
        }
        let e = Entry {
            path,
            size: entry.size(),
            compressed: None,
            mtime: h.mtime().ok().and_then(|t| i64::try_from(t).ok()),
            kind,
            mode: h.mode().ok().map(|m| m & 0o7777),
            encrypted: false,
            link: entry
                .link_name_bytes()
                .map(|l| String::from_utf8_lossy(&l).into_owned()),
        };
        let step = match v.entry(&e)? {
            Step::Read => v.body(&e, &mut |w| io::copy(&mut entry, w))?,
            s => s,
        };
        if step == Step::Stop {
            return Ok(true);
        }
    }
    Ok(false)
}
