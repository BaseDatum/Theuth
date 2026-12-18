//! Electron asar: a Chromium pickle holding a JSON directory tree, then the concatenated file bodies.
//! Layout: `[u32 4][u32 header_size][u32 pickle payload size][u32 json_len][json …]`, bodies from
//! `8 + header_size`. Files marked `unpacked` live beside the archive (`app.asar.unpacked/`): listed, not read.

use std::io::{self, Read, SeekFrom};

use serde_json::{Map, Value};

use crate::{Entry, EntryKind, Limits, ReadSeek, Step, Visitor};

/// Largest JSON header read.
const MAX_JSON: u64 = 64 << 20;
/// Deepest directory nesting walked.
const MAX_DEPTH: usize = 64;

/// The pickle header fields: `(header_size, json_len)`, when `head` holds a plausible one.
fn pickle(head: &[u8]) -> Option<(u64, u64)> {
    let u = |i: usize| {
        head.get(i..i + 4)
            .map(|b| u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
    };
    let (four, header_size, payload, json_len) = (u(0)?, u(4)?, u(8)?, u(12)?);
    (four == 4 && payload + 4 == header_size && json_len + 4 <= payload)
        .then_some((header_size, json_len))
}

pub(crate) fn sniff(head: &[u8]) -> bool {
    pickle(head).is_some()
        && head
            .get(16..)
            .is_some_and(|j| j.starts_with(b"{\"files\":"))
}

pub(crate) fn walk(
    src: &mut dyn ReadSeek,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let total = src.seek(SeekFrom::End(0))?;
    src.seek(SeekFrom::Start(0))?;
    let mut head = [0u8; 16];
    src.read_exact(&mut head)
        .map_err(|_| anyhow::anyhow!("asar: truncated header"))?;
    let (header_size, json_len) =
        pickle(&head).ok_or_else(|| anyhow::anyhow!("asar: bad pickle header"))?;
    if json_len > MAX_JSON {
        anyhow::bail!("asar: JSON header of {json_len} bytes is too large");
    }
    let mut json = Vec::new();
    (&mut *src).take(json_len).read_to_end(&mut json)?;
    if (json.len() as u64) < json_len {
        anyhow::bail!("asar: truncated JSON header");
    }
    let root: Value =
        serde_json::from_slice(&json).map_err(|e| anyhow::anyhow!("asar: JSON header: {e}"))?;
    drop(json);
    let files = root
        .get("files")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("asar: no \"files\" in header"))?;
    let base = 8 + header_size;
    let mut stack: Vec<(&Map<String, Value>, String, usize)> = vec![(files, String::new(), 0)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        let mut subdirs = Vec::new();
        for (name, node) in dir {
            limits.check()?;
            let path = format!("{prefix}{name}");
            let Some(node) = node.as_object() else {
                anyhow::bail!("asar: {path}: not an object")
            };
            if let Some(children) = node.get("files") {
                let children = children
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("asar: {path}: bad \"files\""))?;
                if depth + 1 >= MAX_DEPTH {
                    anyhow::bail!("asar: directories nested deeper than {MAX_DEPTH}");
                }
                subdirs.push((children, format!("{path}/"), depth + 1));
                if v.entry(&Entry::dir(path))? == Step::Stop {
                    return Ok(());
                }
                continue;
            }
            if let Some(target) = node.get("link") {
                let e = Entry {
                    kind: EntryKind::Symlink,
                    link: Some(target.as_str().unwrap_or_default().to_string()),
                    ..Entry::file(path, 0)
                };
                if v.entry(&e)? == Step::Stop {
                    return Ok(());
                }
                continue;
            }
            let size = node
                .get("size")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow::anyhow!("asar: {path}: no size"))?;
            let unpacked = node
                .get("unpacked")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let executable = node
                .get("executable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let e = Entry {
                // Unpacked files are not in the archive: listed, never read.
                kind: if unpacked {
                    EntryKind::Other
                } else {
                    EntryKind::File
                },
                mode: executable.then_some(0o755),
                ..Entry::file(path, size)
            };
            let mut step = v.entry(&e)?;
            if step == Step::Read && !unpacked {
                let offset = node
                    .get("offset")
                    .and_then(|o| {
                        o.as_str()
                            .and_then(|s| s.parse::<u64>().ok())
                            .or_else(|| o.as_u64())
                    })
                    .ok_or_else(|| anyhow::anyhow!("asar: {}: no offset", e.path))?;
                let start = base
                    .checked_add(offset)
                    .filter(|s| s.checked_add(size).is_some_and(|end| end <= total));
                step = v.body(&e, &mut |w| {
                    let start = start.ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "asar: member body lies past the end of the archive",
                        )
                    })?;
                    src.seek(SeekFrom::Start(start))?;
                    io::copy(&mut (&mut *src).take(size), w)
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

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::sniff;
    use crate::{Detected, EntryKind, Kind, Limits, detect, list, read_member};

    /// An asar of the JSON `header` followed by `data`.
    fn build(header: &str, data: &[u8]) -> Vec<u8> {
        let json = header.as_bytes();
        let padded = json.len().div_ceil(4) * 4;
        let payload = 4 + padded;
        let mut out = Vec::new();
        for w in [4u32, payload as u32 + 4, payload as u32, json.len() as u32] {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out.extend_from_slice(json);
        out.resize(16 + padded, 0);
        out.extend_from_slice(data);
        out
    }

    fn sample() -> Vec<u8> {
        let header = r#"{"files":{"package.json":{"size":16,"offset":"0"},"lib":{"files":{"main.js":{"size":12,"offset":"16","executable":true},"native.node":{"size":4096,"offset":"0","unpacked":true}}},"current":{"link":"lib/main.js"}}}"#;
        build(header, b"{\"name\":\"demo\"}\nconsole.log()")
    }

    #[test]
    fn lists_and_reads() {
        let bytes = sample();
        assert!(sniff(&bytes));
        assert_eq!(
            detect(&bytes, "app.asar"),
            Some(Detected::Container(Kind::Asar))
        );
        let limits = Limits::default();
        let l = list(&mut Cursor::new(&bytes), Kind::Asar, 100, &limits).unwrap();
        // Sibling order follows the JSON map (sorted, or insertion order with `preserve_order`).
        let mut got: Vec<_> = l
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind, e.size, e.mode))
            .collect();
        got.sort_by_key(|g| g.0);
        assert_eq!(
            got,
            [
                ("current", EntryKind::Symlink, 0, None),
                ("lib", EntryKind::Dir, 0, None),
                ("lib/main.js", EntryKind::File, 12, Some(0o755)),
                ("lib/native.node", EntryKind::Other, 4096, None),
                ("package.json", EntryKind::File, 16, None),
            ]
        );
        let link = l.entries.iter().find(|e| e.path == "current").unwrap();
        assert_eq!(link.link.as_deref(), Some("lib/main.js"));
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Asar,
            "lib/main.js",
            100,
            &limits,
        )
        .unwrap();
        assert_eq!(m.bytes, b"console.log()"[..12]);
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Asar,
            "package.json",
            100,
            &limits,
        )
        .unwrap();
        assert_eq!(m.bytes, b"{\"name\":\"demo\"}\n"[..]);
        assert!(
            read_member(
                &mut Cursor::new(&bytes),
                Kind::Asar,
                "lib/native.node",
                100,
                &limits
            )
            .is_err()
        );
        assert!(
            read_member(
                &mut Cursor::new(&bytes),
                Kind::Asar,
                "current",
                100,
                &limits
            )
            .is_err()
        );
    }

    #[test]
    fn garbage_and_truncation_are_errors() {
        let limits = Limits::default();
        let bytes = sample();
        for cut in [3, 15, 40] {
            assert!(
                list(&mut Cursor::new(&bytes[..cut]), Kind::Asar, 10, &limits).is_err(),
                "cut {cut}"
            );
        }
        // Header intact, bodies cut: listing works, reading fails.
        let cut = &bytes[..bytes.len() - 5];
        assert!(list(&mut Cursor::new(cut), Kind::Asar, 10, &limits).is_ok());
        assert!(
            read_member(
                &mut Cursor::new(cut),
                Kind::Asar,
                "lib/main.js",
                100,
                &limits
            )
            .is_err()
        );
        let bad = build(r#"{"files":{"x":7}}"#, b"");
        assert!(list(&mut Cursor::new(&bad), Kind::Asar, 10, &limits).is_err());
        let deep = format!(
            "{{\"files\":{}{{}}{}}}",
            "{\"d\":{\"files\":".repeat(70),
            "}}".repeat(70)
        );
        assert!(list(&mut Cursor::new(build(&deep, b"")), Kind::Asar, 10, &limits).is_err());
        assert!(!sniff(b"\x04\0\0\0garbage garbage garbage"));
    }
}
