//! Unix `ar` (`.a`, `.lib`; GNU and BSD long names) and the Debian package built on it: `debian-binary`,
//! then `control.tar.*` and `data.tar.*`, whose members are listed as `control/…` and `data/…` (the deb
//! format itself, not a nested archive the caller asked to open).

use std::io::{self, Read};

use crate::{Codec, Entry, EntryKind, Limits, ReadSeek, Step, Visitor};

fn entry_of(h: &ar::Header) -> Entry {
    let name = String::from_utf8_lossy(h.identifier())
        .trim_end_matches('/')
        .to_owned();
    Entry {
        path: name,
        size: h.size(),
        compressed: None,
        mtime: i64::try_from(h.mtime()).ok(),
        kind: EntryKind::File,
        mode: Some(h.mode() & 0o7777),
        encrypted: false,
        link: None,
    }
}

pub(crate) fn walk(
    src: &mut dyn ReadSeek,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let mut a = ar::Archive::new(src);
    while let Some(m) = a.next_entry() {
        limits.check()?;
        let mut m = m?;
        let e = entry_of(m.header());
        if e.path.is_empty() {
            continue;
        }
        let step = match v.entry(&e)? {
            Step::Read => v.body(&e, &mut |w| io::copy(&mut m, w))?,
            s => s,
        };
        if step == Step::Stop {
            break;
        }
    }
    Ok(())
}

/// The codec of a deb member name (`data.tar.xz` → xz, `data.tar` → none).
fn deb_codec(name: &str) -> Option<Option<Codec>> {
    let rest = name
        .strip_prefix("control.tar")
        .or_else(|| name.strip_prefix("data.tar"))?;
    match rest {
        "" => Some(None),
        ".gz" => Some(Some(Codec::Gzip)),
        ".xz" => Some(Some(Codec::Xz)),
        ".zst" => Some(Some(Codec::Zstd)),
        ".bz2" => Some(Some(Codec::Bzip2)),
        ".lzma" => Some(Some(Codec::Lzma)),
        _ => None,
    }
}

pub(crate) fn walk_deb(
    src: &mut dyn ReadSeek,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let total = src.seek(io::SeekFrom::End(0))?;
    src.seek(io::SeekFrom::Start(0))?;
    let mut a = ar::Archive::new(src);
    while let Some(m) = a.next_entry() {
        limits.check()?;
        let mut m = m?;
        let e = entry_of(m.header());
        let stopped = match deb_codec(&e.path) {
            Some(codec) => {
                let prefix = if e.path.starts_with("control") {
                    "control/"
                } else {
                    "data/"
                };
                let raw: Box<dyn Read + '_> = Box::new(&mut m);
                let r: Box<dyn Read + '_> = match codec {
                    Some(c) => Box::new(crate::stream::Guard::new(
                        crate::decoder(c, raw)?,
                        limits.clone(),
                        total,
                    )),
                    None => raw,
                };
                crate::tarr::walk(r, prefix, limits, v)?
            }
            None => {
                let step = match v.entry(&e)? {
                    Step::Read => v.body(&e, &mut |w| io::copy(&mut m, w))?,
                    s => s,
                };
                step == Step::Stop
            }
        };
        if stopped {
            break;
        }
    }
    Ok(())
}

/// The `control` file's fields (Package, Version, Architecture, Maintainer, Description's first line, …).
pub(crate) fn deb_meta(
    src: &mut dyn ReadSeek,
    limits: &Limits,
) -> anyhow::Result<serde_json::Map<String, serde_json::Value>> {
    let m = crate::read_member(src, crate::Kind::Deb, "control/control", 256 << 10, limits)?;
    let text = String::from_utf8_lossy(&m.bytes);
    let mut out = serde_json::Map::new();
    for line in text.lines() {
        if line.starts_with([' ', '\t']) {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            if matches!(
                k,
                "Package"
                    | "Version"
                    | "Architecture"
                    | "Maintainer"
                    | "Description"
                    | "Depends"
                    | "Section"
                    | "Installed-Size"
                    | "Homepage"
            ) {
                out.insert(k.to_ascii_lowercase().replace('-', "_"), v.trim().into());
            }
        }
    }
    Ok(out)
}
