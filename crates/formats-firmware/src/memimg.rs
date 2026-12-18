//! Sparse memory images: Intel HEX and Motorola S-record readers/writers, raw binary, byte-range diff.

use crate::{hex, Crc32};
use formats::FmtError;
use std::collections::BTreeMap;

/// Where execution starts, as recorded by the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// Intel HEX type 05 / S-record S7/S8/S9.
    Linear(u64),
    /// Intel HEX type 03 (CS:IP).
    Segment { cs: u16, ip: u16 },
}

impl Start {
    pub fn linear(self) -> u64 {
        match self {
            Start::Linear(a) => a,
            Start::Segment { cs, ip } => ((cs as u64) << 4) + ip as u64,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BadRecord {
    pub line: usize,
    pub reason: String,
}

/// A parsed image: contiguous chunks keyed by start address.
#[derive(Debug, Clone, Default)]
pub struct MemImage {
    pub chunks: BTreeMap<u64, Vec<u8>>,
    pub start: Option<Start>,
    /// S0 header text.
    pub header: Option<String>,
    /// Record counts by type ("data", "eof", "ext_linear", "S1", ...).
    pub records: BTreeMap<String, usize>,
    pub bad: Vec<BadRecord>,
    /// Bytes written more than once (later records win).
    pub overlap_bytes: u64,
    /// Record count claimed by an S5/S6 record, if any.
    pub declared_count: Option<u64>,
}

impl MemImage {
    pub fn total_bytes(&self) -> u64 {
        self.chunks.values().map(|c| c.len() as u64).sum()
    }

    pub fn min_addr(&self) -> Option<u64> {
        self.chunks.keys().next().copied()
    }

    pub fn end_addr(&self) -> Option<u64> {
        self.chunks
            .iter()
            .next_back()
            .map(|(a, d)| a + d.len() as u64)
    }

    pub fn crc32(&self) -> u32 {
        let mut c = Crc32::new();
        for d in self.chunks.values() {
            c.update(d);
        }
        c.finish()
    }

    pub fn byte_sum(&self) -> u64 {
        self.chunks
            .values()
            .flat_map(|d| d.iter())
            .map(|&b| b as u64)
            .sum()
    }

    pub fn read_u32_le(&self, addr: u64) -> Option<u32> {
        let (base, d) = self.chunks.range(..=addr).next_back()?;
        let off = (addr - base) as usize;
        let b = d.get(off..off + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Build an image from possibly unordered, possibly overlapping records.
    pub fn from_records(mut recs: Vec<(u64, Vec<u8>)>) -> (BTreeMap<u64, Vec<u8>>, u64) {
        recs.retain(|(_, d)| !d.is_empty());
        // Stable sort keeps file order among equal addresses, so later records win on overlap.
        recs.sort_by_key(|(a, _)| *a);
        let mut chunks: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        let mut overlap = 0u64;
        let mut cur: Option<(u64, Vec<u8>)> = None;
        for (addr, data) in recs {
            match cur.as_mut() {
                Some((ca, cd)) if addr <= *ca + cd.len() as u64 => {
                    let off = (addr - *ca) as usize;
                    let over = (cd.len() - off).min(data.len());
                    overlap += over as u64;
                    cd[off..off + over].copy_from_slice(&data[..over]);
                    cd.extend_from_slice(&data[over..]);
                }
                _ => {
                    if let Some((a, d)) = cur.take() {
                        chunks.insert(a, d);
                    }
                    cur = Some((addr, data));
                }
            }
        }
        if let Some((a, d)) = cur {
            chunks.insert(a, d);
        }
        (chunks, overlap)
    }

    /// Bytes in `[from, to)` as one buffer, gaps filled with `fill`.
    pub fn flatten(&self, from: u64, to: u64, fill: u8) -> Vec<u8> {
        let mut out = vec![fill; (to - from) as usize];
        for (a, d) in &self.chunks {
            let end = a + d.len() as u64;
            if end <= from || *a >= to {
                continue;
            }
            let s = (*a).max(from);
            let e = end.min(to);
            out[(s - from) as usize..(e - from) as usize]
                .copy_from_slice(&d[(s - a) as usize..(e - a) as usize]);
        }
        out
    }

    /// Restrict to `[from, to)`.
    pub fn clip(&self, from: u64, to: u64) -> MemImage {
        let mut out = MemImage {
            start: self.start,
            header: self.header.clone(),
            ..Default::default()
        };
        for (a, d) in &self.chunks {
            let end = a + d.len() as u64;
            if end <= from || *a >= to {
                continue;
            }
            let s = (*a).max(from);
            let e = end.min(to);
            out.chunks
                .insert(s, d[(s - a) as usize..(e - a) as usize].to_vec());
        }
        out
    }
}

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Parse Intel HEX text. Bad lines (checksum, syntax) are recorded, not fatal, unless no record parses.
pub fn parse_ihex(text: &str) -> Result<MemImage, FmtError> {
    let mut img = MemImage::default();
    let mut recs = Vec::new();
    let mut base: u64 = 0;
    let mut seen_valid = false;
    for (i, raw) in text.lines().enumerate() {
        let line_no = i + 1;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Some(body) = line.strip_prefix(':') else {
            img.bad.push(BadRecord {
                line: line_no,
                reason: "line does not start with ':'".into(),
            });
            continue;
        };
        let Some(b) = hex_bytes(body) else {
            img.bad.push(BadRecord {
                line: line_no,
                reason: "invalid hex digits".into(),
            });
            continue;
        };
        if b.len() < 5 || b.len() != b[0] as usize + 5 {
            img.bad.push(BadRecord {
                line: line_no,
                reason: "record length mismatch".into(),
            });
            continue;
        }
        let sum = b.iter().fold(0u8, |a, &x| a.wrapping_add(x));
        if sum != 0 {
            img.bad.push(BadRecord {
                line: line_no,
                reason: format!("checksum mismatch (record sums to {sum:#04x})"),
            });
            continue;
        }
        seen_valid = true;
        let n = b[0] as usize;
        let off = u16::from_be_bytes([b[1], b[2]]) as u64;
        let data = &b[4..4 + n];
        let kind = match b[3] {
            0x00 => {
                recs.push((base + off, data.to_vec()));
                "data"
            }
            0x01 => "eof",
            0x02 if n == 2 => {
                base = (u16::from_be_bytes([data[0], data[1]]) as u64) << 4;
                "ext_segment"
            }
            0x03 if n == 4 => {
                img.start = Some(Start::Segment {
                    cs: u16::from_be_bytes([data[0], data[1]]),
                    ip: u16::from_be_bytes([data[2], data[3]]),
                });
                "start_segment"
            }
            0x04 if n == 2 => {
                base = (u16::from_be_bytes([data[0], data[1]]) as u64) << 16;
                "ext_linear"
            }
            0x05 if n == 4 => {
                img.start =
                    Some(Start::Linear(
                        u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as u64,
                    ));
                "start_linear"
            }
            t => {
                img.bad.push(BadRecord {
                    line: line_no,
                    reason: format!("unknown or malformed record type {t:#04x}"),
                });
                continue;
            }
        };
        *img.records.entry(kind.into()).or_default() += 1;
        if kind == "eof" {
            break;
        }
    }
    if !seen_valid {
        return Err(FmtError::Parse("no valid Intel HEX records".into()));
    }
    let (chunks, overlap) = MemImage::from_records(recs);
    img.chunks = chunks;
    img.overlap_bytes = overlap;
    Ok(img)
}

/// Parse Motorola S-record text.
pub fn parse_srec(text: &str) -> Result<MemImage, FmtError> {
    let mut img = MemImage::default();
    let mut recs = Vec::new();
    let mut seen_valid = false;
    for (i, raw) in text.lines().enumerate() {
        let line_no = i + 1;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let bytes = line.as_bytes();
        if bytes.len() < 4 || bytes[0] != b'S' || !bytes[1].is_ascii_digit() {
            img.bad.push(BadRecord {
                line: line_no,
                reason: "line does not start with S0-S9".into(),
            });
            continue;
        }
        let t = bytes[1] - b'0';
        let Some(b) = hex_bytes(&line[2..]) else {
            img.bad.push(BadRecord {
                line: line_no,
                reason: "invalid hex digits".into(),
            });
            continue;
        };
        if b.is_empty() || b.len() != b[0] as usize + 1 {
            img.bad.push(BadRecord {
                line: line_no,
                reason: "record length mismatch".into(),
            });
            continue;
        }
        let sum = b[..b.len() - 1].iter().fold(0u8, |a, &x| a.wrapping_add(x));
        if !sum != b[b.len() - 1] {
            img.bad.push(BadRecord {
                line: line_no,
                reason: format!(
                    "checksum mismatch (expected {:#04x}, found {:#04x})",
                    !sum,
                    b[b.len() - 1]
                ),
            });
            continue;
        }
        let alen = match t {
            0 | 1 | 5 | 9 => 2,
            2 | 6 | 8 => 3,
            3 | 7 => 4,
            _ => {
                img.bad.push(BadRecord {
                    line: line_no,
                    reason: format!("reserved record type S{t}"),
                });
                continue;
            }
        };
        if b.len() < 2 + alen {
            img.bad.push(BadRecord {
                line: line_no,
                reason: "record too short for its address".into(),
            });
            continue;
        }
        seen_valid = true;
        let addr = b[1..1 + alen]
            .iter()
            .fold(0u64, |a, &x| (a << 8) | x as u64);
        let data = &b[1 + alen..b.len() - 1];
        match t {
            0 => {
                img.header = Some(
                    String::from_utf8_lossy(data)
                        .trim_end_matches('\0')
                        .to_string(),
                )
            }
            1..=3 => recs.push((addr, data.to_vec())),
            5 | 6 => img.declared_count = Some(addr),
            _ => img.start = Some(Start::Linear(addr)),
        }
        *img.records.entry(format!("S{t}")).or_default() += 1;
    }
    if !seen_valid {
        return Err(FmtError::Parse("no valid S-records".into()));
    }
    let (chunks, overlap) = MemImage::from_records(recs);
    img.chunks = chunks;
    img.overlap_bytes = overlap;
    Ok(img)
}

/// Raw binary loaded at `base`.
pub fn from_bin(data: Vec<u8>, base: u64) -> MemImage {
    let mut img = MemImage::default();
    if !data.is_empty() {
        img.chunks.insert(base, data);
    }
    img
}

fn push_ihex(out: &mut String, kind: u8, off: u16, data: &[u8]) {
    let mut b = Vec::with_capacity(data.len() + 5);
    b.push(data.len() as u8);
    b.extend_from_slice(&off.to_be_bytes());
    b.push(kind);
    b.extend_from_slice(data);
    let sum = b.iter().fold(0u8, |a, &x| a.wrapping_add(x));
    b.push(sum.wrapping_neg());
    out.push(':');
    for x in b {
        out.push_str(&format!("{x:02X}"));
    }
    out.push('\n');
}

/// Write Intel HEX (I32HEX: type 04 extended linear addresses).
pub fn write_ihex(img: &MemImage, record_len: usize) -> Result<String, FmtError> {
    let record_len = record_len.clamp(1, 255);
    if img.end_addr().unwrap_or(0) > 0x1_0000_0000 {
        return Err(FmtError::Unsupported(
            "Intel HEX addresses are limited to 32 bits".into(),
        ));
    }
    let mut out = String::new();
    let mut upper: Option<u64> = None;
    for (a, d) in &img.chunks {
        let mut addr = *a;
        let mut rest = &d[..];
        while !rest.is_empty() {
            let hi = addr >> 16;
            if upper != Some(hi) {
                push_ihex(&mut out, 0x04, 0, &(hi as u16).to_be_bytes());
                upper = Some(hi);
            }
            let to_boundary = 0x1_0000 - (addr & 0xFFFF);
            let n = rest.len().min(record_len).min(to_boundary as usize);
            push_ihex(&mut out, 0x00, (addr & 0xFFFF) as u16, &rest[..n]);
            addr += n as u64;
            rest = &rest[n..];
        }
    }
    match img.start {
        Some(Start::Segment { cs, ip }) => {
            let mut d = cs.to_be_bytes().to_vec();
            d.extend_from_slice(&ip.to_be_bytes());
            push_ihex(&mut out, 0x03, 0, &d);
        }
        Some(Start::Linear(a)) => push_ihex(&mut out, 0x05, 0, &(a as u32).to_be_bytes()),
        None => {}
    }
    push_ihex(&mut out, 0x01, 0, &[]);
    Ok(out)
}

fn push_srec(out: &mut String, t: u8, addr: u64, alen: usize, data: &[u8]) {
    let mut b = Vec::with_capacity(alen + data.len() + 2);
    b.push((alen + data.len() + 1) as u8);
    for i in (0..alen).rev() {
        b.push((addr >> (8 * i)) as u8);
    }
    b.extend_from_slice(data);
    let sum = b.iter().fold(0u8, |a, &x| a.wrapping_add(x));
    b.push(!sum);
    out.push('S');
    out.push((b'0' + t) as char);
    for x in b {
        out.push_str(&format!("{x:02X}"));
    }
    out.push('\n');
}

/// Write Motorola S-records, picking S1/S2/S3 by the highest address.
pub fn write_srec(img: &MemImage, record_len: usize, header: &str) -> Result<String, FmtError> {
    let max = img
        .end_addr()
        .unwrap_or(0)
        .saturating_sub(1)
        .max(img.start.map(Start::linear).unwrap_or(0));
    let (dt, alen, term) = if max <= 0xFFFF {
        (1u8, 2usize, 9u8)
    } else if max <= 0xFF_FFFF {
        (2, 3, 8)
    } else if max <= 0xFFFF_FFFF {
        (3, 4, 7)
    } else {
        return Err(FmtError::Unsupported(
            "S-record addresses are limited to 32 bits".into(),
        ));
    };
    let record_len = record_len.clamp(1, 255 - alen - 1);
    let mut out = String::new();
    push_srec(&mut out, 0, 0, 2, header.as_bytes());
    let mut count = 0u64;
    for (a, d) in &img.chunks {
        for (i, c) in d.chunks(record_len).enumerate() {
            push_srec(&mut out, dt, a + (i * record_len) as u64, alen, c);
            count += 1;
        }
    }
    if count <= 0xFFFF {
        push_srec(&mut out, 5, count, 2, &[]);
    } else if count <= 0xFF_FFFF {
        push_srec(&mut out, 6, count, 3, &[]);
    }
    push_srec(
        &mut out,
        term,
        img.start.map(Start::linear).unwrap_or(0),
        alen,
        &[],
    );
    Ok(out)
}

/// Byte-level change kinds between two images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Removed,
    Changed,
}

impl Change {
    pub fn as_str(self) -> &'static str {
        match self {
            Change::Added => "added",
            Change::Removed => "removed",
            Change::Changed => "changed",
        }
    }
}

/// Ranges `(start, len, change)` where `b` differs from `a`, merged when adjacent and of the same kind.
pub fn diff_images(a: &MemImage, b: &MemImage) -> Vec<(u64, u64, Change)> {
    let mut bounds: Vec<u64> = Vec::new();
    for img in [a, b] {
        for (s, d) in &img.chunks {
            bounds.push(*s);
            bounds.push(s + d.len() as u64);
        }
    }
    bounds.sort_unstable();
    bounds.dedup();
    let slice = |img: &MemImage, s: u64, e: u64| -> Option<Vec<u8>> {
        let (base, d) = img.chunks.range(..=s).next_back()?;
        if base + d.len() as u64 >= e {
            Some(d[(s - base) as usize..(e - base) as usize].to_vec())
        } else {
            None
        }
    };
    let mut out: Vec<(u64, u64, Change)> = Vec::new();
    let mut push = |s: u64, len: u64, c: Change| {
        if let Some(last) = out.last_mut() {
            if last.2 == c && last.0 + last.1 == s {
                last.1 += len;
                return;
            }
        }
        out.push((s, len, c));
    };
    for w in bounds.windows(2) {
        let (s, e) = (w[0], w[1]);
        match (slice(a, s, e), slice(b, s, e)) {
            (Some(x), Some(y)) => {
                let mut i = 0;
                while i < x.len() {
                    if x[i] != y[i] {
                        let j = (i..x.len()).find(|&j| x[j] == y[j]).unwrap_or(x.len());
                        push(s + i as u64, (j - i) as u64, Change::Changed);
                        i = j;
                    } else {
                        i += 1;
                    }
                }
            }
            (Some(_), None) => push(s, e - s, Change::Removed),
            (None, Some(_)) => push(s, e - s, Change::Added),
            (None, None) => {}
        }
    }
    out
}

/// First `n` bytes at `addr` as hex, for diff previews.
pub fn preview(img: &MemImage, addr: u64, len: u64, n: usize) -> String {
    let n = (len as usize).min(n);
    let Some((base, d)) = img.chunks.range(..=addr).next_back() else {
        return String::new();
    };
    let off = (addr - base) as usize;
    match d.get(off..off + n) {
        Some(b) => {
            let s: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
            s.join(" ") + if (len as usize) > n { " …" } else { "" }
        }
        None => String::new(),
    }
}

pub fn range_str(s: u64, len: u64) -> String {
    format!("{}..{}", hex(s), hex(s + len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ihex_round_trip_with_gaps_and_boundaries() {
        let recs = vec![
            (0x0000_FFF8u64, (0u8..32).collect::<Vec<_>>()),
            (0x2000_0000, vec![0xAA; 5]),
        ];
        let (chunks, _) = MemImage::from_records(recs);
        let img = MemImage {
            chunks,
            start: Some(Start::Linear(0x0800_0101)),
            ..Default::default()
        };
        let text = write_ihex(&img, 16).unwrap();
        let back = parse_ihex(&text).unwrap();
        assert_eq!(back.chunks, img.chunks);
        assert_eq!(back.start, img.start);
        assert!(back.bad.is_empty());
        let s = write_srec(&img, 32, "t").unwrap();
        let back = parse_srec(&s).unwrap();
        assert_eq!(back.chunks, img.chunks);
        assert_eq!(back.declared_count, Some(back.records["S3"] as u64));
    }

    #[test]
    fn overlap_later_wins() {
        let (c, over) = MemImage::from_records(vec![(0, vec![1, 2, 3, 4]), (2, vec![9, 9, 9])]);
        assert_eq!(over, 2);
        assert_eq!(c[&0], vec![1, 2, 9, 9, 9]);
    }

    #[test]
    fn diff_kinds() {
        let a = from_bin(vec![0, 1, 2, 3, 4, 5], 0x100);
        let mut b = a.clone();
        b.chunks.get_mut(&0x100).unwrap()[2] = 0xFF;
        b.chunks.get_mut(&0x100).unwrap().truncate(4);
        b.chunks.insert(0x200, vec![7, 7]);
        let d = diff_images(&a, &b);
        assert_eq!(
            d,
            vec![
                (0x102, 1, Change::Changed),
                (0x104, 2, Change::Removed),
                (0x200, 2, Change::Added)
            ]
        );
    }
}
