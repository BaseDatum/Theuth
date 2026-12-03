# Document conversion upgrade — lane contract (feat/doc-convert)

Goal: every entry point that reads a document (read_file, doc_read_attachment, artifact_read,
artifact search, notebook source_add, chat file attachments) reads Office/ODF/RTF/EPUB/PDF
AND email (.eml, .mbox, .msg) well, says clearly why when it cannot, and surfaces embedded images.

## Shared API — owned by lane A, `crates/tools/src/doc.rs` (+ new `crates/tools/src/email.rs`)

Keep the existing `format()`, `to_markdown()`, `convert()`, `Pending`, `Format` re-export working
(callers outside crates/tools keep compiling). Add:

```rust
pub const MAX_BYTES: usize = 32 * 1024 * 1024;   // was 25 MiB; now equals the 32 MiB attachment cap
pub const MAX_INLINE_MARKDOWN: usize = 64 * 1024; // chat-inline budget, used by lane B

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailKind { Eml, Mbox, Msg }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind { Doc(Format), Email(EmailKind) }

/// Content sniff first, then the path's extension as a fallback. Returns Some for every
/// convertible input, including encrypted OOXML/ODF (so the caller gets a clear error, not bytes).
pub fn detect(bytes: &[u8], path: Option<&std::path::Path>) -> Option<Kind>;

/// Every extension `detect` accepts by name (lowercase, no dot): docx doc xlsx xlsm xlsb xls pptx
/// pptm ppsx ppsm ppt pps pot odt ods odp rtf epub pdf eml mbox msg …
pub fn extensions() -> &'static [&'static str];

pub struct Image { pub name: String, pub mime: String, pub bytes: Vec<u8> }
pub struct Converted { pub markdown: String, pub images: Vec<Image> }

#[derive(Debug, thiserror::Error)]   // or a hand-written Display; message is user-facing
pub enum DocError {
    TooLarge { bytes: usize, max: usize },
    Encrypted,                 // "document is password-protected (encrypted); theuth cannot read it"
    NeedsOcr { pages: Vec<u32> },
    TimedOut,
    Unsupported(String),
    Failed(String),
}

/// Off-thread, MAX_BYTES and 30 s capped. Markdown contains a placeholder for every image:
/// `![<alt or name>](theuth-image:<index>)` where <index> is the position in `images`.
pub async fn convert_any(bytes: Vec<u8>, kind: Kind) -> Result<Converted, DocError>;

/// Convenience used by read_file & friends: converts, saves images under
/// `<cache_dir>/doc-images/<sha16>/<name>` and rewrites placeholders to those absolute paths,
/// so the model can `read_file` an image it wants to see. Returns markdown only.
pub async fn to_markdown_with_images(bytes: Vec<u8>, kind: Kind, cache_dir: &std::path::Path)
    -> Result<String, DocError>;
```

Email output shape (all three kinds): per message a `## <Subject>` heading, a header table
(From, To, Cc, Date, Message-ID when present), the body (`text/html` → markdown via the workspace's
`html-to-markdown-rs`, else `text/plain`), then `### Attachments` listing name · mime · size; each
attachment that `detect` recognizes is converted recursively (depth ≤ 3, total output cap
respected) under `#### <name>`; image attachments become `Image`s. `message/rfc822` parts recurse.
`.mbox` splits on `From ` lines, one `---`-separated section per message, capped at 500 messages
with a "N more messages not shown" line. `.msg` (Outlook OLE2/MAPI): parse with the existing `cfb`
dependency (subject, sender, recipients, date, body/HTML body, attachments) — if a field cannot be
recovered, show what can; never dump binary. Use `mail-parser` (already in Cargo.lock via calcard)
for .eml/.mbox.

## Ownership

- Lane A (`doc-tools`): `crates/tools/**` and `crates/tools/Cargo.toml`, workspace `Cargo.toml`
  dependency lines only. Also `tools::fs::text_of` / read_file: use `detect(bytes, Some(path))`
  so encrypted OOXML and email get converted or a clear error, never raw binary.
- Lane B (`doc-entry`): `crates/document/src/ingest/**`, `crates/agent/src/loop_.rs` (attachment
  functions only: ~12080–12471), `crates/agent/src/supervisor.rs` (`check_files` only),
  `crates/agent/src/rpc_attachments.rs`, `crates/agent/src/acp_child.rs` (attachment call only),
  `crates/artifact/src/{tools.rs,search.rs,kind.rs}`, `crates/web/src/fetch/mod.rs` (doc branch only).
- Nobody edits the other lane's files. Needs outside your files go in
  `docs/design/doc-convert-as-built-<lane>.md` for the integrator.

## Lane B behaviour

- source_add: preflight accepts `tools::doc::extensions()`; extract uses `detect` + `to_markdown_with_images`
  (or `convert_any`, dropping images with placeholders kept as alt text); `max_source_bytes` default = `tools::doc::MAX_BYTES`.
- Chat attachments: `.eml`/`.mbox`/`.msg` and every `detect`able file go through conversion. If markdown
  > MAX_INLINE_MARKDOWN: inline the first ~MAX_INLINE_MARKDOWN with a note
  `[converted document truncated: N of M bytes shown — read the rest with read_file("<path>", offset=…)]`.
  On conversion error: `the user attached: <path> (could not convert: <DocError>)`. Never a silent bare pointer.
- check_files / rpc_attachments: one size cap, `tools::doc::MAX_BYTES`, for documents.
- doc_read_attachment / artifact_read / artifact search: use `detect(bytes, Some(path))`; email is indexed
  in artifact search; DocError text is returned instead of binary metadata or raw bytes.

## Gates (each lane, crate-level only)
- Lane A: `cargo test -p tools doc email fs` (whole `-p tools` once at the end), `cargo clippy -p tools --no-deps -- -D warnings`.
- Lane B: `cargo check -p document -p artifact -p agent -p web --tests`, `cargo test -p document ingest`, `cargo test -p artifact`.
- Fixtures: tiny generated files under `crates/tools/tests/fixtures/doc/` (an .eml with html+plain+pdf
  attachment, an .mbox with 3 messages, an encrypted .docx made by test code or a small checked-in file, a .msg if one can be built or found under an OSS license; otherwise unit-test the CFB path on a synthesized container).
