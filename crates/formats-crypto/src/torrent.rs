//! BitTorrent metainfo (`.torrent`, BEP 3/12/19/52): name, files, sizes, piece length, trackers, web seeds and the
//! info-hash (SHA-1 of the bencoded `info` dict; SHA-256 too for v2/hybrid torrents).

use crate::util;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A bencoded value; dicts keep the raw span of each value (for the info-hash).
pub enum B<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<B<'a>>),
    Dict(BTreeMap<&'a [u8], (B<'a>, &'a [u8])>),
}

const MAX_DEPTH: u32 = 64;

fn parse<'a>(b: &'a [u8], depth: u32, budget: &mut usize) -> Result<(B<'a>, &'a [u8]), String> {
    if depth > MAX_DEPTH {
        return Err("bencode nested too deep".into());
    }
    if *budget == 0 {
        return Err("too many bencode values".into());
    }
    *budget -= 1;
    match b.first() {
        Some(b'i') => {
            let end = b
                .iter()
                .position(|c| *c == b'e')
                .ok_or("unterminated integer")?;
            let n = std::str::from_utf8(&b[1..end])
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or("bad integer")?;
            Ok((B::Int(n), &b[end + 1..]))
        }
        Some(b'l') => {
            let mut rest = &b[1..];
            let mut v = Vec::new();
            while rest.first() != Some(&b'e') {
                let (x, r) = parse(rest, depth + 1, budget)?;
                v.push(x);
                rest = r;
            }
            Ok((B::List(v), &rest[1..]))
        }
        Some(b'd') => {
            let mut rest = &b[1..];
            let mut m = BTreeMap::new();
            while rest.first() != Some(&b'e') {
                let (k, r) = parse(rest, depth + 1, budget)?;
                let B::Bytes(k) = k else {
                    return Err("dictionary key is not a string".into());
                };
                let (val, r2) = parse(r, depth + 1, budget)?;
                let span = &r[..r.len() - r2.len()];
                m.insert(k, (val, span));
                rest = r2;
            }
            Ok((B::Dict(m), &rest[1..]))
        }
        Some(c) if c.is_ascii_digit() => {
            let colon = b
                .iter()
                .position(|c| *c == b':')
                .ok_or("string without ':'")?;
            let n: usize = std::str::from_utf8(&b[..colon])
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or("bad string length")?;
            let end = colon.checked_add(1 + n).ok_or("bad string length")?;
            let s = b.get(colon + 1..end).ok_or("string runs past the end")?;
            Ok((B::Bytes(s), &b[end..]))
        }
        Some(_) => Err("unexpected byte".into()),
        None => Err("unexpected end of data".into()),
    }
}

impl<'a> B<'a> {
    fn get(&self, k: &str) -> Option<&B<'a>> {
        match self {
            B::Dict(m) => m.get(k.as_bytes()).map(|(v, _)| v),
            _ => None,
        }
    }
    fn str(&self) -> Option<String> {
        match self {
            B::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        }
    }
    fn int(&self) -> Option<i64> {
        match self {
            B::Int(i) => Some(*i),
            _ => None,
        }
    }
    fn list(&self) -> &[B<'a>] {
        match self {
            B::List(l) => l,
            _ => &[],
        }
    }
}

/// Head check: a dict whose first keys are metainfo keys.
pub fn sniff(head: &[u8]) -> u8 {
    if !head.starts_with(b"d") {
        return 0;
    }
    let h = &head[..head.len().min(4096)];
    let has = |n: &[u8]| h.windows(n.len()).any(|w| w == n);
    if head.starts_with(b"d8:announce")
        || head.starts_with(b"d13:announce-list")
        || head.starts_with(b"d4:info")
    {
        100
    } else if has(b"4:infod") && (has(b"12:piece lengthi") || has(b"6:pieces")) {
        90
    } else {
        0
    }
}

/// A parsed torrent: summary and the file list.
pub struct Torrent {
    pub summary: Value,
    pub files: Vec<(String, u64)>,
}

fn path_of(l: &[B<'_>]) -> String {
    l.iter().filter_map(B::str).collect::<Vec<_>>().join("/")
}

/// v2 file tree: { name: { "": { length, pieces root } } | subtree }.
fn walk_tree(t: &B<'_>, prefix: &str, out: &mut Vec<(String, u64)>, depth: u32) {
    let B::Dict(m) = t else { return };
    if depth > MAX_DEPTH || out.len() > 1_000_000 {
        return;
    }
    for (k, (v, _)) in m {
        let name = String::from_utf8_lossy(k);
        if k.is_empty() {
            out.push((
                prefix.to_string(),
                v.get("length").and_then(B::int).unwrap_or(0).max(0) as u64,
            ));
            continue;
        }
        let p = if prefix.is_empty() {
            name.into_owned()
        } else {
            format!("{prefix}/{name}")
        };
        walk_tree(v, &p, out, depth + 1);
    }
}

/// Parse and describe a metainfo file.
pub fn describe(b: &[u8]) -> Result<Torrent, String> {
    let mut budget = 5_000_000usize;
    let (root, _) = parse(b, 0, &mut budget)?;
    let B::Dict(m) = &root else {
        return Err("metainfo is not a dictionary".into());
    };
    let (info, info_raw) = m.get(&b"info"[..]).ok_or("no info dictionary")?;
    let name = info
        .get("name.utf-8")
        .or(info.get("name"))
        .and_then(B::str)
        .unwrap_or_default();
    let piece_len = info.get("piece length").and_then(B::int).unwrap_or(0);
    let meta_version = info.get("meta version").and_then(B::int).unwrap_or(1);
    let mut files = Vec::new();
    if let Some(l) = info.get("length").and_then(B::int) {
        files.push((name.clone(), l.max(0) as u64));
    } else if let Some(fs) = info.get("files") {
        for f in fs.list() {
            if files.len() >= 1_000_000 {
                break;
            }
            let p = f
                .get("path.utf-8")
                .or(f.get("path"))
                .map(|p| path_of(p.list()))
                .unwrap_or_default();
            let pad = f
                .get("attr")
                .and_then(B::str)
                .is_some_and(|a| a.contains('p'));
            if !pad {
                files.push((
                    format!("{name}/{p}"),
                    f.get("length").and_then(B::int).unwrap_or(0).max(0) as u64,
                ));
            }
        }
    } else if let Some(tree) = info.get("file tree") {
        walk_tree(tree, &name, &mut files, 0);
    }
    let total: u64 = files.iter().map(|(_, s)| *s).sum();
    let pieces = match info.get("pieces") {
        Some(B::Bytes(p)) => Some(p.len() / 20),
        _ => None,
    };
    let mut trackers: Vec<String> = Vec::new();
    if let Some(a) = root.get("announce").and_then(B::str) {
        trackers.push(a);
    }
    if let Some(al) = root.get("announce-list") {
        for tier in al.list() {
            for t in tier.list() {
                if let Some(s) = t.str()
                    && !trackers.contains(&s)
                {
                    trackers.push(s);
                }
            }
        }
    }
    let web_seeds: Vec<String> = match root.get("url-list") {
        Some(B::List(l)) => l.iter().filter_map(B::str).collect(),
        Some(b @ B::Bytes(_)) => b.str().into_iter().collect(),
        _ => Vec::new(),
    };
    let mut v = json!({
        "kind": "torrent",
        "name": name,
        "info_hash": hex::encode(util::sha1(info_raw)),
        "total_size": total,
        "file_count": files.len(),
        "piece_length": piece_len,
        "pieces": pieces,
        "private": info.get("private").and_then(B::int) == Some(1),
        "trackers": trackers,
        "web_seeds": web_seeds,
        "meta_version": meta_version,
        "comment": root.get("comment").and_then(B::str),
        "created_by": root.get("created by").and_then(B::str),
        "creation_date": root.get("creation date").and_then(B::int).map(util::rfc3339),
        "magnet": format!("magnet:?xt=urn:btih:{}", hex::encode(util::sha1(info_raw))),
    });
    if meta_version == 2 || info.get("file tree").is_some() {
        v["info_hash_v2"] = hex::encode(util::sha256(info_raw)).into();
    }
    if let Some(src) = info.get("source").and_then(B::str) {
        v["source"] = src.into();
    }
    Ok(Torrent { summary: v, files })
}
