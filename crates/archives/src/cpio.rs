//! cpio: SVR4 `newc` (`070701`) and `crc` (`070702`), POSIX `odc` (`070707`) and the old binary format
//! (`0x71c7`, either byte order). Streamed: headers are read in order, bodies are handed to the visitor or
//! skipped, the walk ends at `TRAILER!!!`.

use std::io::{self, Read};

use crate::{Entry, EntryKind, Limits, Step, Visitor};

/// Longest member name accepted (the header's name size is never trusted beyond it).
const MAX_NAME: u64 = 4096;
/// Most bytes of a symlink body kept as its target.
const MAX_LINK: u64 = 4096;

/// A reader counting the bytes it has produced (padding is relative to the stream start).
struct Counted<'a> {
    inner: Box<dyn Read + 'a>,
    pos: u64,
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Counted<'_> {
    /// Discard exactly `n` bytes; a short stream is an error.
    fn skip(&mut self, n: u64) -> anyhow::Result<()> {
        let got = io::copy(&mut (&mut *self).take(n), &mut io::sink())?;
        if got < n {
            anyhow::bail!("cpio: truncated archive");
        }
        Ok(())
    }

    /// Discard bytes up to the next multiple of `align`.
    fn pad(&mut self, align: u64) -> anyhow::Result<()> {
        let rem = self.pos % align;
        if rem != 0 {
            self.skip(align - rem)?;
        }
        Ok(())
    }
}

/// The fields of one header the walk needs.
struct Header {
    mode: u32,
    mtime: u64,
    name_size: u64,
    file_size: u64,
    /// Name and body padding.
    align: u64,
}

fn parse_num(field: &[u8], radix: u32) -> anyhow::Result<u64> {
    let s =
        std::str::from_utf8(field).map_err(|_| anyhow::anyhow!("cpio: corrupt header field"))?;
    u64::from_str_radix(s.trim_end_matches(['\0', ' ']), radix)
        .map_err(|_| anyhow::anyhow!("cpio: corrupt header field {s:?}"))
}

fn read_exact(r: &mut Counted<'_>, buf: &mut [u8]) -> anyhow::Result<()> {
    r.read_exact(buf).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => anyhow::anyhow!("cpio: truncated archive (no TRAILER!!!)"),
        _ => anyhow::Error::from(e).context("cpio"),
    })
}

fn read_header(r: &mut Counted<'_>) -> anyhow::Result<Header> {
    let mut magic = [0u8; 6];
    read_exact(r, &mut magic[..2])?;
    let binary = match magic[..2] {
        [0xc7, 0x71] => Some(false),
        [0x71, 0xc7] => Some(true),
        _ => None,
    };
    if let Some(big) = binary {
        let mut h = [0u8; 24];
        read_exact(r, &mut h)?;
        let u16_at = |i: usize| {
            let b = [h[i - 2], h[i - 1]];
            u64::from(if big {
                u16::from_be_bytes(b)
            } else {
                u16::from_le_bytes(b)
            })
        };
        // Offsets from the start of the 26-byte header; 32-bit values are two 16-bit words, high first.
        let word32 = |i: usize| (u16_at(i) << 16) | u16_at(i + 2);
        return Ok(Header {
            mode: u16_at(6) as u32,
            mtime: word32(16),
            name_size: u16_at(20),
            file_size: word32(22),
            align: 2,
        });
    }
    read_exact(r, &mut magic[2..])?;
    match &magic {
        b"070701" | b"070702" => {
            let mut h = [0u8; 104];
            read_exact(r, &mut h)?;
            let f = |i: usize| parse_num(&h[i * 8..i * 8 + 8], 16);
            Ok(Header {
                mode: f(1)? as u32,
                mtime: f(5)?,
                file_size: f(6)?,
                name_size: f(11)?,
                align: 4,
            })
        }
        b"070707" => {
            let mut h = [0u8; 70];
            read_exact(r, &mut h)?;
            Ok(Header {
                mode: parse_num(&h[12..18], 8)? as u32,
                mtime: parse_num(&h[42..53], 8)?,
                name_size: parse_num(&h[53..59], 8)?,
                file_size: parse_num(&h[59..70], 8)?,
                align: 1,
            })
        }
        _ => anyhow::bail!(
            "cpio: bad header magic {:02x?} at offset {}",
            magic,
            r.pos - 6
        ),
    }
}

fn kind_of(mode: u32) -> EntryKind {
    match mode & 0o170000 {
        0o040000 => EntryKind::Dir,
        0o100000 | 0 => EntryKind::File,
        0o120000 => EntryKind::Symlink,
        _ => EntryKind::Other,
    }
}

/// Walk a cpio stream; member paths get `prefix`. Returns `true` when the visitor stopped the walk.
pub(crate) fn walk(
    r: Box<dyn Read + '_>,
    prefix: &str,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<bool> {
    let mut r = Counted { inner: r, pos: 0 };
    loop {
        limits.check()?;
        let h = read_header(&mut r)?;
        if h.name_size == 0 || h.name_size > MAX_NAME {
            anyhow::bail!("cpio: implausible name size {}", h.name_size);
        }
        let mut raw = vec![0u8; h.name_size as usize];
        read_exact(&mut r, &mut raw)?;
        r.pad(h.align)?;
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let name = String::from_utf8_lossy(&raw[..end]);
        if name == "TRAILER!!!" {
            return Ok(false);
        }
        let size = h.file_size;
        let body_start = r.pos;
        let rel = name.trim_start_matches("./");
        if rel.is_empty() || rel == "." {
            r.skip(size)?;
            r.pad(h.align)?;
            continue;
        }
        let kind = kind_of(h.mode);
        let mut e = Entry {
            path: format!("{prefix}{rel}"),
            size,
            compressed: None,
            mtime: i64::try_from(h.mtime).ok(),
            kind,
            mode: Some(h.mode & 0o7777),
            encrypted: false,
            link: None,
        };
        if kind == EntryKind::Symlink {
            let mut target = Vec::new();
            (&mut r).take(size.min(MAX_LINK)).read_to_end(&mut target)?;
            e.link = Some(String::from_utf8_lossy(&target).into_owned());
        }
        let mut step = v.entry(&e)?;
        if step == Step::Read && kind == EntryKind::File {
            step = v.body(&e, &mut |w| io::copy(&mut (&mut r).take(size), w))?;
        }
        if step == Step::Stop {
            return Ok(true);
        }
        let done = r.pos - body_start;
        r.skip(size.saturating_sub(done))?;
        r.pad(h.align)?;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use crate::{Detected, EntryKind, Kind, Limits, detect, list, read_member};

    /// A `newc` archive of `(name, mode, body)` members, with its trailer.
    pub(crate) fn newc(members: &[(&str, u32, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut add = |name: &str, mode: u32, body: &[u8]| {
            let fields = [
                1,
                mode,
                0,
                0,
                1,
                1_700_000_000,
                body.len() as u32,
                0,
                0,
                0,
                0,
                name.len() as u32 + 1,
                0,
            ];
            out.extend_from_slice(b"070701");
            for f in fields {
                out.extend_from_slice(format!("{f:08X}").as_bytes());
            }
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
            out.extend_from_slice(body);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
        };
        for (name, mode, body) in members {
            add(name, *mode, body);
        }
        add("TRAILER!!!", 0, b"");
        out
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn check_fixture(name: &str, with_link: bool) {
        let bytes = fixture(name);
        assert_eq!(detect(&bytes, name), Some(Detected::Container(Kind::Cpio)));
        let l = list(
            &mut Cursor::new(&bytes),
            Kind::Cpio,
            100,
            &Limits::default(),
        )
        .unwrap();
        let paths: Vec<_> = l
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind, e.size))
            .collect();
        for want in [
            ("hello.txt", EntryKind::File, 10),
            ("docs", EntryKind::Dir, 0),
            ("docs/deep", EntryKind::Dir, 0),
            ("docs/deep/note.md", EntryKind::File, 17),
        ] {
            assert!(paths.contains(&want), "{name}: {want:?} not in {paths:?}");
        }
        assert_eq!(l.files, 2);
        assert_eq!(l.dirs, 2);
        if with_link {
            let link = l.entries.iter().find(|e| e.path == "link").unwrap();
            assert_eq!(
                (link.kind, link.link.as_deref()),
                (EntryKind::Symlink, Some("hello.txt"))
            );
            assert!(
                read_member(
                    &mut Cursor::new(&bytes),
                    Kind::Cpio,
                    "link",
                    100,
                    &Limits::default()
                )
                .is_err()
            );
        }
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Cpio,
            "docs/deep/note.md",
            100,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(m.bytes, b"nested file body\n");
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Cpio,
            "hello.txt",
            4,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(
            (m.bytes.as_slice(), m.truncated, m.size),
            (&b"hell"[..], true, 10)
        );
    }

    #[test]
    fn newc_fixture() {
        check_fixture("newc.cpio", true);
    }

    #[test]
    fn odc_fixture() {
        check_fixture("odc.cpio", true);
    }

    #[test]
    fn old_binary_fixture() {
        check_fixture("bin.cpio", false);
    }

    #[test]
    fn generated_newc_and_big_endian_binary() {
        let a = newc(&[("./a/", 0o040755, b""), ("./a/b.txt", 0o100644, b"abc")]);
        let l = list(&mut Cursor::new(&a), Kind::Cpio, 10, &Limits::default()).unwrap();
        assert_eq!(l.entries.len(), 2);
        assert_eq!(l.entries[1].path, "a/b.txt");
        let m = read_member(
            &mut Cursor::new(&a),
            Kind::Cpio,
            "a/b.txt",
            10,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(m.bytes, b"abc");

        // Old binary, big-endian: one 3-byte file, then the trailer.
        let mut b = Vec::new();
        for (name, mode, body) in [("x", 0o100644u16, &b"xyz"[..]), ("TRAILER!!!", 0, &b""[..])] {
            let n = name.len() as u16 + 1;
            for w in [
                0x71c7u16,
                0,
                0,
                mode,
                0,
                0,
                1,
                0,
                0,
                0,
                n,
                0,
                body.len() as u16,
            ] {
                b.extend_from_slice(&w.to_be_bytes());
            }
            b.extend_from_slice(name.as_bytes());
            b.push(0);
            if b.len() % 2 == 1 {
                b.push(0);
            }
            b.extend_from_slice(body);
            if b.len() % 2 == 1 {
                b.push(0);
            }
        }
        assert_eq!(detect(&b, ""), Some(Detected::Container(Kind::Cpio)));
        let m = read_member(
            &mut Cursor::new(&b),
            Kind::Cpio,
            "x",
            10,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(m.bytes, b"xyz");
    }

    #[test]
    fn garbage_and_truncation_are_errors() {
        let limits = Limits::default();
        for bad in [
            &b"070701zzzzzzzz"[..],
            b"070707",
            b"\xc7\x71\x01",
            b"0707019999",
        ] {
            assert!(list(&mut Cursor::new(bad), Kind::Cpio, 10, &limits).is_err());
        }
        let a = newc(&[("big", 0o100644, &[7u8; 100])]);
        for cut in [10, 120, 200, a.len() - 20] {
            assert!(
                list(&mut Cursor::new(&a[..cut]), Kind::Cpio, 10, &limits).is_err(),
                "cut {cut}"
            );
        }
        // A name size far past the cap is refused before any allocation.
        let mut huge = newc(&[]);
        huge[94..102].copy_from_slice(b"7FFFFFFF");
        assert!(list(&mut Cursor::new(&huge), Kind::Cpio, 10, &limits).is_err());
    }
}
