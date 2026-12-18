//! Zip and its packages (central directory), and the CRX2/CRX3 header in front of a Chrome extension's zip.

use std::io::{self, Read, Seek, SeekFrom};

use crate::{Entry, EntryKind, Limits, ReadSeek, Step, Visitor};

/// Byte offset of the zip inside a CRX: `Cr24`, version, then v2 `pubkey_len, sig_len` + both, or v3
/// `header_len` + the protobuf header.
pub(crate) fn crx_offset(src: &mut dyn ReadSeek) -> anyhow::Result<u64> {
    let mut h = [0u8; 16];
    src.seek(SeekFrom::Start(0))?;
    src.read_exact(&mut h[..12])?;
    let u = |h: &[u8; 16], i: usize| {
        u64::from(u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]))
    };
    let off = match u(&h, 4) {
        2 => {
            src.read_exact(&mut h[12..16])?;
            16 + u(&h, 8) + u(&h, 12)
        }
        3 => 12 + u(&h, 8),
        v => anyhow::bail!("crx: unknown header version {v}"),
    };
    let len = src.seek(SeekFrom::End(0))?;
    anyhow::ensure!(off < len, "crx: header runs past the end of the file");
    Ok(off)
}

/// A view of `inner` that starts at `base`, so the zip reader sees a plain zip.
struct Offset<'a> {
    inner: &'a mut dyn ReadSeek,
    base: u64,
}

impl Read for Offset<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for Offset<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let abs = match pos {
            SeekFrom::Start(n) => self.inner.seek(SeekFrom::Start(self.base + n))?,
            other => self.inner.seek(other)?,
        };
        abs.checked_sub(self.base)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))
    }
}

/// A zip name that is not flagged UTF-8 and is not valid UTF-8: try the legacy code pages zips are made
/// with (GBK, Shift-JIS), else the zip crate's CP437 reading.
fn name_of(f: &zip::read::ZipFile<'_, impl Read>) -> String {
    let raw = f.name_raw();
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_owned();
    }
    for enc in [encoding_rs::GBK, encoding_rs::SHIFT_JIS] {
        let (s, _, bad) = enc.decode(raw);
        if !bad {
            return s.into_owned();
        }
    }
    f.name()
        .map(|n| n.into_owned())
        .unwrap_or_else(|_| String::from_utf8_lossy(raw).into_owned())
}

pub(crate) fn walk(
    src: &mut dyn ReadSeek,
    base: u64,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let mut zip = zip::ZipArchive::new(Offset { inner: src, base })?;
    for i in 0..zip.len() {
        limits.check()?;
        let e = {
            let f = zip.by_index_raw(i)?;
            let mode = f.unix_mode();
            let kind = match mode.map(|m| m & 0o170000) {
                _ if f.is_dir() => EntryKind::Dir,
                Some(0o120000) => EntryKind::Symlink,
                Some(0o100000) | Some(0) | None => EntryKind::File,
                Some(_) => EntryKind::Other,
            };
            let mtime = f.last_modified().and_then(|d| {
                chrono_free_unix(
                    d.year(),
                    d.month(),
                    d.day(),
                    d.hour(),
                    d.minute(),
                    d.second(),
                )
            });
            Entry {
                path: name_of(&f),
                size: f.size(),
                compressed: Some(f.compressed_size()),
                mtime,
                kind,
                mode: mode.map(|m| m & 0o7777),
                encrypted: f.encrypted(),
                link: None,
            }
        };
        let step = match v.entry(&e)? {
            Step::Read => {
                let mut f = zip.by_index(i).map_err(|err| match err {
                    zip::result::ZipError::UnsupportedArchive(m) if m.contains("assword") => {
                        anyhow::anyhow!("{}: encrypted member; no password was given", e.path)
                    }
                    other => anyhow::anyhow!("{}: {other}", e.path),
                })?;
                let mut g = crate::stream::Guard::new(
                    Box::new(&mut f),
                    limits.clone(),
                    e.compressed.unwrap_or(0),
                );
                v.body(&e, &mut |w| io::copy(&mut g, w))?
            }
            s => s,
        };
        if step == Step::Stop {
            break;
        }
    }
    Ok(())
}

/// Unix seconds of a civil date-time (UTC), `None` when out of range.
pub(crate) fn chrono_free_unix(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<i64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 61 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let (y, m) = (i64::from(y) - i64::from(mo <= 2), i64::from(mo));
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + i64::from(h) * 3_600 + i64::from(mi) * 60 + i64::from(s))
}
