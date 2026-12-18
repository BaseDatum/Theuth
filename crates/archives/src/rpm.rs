//! RPM packages: a 96-byte lead, a signature header, the main header (package metadata) and a compressed
//! cpio payload. Only the header index and the handful of tags shown as metadata are read; the payload is
//! streamed through a guarded decoder into the cpio walker.

use std::io::{BufRead, BufReader, Read, SeekFrom};

use crate::{Codec, Limits, ReadSeek, Visitor};

const LEAD_MAGIC: [u8; 4] = [0xed, 0xab, 0xee, 0xdb];
const HEADER_MAGIC: [u8; 4] = [0x8e, 0xad, 0xe8, 0x01];
const LEAD_LEN: u64 = 96;
/// Most index entries one header may declare.
const MAX_INDEX: u32 = 100_000;
/// Most bytes one header's data store may declare.
const MAX_DATA: u32 = 64 << 20;
/// Longest string tag value read.
const MAX_STRING: u64 = 64 << 10;

const TYPE_INT32: u32 = 4;
const TYPE_STRING: u32 = 6;
const TYPE_STRING_ARRAY: u32 = 8;
const TYPE_I18NSTRING: u32 = 9;

/// The metadata tags shown, by key.
const TAGS: &[(u32, &str)] = &[
    (1000, "name"),
    (1001, "version"),
    (1002, "release"),
    (1003, "epoch"),
    (1004, "summary"),
    (1014, "license"),
    (1020, "url"),
    (1022, "arch"),
    (1124, "payload_format"),
    (1125, "payload_compressor"),
];
const TAG_PAYLOADFORMAT: u32 = 1124;
const TAG_PAYLOADCOMPRESSOR: u32 = 1125;

/// Where one header structure's parts are.
struct Header {
    /// Start of the index entries.
    index: u64,
    count: u32,
    /// Start of the data store.
    data: u64,
    data_len: u32,
}

impl Header {
    /// Read the header structure at `at`.
    fn read(src: &mut dyn ReadSeek, at: u64) -> anyhow::Result<Header> {
        src.seek(SeekFrom::Start(at))?;
        let mut h = [0u8; 16];
        src.read_exact(&mut h)
            .map_err(|_| anyhow::anyhow!("rpm: truncated header at offset {at}"))?;
        if h[..4] != HEADER_MAGIC {
            anyhow::bail!("rpm: bad header magic at offset {at}");
        }
        let count = u32::from_be_bytes([h[8], h[9], h[10], h[11]]);
        let data_len = u32::from_be_bytes([h[12], h[13], h[14], h[15]]);
        if count > MAX_INDEX || data_len > MAX_DATA {
            anyhow::bail!("rpm: implausible header ({count} index entries, {data_len} data bytes)");
        }
        let index = at + 16;
        Ok(Header {
            index,
            count,
            data: index + u64::from(count) * 16,
            data_len,
        })
    }

    fn end(&self) -> u64 {
        self.data + u64::from(self.data_len)
    }

    /// The `(type, offset, count)` of `tag`.
    fn find(&self, src: &mut dyn ReadSeek, tag: u32) -> anyhow::Result<Option<(u32, u32, u32)>> {
        src.seek(SeekFrom::Start(self.index))?;
        let mut r = BufReader::new((&mut *src).take(u64::from(self.count) * 16));
        let mut e = [0u8; 16];
        for _ in 0..self.count {
            r.read_exact(&mut e)
                .map_err(|_| anyhow::anyhow!("rpm: truncated header index"))?;
            let w = |i: usize| u32::from_be_bytes([e[i], e[i + 1], e[i + 2], e[i + 3]]);
            if w(0) == tag {
                return Ok(Some((w(4), w(8), w(12))));
            }
        }
        Ok(None)
    }

    /// The value of `tag` as a string (first element of an array or translation table).
    fn string(&self, src: &mut dyn ReadSeek, tag: u32) -> anyhow::Result<Option<String>> {
        let Some((ty, off, count)) = self.find(src, tag)? else {
            return Ok(None);
        };
        if off >= self.data_len || count == 0 {
            return Ok(None);
        }
        src.seek(SeekFrom::Start(self.data + u64::from(off)))?;
        let room = u64::from(self.data_len - off);
        match ty {
            TYPE_INT32 if room >= 4 => {
                let mut b = [0u8; 4];
                src.read_exact(&mut b)?;
                Ok(Some(u32::from_be_bytes(b).to_string()))
            }
            TYPE_STRING | TYPE_STRING_ARRAY | TYPE_I18NSTRING => {
                let mut buf = Vec::new();
                let mut r = BufReader::new((&mut *src).take(room.min(MAX_STRING)));
                r.read_until(0, &mut buf)?;
                if buf.last() == Some(&0) {
                    buf.pop();
                }
                Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
            }
            _ => Ok(None),
        }
    }
}

/// The main header and where the payload starts.
fn layout(src: &mut dyn ReadSeek) -> anyhow::Result<(Header, u64)> {
    src.seek(SeekFrom::Start(0))?;
    let mut lead = [0u8; LEAD_LEN as usize];
    src.read_exact(&mut lead)
        .map_err(|_| anyhow::anyhow!("rpm: truncated lead"))?;
    if lead[..4] != LEAD_MAGIC {
        anyhow::bail!("rpm: bad lead magic");
    }
    let sig = Header::read(src, LEAD_LEN)?;
    let main = Header::read(src, sig.end().next_multiple_of(8))?;
    let payload = main.end();
    Ok((main, payload))
}

pub(crate) fn walk(
    src: &mut dyn ReadSeek,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let (main, payload) = layout(src)?;
    if let Some(format) = main.string(src, TAG_PAYLOADFORMAT)?
        && format != "cpio"
    {
        anyhow::bail!("rpm: unsupported payload format {format:?}");
    }
    let compressor = main.string(src, TAG_PAYLOADCOMPRESSOR)?.unwrap_or_default();
    let total = src.seek(SeekFrom::End(0))?;
    if total < payload {
        anyhow::bail!("rpm: truncated before the payload");
    }
    src.seek(SeekFrom::Start(payload))?;
    let mut head = Vec::with_capacity(6);
    (&mut *src).take(6).read_to_end(&mut head)?;
    src.seek(SeekFrom::Start(payload))?;
    let codec = match Codec::sniff(&head) {
        Some(c) => Some(c),
        None if compressor == "lzma" => Some(Codec::Lzma),
        None if head.starts_with(b"0707") => None,
        None => anyhow::bail!("rpm: unrecognised payload compression {compressor:?}"),
    };
    let raw: Box<dyn Read + '_> = Box::new(BufReader::new(src));
    let r: Box<dyn Read + '_> = match codec {
        Some(c) => Box::new(crate::stream::Guard::new(
            crate::decoder(c, raw)?,
            limits.clone(),
            total - payload,
        )),
        None => raw,
    };
    crate::cpio::walk(r, "", limits, v).map(|_| ())
}

pub(crate) fn meta(
    src: &mut dyn ReadSeek,
) -> anyhow::Result<serde_json::Map<String, serde_json::Value>> {
    let (main, _) = layout(src)?;
    let mut out = serde_json::Map::new();
    for &(tag, key) in TAGS {
        if let Some(s) = main.string(src, tag)? {
            out.insert(key.to_string(), serde_json::Value::String(s));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use super::*;
    use crate::{Detected, EntryKind, Kind, detect, list, read_member};

    /// A header structure of `(tag, type, value)` entries (strings NUL-terminated, int32 aligned).
    fn header(tags: &[(u32, u32, &[u8])]) -> Vec<u8> {
        let mut index = Vec::new();
        let mut data: Vec<u8> = Vec::new();
        for &(tag, ty, val) in tags {
            if ty == TYPE_INT32 {
                while !data.len().is_multiple_of(4) {
                    data.push(0);
                }
            }
            for w in [tag, ty, data.len() as u32, 1] {
                index.extend_from_slice(&w.to_be_bytes());
            }
            data.extend_from_slice(val);
        }
        let mut out = HEADER_MAGIC.to_vec();
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend(index);
        out.extend(data);
        out
    }

    fn sample() -> Vec<u8> {
        let mut out = LEAD_MAGIC.to_vec();
        out.resize(LEAD_LEN as usize, 0);
        out.extend(header(&[
            (1000, TYPE_INT32, &[0, 0, 0, 1]),
            (1004, TYPE_STRING, b"md5\0"),
        ]));
        while !out.len().is_multiple_of(8) {
            out.push(0);
        }
        out.extend(header(&[
            (1000, TYPE_STRING, b"hello\0"),
            (1001, TYPE_STRING, b"1.2\0"),
            (1002, TYPE_STRING, b"3.el9\0"),
            (1003, TYPE_INT32, &[0, 0, 0, 2]),
            (1004, TYPE_I18NSTRING, b"Says hello\0"),
            (1022, TYPE_STRING, b"noarch\0"),
            (1124, TYPE_STRING, b"cpio\0"),
            (1125, TYPE_STRING, b"gzip\0"),
        ]));
        let cpio = crate::cpio::tests::newc(&[
            ("./usr", 0o040755, b""),
            ("./usr/share/hello/README", 0o100644, b"hello from rpm\n"),
            ("./usr/bin/hi", 0o120777, b"../share/hello/README"),
        ]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&cpio).unwrap();
        out.extend(gz.finish().unwrap());
        out
    }

    #[test]
    fn lists_reads_and_describes() {
        let bytes = sample();
        assert_eq!(
            detect(&bytes, "x.rpm"),
            Some(Detected::Container(Kind::Rpm))
        );
        let limits = Limits::default();
        let l = list(&mut Cursor::new(&bytes), Kind::Rpm, 10, &limits).unwrap();
        let got: Vec<_> = l
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind, e.size))
            .collect();
        assert_eq!(
            got,
            [
                ("usr", EntryKind::Dir, 0),
                ("usr/share/hello/README", EntryKind::File, 15),
                ("usr/bin/hi", EntryKind::Symlink, 21)
            ]
        );
        let m = |k: &str| l.meta.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        assert_eq!(m("name").as_deref(), Some("hello"));
        assert_eq!(m("version").as_deref(), Some("1.2"));
        assert_eq!(m("release").as_deref(), Some("3.el9"));
        assert_eq!(m("epoch").as_deref(), Some("2"));
        assert_eq!(m("summary").as_deref(), Some("Says hello"));
        assert_eq!(m("arch").as_deref(), Some("noarch"));
        assert_eq!(m("payload_compressor").as_deref(), Some("gzip"));
        assert_eq!(m("license"), None);
        let member = read_member(
            &mut Cursor::new(&bytes),
            Kind::Rpm,
            "usr/share/hello/README",
            100,
            &limits,
        )
        .unwrap();
        assert_eq!(member.bytes, b"hello from rpm\n");
    }

    #[test]
    fn garbage_and_truncation_are_errors() {
        let limits = Limits::default();
        let bytes = sample();
        for cut in [3, 50, 100, 130, bytes.len() - 10] {
            let part = &bytes[..cut];
            assert!(
                list(&mut Cursor::new(part), Kind::Rpm, 10, &limits).is_err(),
                "cut {cut}"
            );
        }
        let mut junk = LEAD_MAGIC.to_vec();
        junk.resize(400, 0xff);
        assert!(list(&mut Cursor::new(&junk), Kind::Rpm, 10, &limits).is_err());
        // An index count past the bound is refused up front.
        let mut huge = bytes.clone();
        huge[104..108].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(list(&mut Cursor::new(&huge), Kind::Rpm, 10, &limits).is_err());
    }
}
