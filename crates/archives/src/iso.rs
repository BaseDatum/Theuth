//! ISO 9660 images: volume descriptors from sector 16, directory records walked iteratively from the root.
//! Joliet (UCS-2 names) is preferred when a supplementary descriptor announces it; plain ISO names lose
//! their `;1` version and a trailing dot.

use std::collections::HashSet;
use std::io::{self, Read, SeekFrom};

use crate::{Entry, EntryKind, Limits, ReadSeek, Step, Visitor};

const SECTOR: u64 = 2048;
/// Volume descriptors scanned before giving up on a terminator.
const MAX_DESCRIPTORS: u64 = 64;
/// Deepest directory nesting walked.
const MAX_DEPTH: usize = 64;
/// Most directory records read in one walk.
const MAX_RECORDS: u64 = 1_000_000;
/// Largest directory extent read.
const MAX_DIR: u64 = 16 << 20;

/// Days from 1970-01-01 to the proleptic Gregorian date `y-m-d`.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// What the volume descriptors say.
struct Volume {
    /// Root directory record (34 bytes) of the descriptor used for names.
    root: [u8; 34],
    joliet: bool,
    block: u64,
    primary: Vec<u8>,
    joliet_desc: Option<Vec<u8>>,
    el_torito: bool,
}

fn volume(src: &mut dyn ReadSeek) -> anyhow::Result<Volume> {
    let mut primary = None;
    let mut joliet = None;
    let mut el_torito = false;
    for i in 0..MAX_DESCRIPTORS {
        src.seek(SeekFrom::Start((16 + i) * SECTOR))?;
        let mut d = vec![0u8; SECTOR as usize];
        if src.read_exact(&mut d).is_err() || &d[1..6] != b"CD001" {
            // A missing terminator after a usable primary descriptor is tolerated.
            if primary.is_some() {
                break;
            }
            anyhow::bail!(
                "iso9660: bad or truncated volume descriptor at sector {}",
                16 + i
            );
        }
        match d[0] {
            0 if d[7..].starts_with(b"EL TORITO SPECIFICATION") => el_torito = true,
            1 if primary.is_none() => primary = Some(d),
            2 if joliet.is_none() && matches!(&d[88..91], b"%/@" | b"%/C" | b"%/E") => {
                joliet = Some(d)
            }
            255 => break,
            _ => {}
        }
    }
    let primary =
        primary.ok_or_else(|| anyhow::anyhow!("iso9660: no primary volume descriptor"))?;
    let block = match u16::from_le_bytes([primary[128], primary[129]]) {
        b @ (512 | 1024 | 2048) => u64::from(b),
        _ => SECTOR,
    };
    let names = joliet.as_ref().unwrap_or(&primary);
    let root: [u8; 34] = names[156..190].try_into()?;
    Ok(Volume {
        root,
        joliet: joliet.is_some(),
        block,
        primary,
        joliet_desc: joliet,
        el_torito,
    })
}

/// A directory record's 7-byte date as unix seconds.
fn record_time(b: &[u8]) -> Option<i64> {
    if b.iter().all(|&x| x == 0) {
        return None;
    }
    let days = days_from_civil(1900 + i64::from(b[0]), i64::from(b[1]), i64::from(b[2]));
    let offset = i64::from(b[6] as i8) * 15 * 60;
    Some(days * 86_400 + i64::from(b[3]) * 3_600 + i64::from(b[4]) * 60 + i64::from(b[5]) - offset)
}

/// A descriptor text field: ASCII (trailing spaces trimmed) or UCS-2BE for Joliet.
fn field(b: &[u8], joliet: bool) -> String {
    let s = if joliet {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(b).into_owned()
    };
    s.trim_end_matches([' ', '\0']).to_string()
}

fn record_name(raw: &[u8], joliet: bool) -> String {
    let mut s = field(raw, joliet);
    if let Some(i) = s.rfind(';') {
        s.truncate(i);
    }
    if !joliet && s.ends_with('.') {
        s.pop();
    }
    s
}

/// One directory record.
struct Record {
    extent: u64,
    size: u64,
    mtime: Option<i64>,
    flags: u8,
    name: String,
}

/// The records of a directory extent (`.` and `..` left out).
fn read_dir(
    src: &mut dyn ReadSeek,
    vol: &Volume,
    extent: u64,
    size: u64,
    count: &mut u64,
) -> anyhow::Result<Vec<Record>> {
    if size > MAX_DIR {
        anyhow::bail!("iso9660: directory extent of {size} bytes is too large");
    }
    src.seek(SeekFrom::Start(extent * vol.block))?;
    let mut buf = vec![0u8; size as usize];
    src.read_exact(&mut buf)
        .map_err(|_| anyhow::anyhow!("iso9660: truncated directory at block {extent}"))?;
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < buf.len() {
        let len = usize::from(buf[i]);
        if len == 0 {
            // Records never cross a sector: the rest of this one is padding.
            i = (i / SECTOR as usize + 1) * SECTOR as usize;
            continue;
        }
        let rec = buf
            .get(i..i + len)
            .filter(|r| r.len() >= 34)
            .ok_or_else(|| anyhow::anyhow!("iso9660: corrupt directory record"))?;
        *count += 1;
        if *count > MAX_RECORDS {
            anyhow::bail!("iso9660: more than {MAX_RECORDS} directory records");
        }
        let name_len = usize::from(rec[32]);
        let raw = rec
            .get(33..33 + name_len)
            .ok_or_else(|| anyhow::anyhow!("iso9660: corrupt directory record"))?;
        i += len;
        if raw == [0] || raw == [1] {
            continue;
        }
        out.push(Record {
            extent: u64::from(u32::from_le_bytes(rec[2..6].try_into()?)),
            size: u64::from(u32::from_le_bytes(rec[10..14].try_into()?)),
            mtime: record_time(&rec[18..25]),
            flags: rec[25],
            name: record_name(raw, vol.joliet),
        });
    }
    Ok(out)
}

pub(crate) fn walk(
    src: &mut dyn ReadSeek,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let vol = volume(src)?;
    let root_extent = u64::from(u32::from_le_bytes(vol.root[2..6].try_into()?));
    let root_size = u64::from(u32::from_le_bytes(vol.root[10..14].try_into()?));
    let mut visited = HashSet::from([root_extent]);
    let mut count = 0u64;
    let mut stack = vec![(root_extent, root_size, String::new(), 0usize)];
    while let Some((extent, size, dir, depth)) = stack.pop() {
        limits.check()?;
        let records = read_dir(src, &vol, extent, size, &mut count)?;
        let mut subdirs = Vec::new();
        // Extents of a multi-extent file so far (flag 0x80 on every record but the last).
        let mut parts: Vec<(u64, u64)> = Vec::new();
        for r in records {
            limits.check()?;
            parts.push((r.extent, r.size));
            if r.flags & 0x80 != 0 {
                continue;
            }
            let extents = std::mem::take(&mut parts);
            let path = if dir.is_empty() {
                r.name.clone()
            } else {
                format!("{dir}/{}", r.name)
            };
            let is_dir = r.flags & 0x02 != 0;
            let e = Entry {
                size: if is_dir {
                    0
                } else {
                    extents.iter().map(|p| p.1).sum()
                },
                mtime: r.mtime,
                kind: if is_dir {
                    EntryKind::Dir
                } else {
                    EntryKind::File
                },
                ..Entry::file(path, 0)
            };
            if is_dir {
                if depth + 1 >= MAX_DEPTH {
                    anyhow::bail!("iso9660: directories nested deeper than {MAX_DEPTH}");
                }
                if visited.insert(r.extent) {
                    subdirs.push((r.extent, r.size, e.path.clone(), depth + 1));
                }
            }
            let mut step = v.entry(&e)?;
            if step == Step::Read && !is_dir {
                let block = vol.block;
                step = v.body(&e, &mut |w| {
                    let mut n = 0;
                    for &(at, len) in &extents {
                        src.seek(SeekFrom::Start(at * block))?;
                        let got = io::copy(&mut (&mut *src).take(len), w)?;
                        if got < len {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "iso9660: truncated file extent",
                            ));
                        }
                        n += got;
                    }
                    Ok(n)
                })?;
            }
            if step == Step::Stop {
                return Ok(());
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(())
}

pub(crate) fn meta(
    src: &mut dyn ReadSeek,
) -> anyhow::Result<serde_json::Map<String, serde_json::Value>> {
    use serde_json::Value;
    let vol = volume(src)?;
    let p = &vol.primary;
    let (ids, j) = match &vol.joliet_desc {
        Some(d) => (d, true),
        None => (p, false),
    };
    let mut out = serde_json::Map::new();
    let mut put = |k: &str, v: String| {
        if !v.is_empty() {
            out.insert(k.into(), Value::String(v));
        }
    };
    put("volume_id", field(&ids[40..72], j));
    put("system_id", field(&ids[8..40], j));
    put("publisher", field(&ids[318..446], j));
    let c = &p[813..827];
    if c.iter().all(u8::is_ascii_digit) && c.iter().any(|&b| b != b'0') {
        let s = |r: std::ops::Range<usize>| String::from_utf8_lossy(&c[r]).into_owned();
        put(
            "creation_date",
            format!(
                "{}-{}-{}T{}:{}:{}",
                s(0..4),
                s(4..6),
                s(6..8),
                s(8..10),
                s(10..12),
                s(12..14)
            ),
        );
    }
    out.insert("joliet".into(), Value::Bool(vol.joliet));
    out.insert("el_torito".into(), Value::Bool(vol.el_torito));
    let blocks = u64::from(u32::from_le_bytes(p[80..84].try_into()?));
    out.insert("volume_size".into(), Value::from(blocks * vol.block));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use super::days_from_civil;
    use crate::{Detected, EntryKind, HEAD_BYTES, Kind, Limits, detect, list, read_member};

    fn fixture() -> Vec<u8> {
        let gz = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/sample.iso.gz"
        ))
        .unwrap();
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&gz[..])
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn lists_and_reads_the_joliet_fixture() {
        let bytes = fixture();
        assert_eq!(
            detect(&bytes[..HEAD_BYTES], "x.iso"),
            Some(Detected::Container(Kind::Iso))
        );
        let limits = Limits::default();
        let l = list(&mut Cursor::new(&bytes), Kind::Iso, 100, &limits).unwrap();
        let got: Vec<_> = l
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind, e.size))
            .collect();
        for want in [
            ("hello.txt", EntryKind::File, 10),
            ("sub", EntryKind::Dir, 0),
            ("sub/inner", EntryKind::Dir, 0),
            ("sub/inner/Long_Name_File.data", EntryKind::File, 24),
        ] {
            assert!(got.contains(&want), "{want:?} not in {got:?}");
        }
        assert_eq!((l.files, l.dirs), (2, 2));
        assert!(l.entries[0].mtime.unwrap() > 1_700_000_000);
        assert_eq!(l.meta.get("joliet").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            l.meta.get("el_torito").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(
            l.meta.get("volume_id").and_then(|v| v.as_str()),
            Some("isodir")
        );
        assert_eq!(
            l.meta.get("volume_size").and_then(|v| v.as_u64()),
            Some(31 * 2048)
        );
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Iso,
            "sub/inner/Long_Name_File.data",
            100,
            &limits,
        )
        .unwrap();
        assert_eq!(m.bytes, b"Inner Long Name content\n");
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Iso,
            "hello.txt",
            100,
            &limits,
        )
        .unwrap();
        assert_eq!(m.bytes, b"iso hello\n");
    }

    #[test]
    fn primary_names_without_joliet() {
        let mut bytes = fixture();
        // Turn the Joliet descriptor into an unknown one: the primary's 8.3 names are used.
        bytes[17 * 2048] = 3;
        let l = list(&mut Cursor::new(&bytes), Kind::Iso, 100, &Limits::default()).unwrap();
        let paths: Vec<_> = l.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"HELLO.TXT"), "{paths:?}");
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Iso,
            "HELLO.TXT",
            100,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(m.bytes, b"iso hello\n");
    }

    #[test]
    fn garbage_and_truncation_are_errors() {
        let limits = Limits::default();
        let bytes = fixture();
        for cut in [100, 0x8001, 0x8800, 0x9100] {
            assert!(
                list(&mut Cursor::new(&bytes[..cut]), Kind::Iso, 10, &limits).is_err(),
                "cut {cut}"
            );
        }
        let mut junk = vec![0u8; 0x9000];
        junk[0x8001..0x8006].copy_from_slice(b"CD001");
        junk[0x8000] = 1;
        junk[0x8000 + 156] = 34;
        junk[0x8000 + 158..0x8000 + 162].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
        junk[0x8000 + 166..0x8000 + 170].copy_from_slice(&4096u32.to_le_bytes());
        assert!(list(&mut Cursor::new(&junk), Kind::Iso, 10, &limits).is_err());
        // A directory record whose length runs past its extent.
        let mut bad = bytes.clone();
        let root =
            u32::from_le_bytes(bad[0x8800 + 158..0x8800 + 162].try_into().unwrap()) as usize * 2048;
        bad[root + 68] = 250;
        bad[root + 68 + 250..root + 2048].fill(0xee);
        let _ = list(&mut Cursor::new(&bad), Kind::Iso, 10, &limits);
    }
}
