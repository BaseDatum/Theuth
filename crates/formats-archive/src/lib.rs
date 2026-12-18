//! Archives and compressed streams as one file format (`archive`), over the shared `archives` readers: inspect
//! lists a container (totals, top-level folders, package manifest, nested archives, encrypted members) or sizes a
//! single compressed stream and sniffs what it wraps; query lists members with prefix/pattern paging, reads one
//! member or the decompressed stream. Read-only and bounded: every read honours `Ctx::deadline` and byte caps,
//! nested archives are reported but never opened, encrypted members are reported but never guessed at, and member
//! paths are display data (a member read is written to `Ctx::out_dir` under a sanitised base name only).

mod ops;

use std::path::Path;

use archives::Detected;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Registry};
use serde_json::{Value, json};

static INFO: FormatInfo = FormatInfo {
    id: "archive",
    name: "Archive or compressed stream (zip/jar/apk/whl, tar.*, 7z, rar, cab, deb, rpm, cpio, xar/pkg, iso, asar, gz/bz2/xz/zst)",
    family: "archive",
    extensions: archives::EXTENSIONS,
    used_for: "List what is inside an archive or package without extracting it (sizes, folders, manifest, nested archives, encrypted members), read one member, or decompress a .gz/.xz/.zst stream",
    ops: &[Op::Inspect, Op::Query],
    convert_to: &[],
};

/// The `archive` format.
pub struct Archive;

/// Register the `archive` format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Archive));
}

/// Sniff score for a magic container match.
const SCORE_CONTAINER: u8 = 90;
/// Sniff score for a container whose extension is not an archive's (`book.xlsx`, `part.3mf`, `w.npz`): a zip/ar-based
/// format that knows the extension (office, mesh, ML, ...) wins over the generic member view.
const SCORE_CONTAINER_FOREIGN_EXT: u8 = 45;
/// Sniff score for a single compressed stream.
const SCORE_STREAM: u8 = 70;
/// Sniff score for a stream whose name carries an inner extension (`model.step.gz`, `data.csv.gz`): a format that
/// claims the compressed file by its own magic (≥ 86) wins over the archive view.
const SCORE_STREAM_NAMED: u8 = 55;

/// What `path` (with its first bytes `head`) is, re-reading the longer head [`archives::detect_path`] wants when
/// `head` alone is not enough (the ISO 9660 descriptor sits at 32 KiB, past the 8 KiB sniff head).
fn detect(path: &Path, head: &[u8]) -> Option<Detected> {
    archives::detect(head, &path.to_string_lossy()).or_else(|| {
        (head.len() >= formats::SNIFF_BYTES)
            .then(|| archives::detect_path(path).ok().flatten())
            .flatten()
    })
}

/// `a.csv.gz` → true; `a.gz`, `a.tar.gz` → false.
fn has_inner_ext(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once('.'))
        .is_some_and(|(stem, ext)| {
            !stem.is_empty() && !ext.is_empty() && !ext.eq_ignore_ascii_case("tar")
        })
}

fn schema(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

impl Format for Archive {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        match detect(path, head) {
            Some(Detected::Container(_)) => {
                let ext = formats::ext_of(path);
                if ext.is_empty() || archives::EXTENSIONS.contains(&ext.as_str()) {
                    SCORE_CONTAINER
                } else {
                    SCORE_CONTAINER_FOREIGN_EXT
                }
            }
            Some(Detected::Stream(_)) if has_inner_ext(path) => SCORE_STREAM_NAMED,
            Some(Detected::Stream(_)) => SCORE_STREAM,
            None => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
                "description": "No arguments. Containers: format, totals (entries, files, dirs, unpacked and stored bytes, ratio), encrypted and nested-archive counts, package manifest (path + first 4 KiB of text), package metadata, top-level folders with entry counts and sizes, and the first max_rows entries. Single compressed streams (.gz/.bz2/.xz/.zst/.lzma/.Z): codec, compressed and unpacked size, inner type and a text preview."
            }),
            Op::Query => schema(
                json!({
                    "op": {"type": "string", "enum": ["list", "member", "stream"], "default": "list",
                           "description": "list: members of a container, filtered by `prefix` and/or `pattern`, paged by `offset`/`limit`. member: the bytes of one member (`member` required): text when UTF-8, else a hex head; the bytes read are also saved as a file output you can open with other tools. stream: the decompressed content of a single-stream file (.gz/.bz2/.xz/.zst/.lzma/.Z), same shape as member."},
                    "prefix": {"type": "string", "description": "list: only members whose path starts with this (leading \"./\" and \"/\" ignored), e.g. \"META-INF/\" or \"usr/lib/\"."},
                    "pattern": {"type": "string", "description": "list: glob over member paths, `*` = any run of characters, `?` = one character, case-sensitive. Without a '/' it matches the base name (\"*.class\" finds nested classes); with a '/' it matches the whole path (\"lib/*/*.so\")."},
                    "offset": {"type": "integer", "minimum": 0, "default": 0, "description": "list: skip this many matching members (use `next_offset` from the previous page)."},
                    "limit": {"type": "integer", "minimum": 1, "description": "list: at most this many members per page (default and ceiling: the tool's max_rows, usually 500)."},
                    "member": {"type": "string", "description": "member: the member path exactly as `list` shows it (leading \"./\" and \"/\" ignored). Directories, links and encrypted members are refused."},
                    "max_bytes": {"type": "integer", "minimum": 1, "maximum": ops::MAX_READ, "default": ops::DEFAULT_READ,
                                  "description": "member / stream: read at most this many bytes (ceiling 8 MiB); `truncated` says whether there was more."}
                }),
                &[],
            ),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        ops::inspect(ctx, path)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        ops::query(ctx, path, args)
    }
}

#[cfg(test)]
mod tests;
