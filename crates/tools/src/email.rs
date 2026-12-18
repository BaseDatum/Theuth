//! Email conversion (`.eml`, `.mbox`, `.msg`) to GitHub-Flavored Markdown
//! with extracted images and recursive attachment conversion.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use html_to_markdown_rs::{
    ConversionOptions, PreprocessingOptions, PreprocessingPreset, TierStrategy, convert,
};
use mail_parser::{AddressList, HeaderName, Headers, Message, MessageParser, MessageRef, PartKind};

use crate::doc::{Converted, DocError, EmailKind, Image, Kind};

/// Maximum recursion depth for nested `message/rfc822`, embedded `.msg`, and
/// convertible document attachments.
pub(crate) const MAX_DEPTH: usize = 3;

/// Maximum number of messages rendered from a single `.mbox` archive.
pub(crate) const MAX_MBOX_MESSAGES: usize = 500;

/// Total Markdown output cap across an email / mailbox and its attachments.
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of images extracted from one email / mailbox.
const MAX_IMAGES: usize = 100;

/// Maximum number of attachments processed per email message.
pub(crate) const MAX_ATTACHMENTS: usize = 200;

/// Cumulative byte budget across all CFB streams read while converting one `.msg`.
const MAX_CFB_TOTAL_BYTES: usize = crate::doc::MAX_BYTES;

/// Maximum bytes read from a single MAPI stream inside a `.msg` container.
const MAX_MAPI_STREAM_BYTES: u64 = crate::doc::MAX_BYTES as u64;

/// Windows FILETIME ticks (100 ns) between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

/// Content sniff for `.mbox` or `.eml` when no path extension is available.
/// Intentionally strict so plain text, markdown, and source files never match.
pub(crate) fn sniff_email_text(bytes: &[u8]) -> Option<EmailKind> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let sample_len = bytes.len().min(8192);
    let sample = &bytes[..sample_len];
    if sample.contains(&0) {
        return None;
    }
    let text = match std::str::from_utf8(sample) {
        Ok(s) => s,
        Err(e) if sample_len < bytes.len() && e.error_len().is_none() => {
            std::str::from_utf8(&sample[..e.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    let mut lines = text.lines();
    let first = lines.next()?;

    // `.mbox`: starts with `From <sender> <date>` followed by RFC 5322 headers.
    if let Some(rest) = first.strip_prefix("From ") {
        let mut parts = rest.split_whitespace();
        let sender = parts.next();
        let rest_tokens: Vec<&str> = parts.collect();
        let looks_like_mbox_from = sender.is_some_and(|s| !s.is_empty())
            && rest_tokens.len() >= 3
            && rest_tokens.iter().any(|t| t.contains(':'));
        if looks_like_mbox_from && looks_like_rfc5322_headers(lines) {
            return Some(EmailKind::Mbox);
        }
    }

    // `.eml`: begins with a strict RFC 5322 header block.
    if looks_like_rfc5322_headers(text.lines()) {
        return Some(EmailKind::Eml);
    }

    None
}

/// Checks whether `lines` starts with a strict RFC 5322 header block carrying
/// recognizable email headers (at least two standard email headers, including
/// a strong email-specific header like `From:` with `@`/`<`, `Message-ID:`,
/// `MIME-Version:`, `Received:`, `Return-Path:`, or `Delivered-To:`).
fn looks_like_rfc5322_headers<'a>(lines: impl Iterator<Item = &'a str>) -> bool {
    let mut saw_header = false;
    let mut core_count = 0usize;
    let mut strong = false;

    for raw in lines {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if !saw_header {
                return false;
            }
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return false;
        }
        saw_header = true;
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "from" => {
                core_count += 1;
                if value.contains('@') || value.contains('<') {
                    strong = true;
                }
            }
            "to" | "cc" | "date" | "subject" | "reply-to" | "content-type" => {
                core_count += 1;
            }
            "message-id" | "mime-version" | "received" | "return-path" | "delivered-to" => {
                core_count += 1;
                strong = true;
            }
            _ => {}
        }
    }

    saw_header && strong && core_count >= 2
}

/// Synchronous entry point for converting `.eml`, `.mbox`, or `.msg` bytes.
pub(crate) fn convert_email_sync(
    bytes: &[u8],
    kind: EmailKind,
    depth: usize,
) -> Result<Converted, DocError> {
    let mut ctx = EmailCtx::default();
    match kind {
        EmailKind::Eml => convert_eml_sync(bytes, depth, &mut ctx)?,
        EmailKind::Mbox => convert_mbox_sync(bytes, depth, &mut ctx)?,
        EmailKind::Msg => convert_msg_sync(bytes, depth, &mut ctx)?,
    }
    if !ctx.out.is_empty() && !ctx.out.ends_with('\n') {
        ctx.out.push('\n');
    }
    Ok(Converted {
        markdown: ctx.out,
        images: ctx.images,
    })
}

struct EmailCtx {
    out: String,
    images: Vec<Image>,
    truncated: bool,
    cfb_bytes_read: usize,
    cfb_byte_budget: usize,
    cfb_budget_exceeded: bool,
}

impl Default for EmailCtx {
    fn default() -> Self {
        Self {
            out: String::new(),
            images: Vec::new(),
            truncated: false,
            cfb_bytes_read: 0,
            cfb_byte_budget: MAX_CFB_TOTAL_BYTES,
            cfb_budget_exceeded: false,
        }
    }
}

impl EmailCtx {
    fn push_str(&mut self, s: &str) {
        if self.truncated {
            return;
        }
        if self.out.len().saturating_add(s.len()) > MAX_OUTPUT_BYTES {
            let remaining = MAX_OUTPUT_BYTES.saturating_sub(self.out.len());
            let at = floor_char_boundary(s, remaining);
            self.out.push_str(&s[..at]);
            self.out.push_str("\n\n*[output truncated at 4 MB]*\n");
            self.truncated = true;
        } else {
            self.out.push_str(s);
        }
    }

    fn add_image(&mut self, name: String, mime: String, bytes: Vec<u8>) -> Option<usize> {
        if self.images.len() >= MAX_IMAGES || bytes.is_empty() {
            return None;
        }
        let idx = self.images.len();
        self.images.push(Image { name, mime, bytes });
        Some(idx)
    }

    fn merge_child_converted(&mut self, child: Converted) {
        if self.truncated {
            return;
        }
        let base = self.images.len();
        let mut added = 0usize;
        for img in child.images {
            if self.images.len() < MAX_IMAGES {
                self.images.push(img);
                added += 1;
            }
        }
        let remapped = remap_image_placeholders(&child.markdown, base, added);
        self.push_str(&remapped);
    }
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Strip the trailing `![alt]` (or `[label]`) markdown link wrapper from `out`,
/// leaving only the plain alt/label text.
fn strip_trailing_markdown_link_wrapper(out: &mut String) {
    if !out.ends_with(']') {
        return;
    }
    let line_start = out.rfind('\n').map_or(0, |n| n + 1);
    let tail = &out[line_start..out.len() - 1];
    if let Some(rel) = tail.rfind("![") {
        let open = line_start + rel;
        let inner = &out[open + 2..out.len() - 1];
        if !inner.contains(']') {
            let alt = inner.to_owned();
            out.truncate(open);
            out.push_str(&alt);
            return;
        }
    }
    if let Some(rel) = tail.rfind('[') {
        let open = line_start + rel;
        let inner = &out[open + 1..out.len() - 1];
        if !inner.contains(']') {
            let label = inner.to_owned();
            out.truncate(open);
            out.push_str(&label);
        }
    }
}

/// Rewrite every `(theuth-image:<k>)` placeholder in `md` in a single pass:
/// - `k < count` -> `(theuth-image:<offset + k>)`
/// - `k >= count` -> neutralized to plain alt text with no image link so it can
///   never resolve to an unrelated parent image.
fn remap_image_placeholders(md: &str, offset: usize, count: usize) -> String {
    const PREFIX: &str = "(theuth-image:";
    if !md.contains(PREFIX) {
        return md.to_owned();
    }
    let mut out = String::with_capacity(md.len() + 16);
    let mut rest = md;
    while let Some(pos) = rest.find(PREFIX) {
        out.push_str(&rest[..pos]);
        let after_prefix = &rest[pos + PREFIX.len()..];
        if let Some(close) = after_prefix.find(')') {
            let digits = &after_prefix[..close];
            if !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && let Ok(idx) = digits.parse::<usize>()
            {
                if idx < count {
                    let _ = write!(out, "(theuth-image:{})", offset + idx);
                } else {
                    strip_trailing_markdown_link_wrapper(&mut out);
                }
                rest = &after_prefix[close + 1..];
                continue;
            }
        }
        out.push_str(PREFIX);
        rest = after_prefix;
    }
    out.push_str(rest);
    out
}

fn header_block(raw: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\n' {
            if raw.get(i + 1) == Some(&b'\n') {
                return &raw[..i];
            }
            if raw.get(i + 1) == Some(&b'\r') && raw.get(i + 2) == Some(&b'\n') {
                return &raw[..i];
            }
        }
        i += 1;
    }
    raw
}

fn has_binary_control_bytes(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .any(|&b| b == 0 || b == 0x7F || (b < 0x20 && !matches!(b, b'\t' | b'\r' | b'\n' | 0x0C)))
}

fn looks_like_binary_text(s: &str) -> bool {
    if s.contains('\0') {
        return true;
    }
    let mut total = 0usize;
    let mut ctrl = 0usize;
    let mut replacement = 0usize;
    for ch in s.chars() {
        total += 1;
        if ch == '\u{FFFD}' {
            replacement += 1;
        } else if ch == '\x7F' || (ch < '\x20' && !matches!(ch, '\t' | '\r' | '\n' | '\x0C')) {
            ctrl += 1;
        }
    }
    if total == 0 {
        return false;
    }
    let bad = ctrl + replacement;
    if ctrl >= 8 || (ctrl >= 2 && ctrl * 10 >= total) {
        return true;
    }
    if bad >= 3 && bad * 5 >= total {
        return true;
    }
    total < 10 && bad >= 2
}

fn parse_valid_rfc5322<'a>(parser: &MessageParser, raw: &'a [u8]) -> Result<Message<'a>, DocError> {
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Err(DocError::Failed("empty email message".into()));
    }
    if raw.contains(&0) {
        return Err(DocError::Failed(
            "invalid email message: payload contains NUL bytes (binary data)".into(),
        ));
    }
    if has_binary_control_bytes(header_block(raw)) {
        return Err(DocError::Failed(
            "invalid email message: header block contains binary data".into(),
        ));
    }
    let msg = parser
        .parse(raw)
        .ok_or_else(|| DocError::Failed("could not parse RFC 5322 email message".into()))?;
    if msg.headers().is_empty() {
        return Err(DocError::Failed(
            "invalid email message: no RFC 5322 headers found".into(),
        ));
    }
    for part in msg.html_body() {
        if matches!(part.kind(), PartKind::Html)
            && let Some(h) = part.text()
            && looks_like_binary_text(&h)
        {
            return Err(DocError::Failed(
                "invalid email message: HTML body appears to be binary data".into(),
            ));
        }
    }
    for part in msg.text_body() {
        if matches!(part.kind(), PartKind::Text)
            && let Some(t) = part.text()
            && looks_like_binary_text(&t)
        {
            return Err(DocError::Failed(
                "invalid email message: text body appears to be binary data".into(),
            ));
        }
    }
    Ok(msg)
}

fn convert_eml_sync(bytes: &[u8], depth: usize, ctx: &mut EmailCtx) -> Result<(), DocError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(DocError::Failed("empty .eml message".into()));
    }
    let msg = parse_valid_rfc5322(&MessageParser::default(), bytes)?;
    render_rfc5322_message(msg.root(), depth, ctx);
    Ok(())
}

fn convert_mbox_sync(bytes: &[u8], depth: usize, ctx: &mut EmailCtx) -> Result<(), DocError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(DocError::Failed("empty .mbox archive".into()));
    }
    let parser = MessageParser::default();
    let iter = mail_parser::mailbox::mbox::MessageIterator::new(Cursor::new(bytes));
    let mut total = 0usize;
    let mut shown = 0usize;
    let mut skipped_by_cap = 0usize;

    for raw in iter {
        let raw = match raw {
            Ok(m) => m,
            Err(e) => {
                if total == 0 {
                    return Err(DocError::Failed(format!("failed to read .mbox: {e}")));
                }
                break;
            }
        };
        total += 1;
        if shown >= MAX_MBOX_MESSAGES || ctx.truncated {
            skipped_by_cap += 1;
            continue;
        }
        if shown > 0 {
            ctx.push_str("\n\n---\n\n");
        }
        if let Ok(msg) = parse_valid_rfc5322(&parser, raw.contents()) {
            render_rfc5322_message(msg.root(), depth, ctx);
        } else {
            ctx.push_str("## (Unparseable Message)\n");
        }
        shown += 1;
    }

    if total == 0 {
        // Fallback: some `.mbox` files omit the leading `From ` separator and hold one RFC 5322 message.
        if let Ok(msg) = parse_valid_rfc5322(&parser, bytes) {
            render_rfc5322_message(msg.root(), depth, ctx);
            return Ok(());
        }
        return Err(DocError::Failed(
            "no valid messages found in .mbox archive".into(),
        ));
    }

    if skipped_by_cap > 0 {
        let noun = if skipped_by_cap == 1 {
            "message"
        } else {
            "messages"
        };
        let note = format!("\n\n---\n\n*{skipped_by_cap} more {noun} not shown*\n");
        // Always append the count note even if the output cap was hit.
        ctx.out.push_str(&note);
    }

    Ok(())
}

/// Each message of an `.mbox` as `(subject, markdown)` in mailbox order, for `grep`'s per-message
/// locations. [`DocError::TimedOut`] once `deadline` passes; an unparseable message yields an empty body.
pub(crate) fn mbox_messages(
    bytes: &[u8],
    deadline: std::time::Instant,
) -> Result<Vec<(String, String)>, DocError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let parser = MessageParser::default();
    let mut out = Vec::new();
    for raw in mail_parser::mailbox::mbox::MessageIterator::new(Cursor::new(bytes)) {
        let raw = match raw {
            Ok(m) => m,
            Err(e) if out.is_empty() => {
                return Err(DocError::Failed(format!("failed to read .mbox: {e}")));
            }
            Err(_) => break,
        };
        if std::time::Instant::now() >= deadline {
            return Err(DocError::TimedOut);
        }
        let mut ctx = EmailCtx::default();
        let subject = match parse_valid_rfc5322(&parser, raw.contents()) {
            Ok(msg) => {
                render_rfc5322_message(msg.root(), 0, &mut ctx);
                clean_inline(msg.subject().unwrap_or_default())
            }
            Err(_) => String::new(),
        };
        out.push((subject, ctx.out));
    }
    if out.is_empty() {
        // Like `convert_mbox_sync`: a mailbox without `From ` separators holding one message.
        let msg = parse_valid_rfc5322(&parser, bytes)?;
        let mut ctx = EmailCtx::default();
        render_rfc5322_message(msg.root(), 0, &mut ctx);
        out.push((clean_inline(msg.subject().unwrap_or_default()), ctx.out));
    }
    Ok(out)
}

struct MessageHeaders {
    subject: String,
    from: Option<String>,
    to: Option<String>,
    cc: Option<String>,
    bcc: Option<String>,
    date: Option<String>,
    message_id: Option<String>,
}

fn render_header_block(headers: &MessageHeaders, ctx: &mut EmailCtx) {
    let subject = clean_inline(&headers.subject);
    let subject = if subject.is_empty() {
        "(No Subject)"
    } else {
        subject.as_str()
    };
    ctx.push_str(&format!("## {subject}\n"));

    let mut rows: Vec<(&str, String)> = Vec::new();
    if let Some(v) = headers
        .from
        .as_deref()
        .map(clean_cell)
        .filter(|s| !s.is_empty())
    {
        rows.push(("From", v));
    }
    if let Some(v) = headers
        .to
        .as_deref()
        .map(clean_cell)
        .filter(|s| !s.is_empty())
    {
        rows.push(("To", v));
    }
    if let Some(v) = headers
        .cc
        .as_deref()
        .map(clean_cell)
        .filter(|s| !s.is_empty())
    {
        rows.push(("Cc", v));
    }
    if let Some(v) = headers
        .bcc
        .as_deref()
        .map(clean_cell)
        .filter(|s| !s.is_empty())
    {
        rows.push(("Bcc", v));
    }
    if let Some(v) = headers
        .date
        .as_deref()
        .map(clean_cell)
        .filter(|s| !s.is_empty())
    {
        rows.push(("Date", v));
    }
    if let Some(v) = headers
        .message_id
        .as_deref()
        .map(clean_cell)
        .filter(|s| !s.is_empty())
    {
        rows.push(("Message-ID", v));
    }

    if !rows.is_empty() {
        ctx.push_str("\n| Field | Value |\n| --- | --- |\n");
        for (k, v) in rows {
            ctx.push_str(&format!("| {k} | {v} |\n"));
        }
    }
}

enum AttachmentPayload<'a> {
    Bytes(&'a [u8]),
    OwnedBytes(Vec<u8>),
    /// Image bytes were already moved into [`EmailCtx::images`] (or dropped at the cap).
    ImageOnly,
    NestedRfc822(MessageRef<'a>),
    EmbeddedMsgStorage(PathBuf),
}

impl AttachmentPayload<'_> {
    fn byte_len(&self) -> Option<usize> {
        match self {
            AttachmentPayload::Bytes(b) => Some(b.len()),
            AttachmentPayload::OwnedBytes(b) => Some(b.len()),
            AttachmentPayload::ImageOnly => None,
            AttachmentPayload::NestedRfc822(m) => Some(m.raw().len()),
            AttachmentPayload::EmbeddedMsgStorage(_) => None,
        }
    }

    fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            AttachmentPayload::Bytes(b) => Some(b),
            AttachmentPayload::OwnedBytes(b) => Some(b.as_slice()),
            AttachmentPayload::ImageOnly | AttachmentPayload::EmbeddedMsgStorage(_) => None,
            AttachmentPayload::NestedRfc822(m) => Some(m.raw()),
        }
    }
}

struct PreparedAttachment<'a> {
    name: String,
    mime: String,
    size: Option<usize>,
    image_index: Option<usize>,
    payload: AttachmentPayload<'a>,
}

fn render_rfc5322_message(msg: MessageRef<'_>, depth: usize, ctx: &mut EmailCtx) {
    let headers = MessageHeaders {
        subject: msg.subject().unwrap_or_default().to_owned(),
        from: msg.from().and_then(format_address),
        to: msg.to().and_then(format_address),
        cc: msg.cc().and_then(format_address),
        bcc: msg.bcc().and_then(format_address),
        date: msg
            .date()
            .map(|d| d.to_rfc3339())
            .or_else(|| raw_date(msg.headers())),
        message_id: msg
            .message_id()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| format!("<{}>", id.trim_matches(|c| c == '<' || c == '>'))),
    };
    render_header_block(&headers, ctx);

    // Pre-scan attachments so inline `cid:` images can be mapped before HTML conversion.
    let mut cid_map: HashMap<String, usize> = HashMap::new();
    let mut attachments: Vec<PreparedAttachment<'_>> = Vec::new();
    let mut skipped_attachments = 0usize;

    for (i, part) in msg.attachments().enumerate() {
        if i >= MAX_ATTACHMENTS {
            skipped_attachments += 1;
            continue;
        }
        let content_id = part
            .content_id()
            .map(|c| {
                c.trim()
                    .trim_matches(|ch| ch == '<' || ch == '>')
                    .to_owned()
            })
            .filter(|s| !s.is_empty());

        let is_nested_msg = part.is_message() || part.is_content_type("message", "rfc822");
        let raw_bytes = part.decoded();

        let mut mime = part
            .content_type()
            .map(|ct| match ct.subtype() {
                Some(sub) => format!(
                    "{}/{}",
                    ct.ctype().to_ascii_lowercase(),
                    sub.to_ascii_lowercase()
                ),
                None => ct.ctype().to_ascii_lowercase(),
            })
            .unwrap_or_default();

        let raw_name = part
            .attachment_name()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if mime.is_empty() || mime == "application/octet-stream" {
            if is_nested_msg {
                mime = "message/rfc822".to_owned();
            } else if let Some(img_fmt) = crate::images::sniff(&raw_bytes) {
                mime = img_fmt.to_mime_type().to_owned();
            } else if let Some(name) = raw_name
                && let Some(guess) = mime_guess::from_path(name).first_raw()
            {
                mime = guess.to_owned();
            } else if mime.is_empty() {
                mime = "application/octet-stream".to_owned();
            }
        }

        let name = raw_name
            .map(str::to_owned)
            .or_else(|| content_id.clone())
            .unwrap_or_else(|| default_attachment_name(i + 1, &mime, is_nested_msg));

        let is_image = !is_nested_msg
            && !raw_bytes.is_empty()
            && (mime.starts_with("image/") || crate::images::sniff(&raw_bytes).is_some());

        let image_index = if is_image {
            let idx = ctx.add_image(name.clone(), mime.clone(), raw_bytes.to_vec());
            if let (Some(idx), Some(cid)) = (idx, content_id.as_ref()) {
                cid_map.insert(cid.to_ascii_lowercase(), idx);
            }
            idx
        } else {
            None
        };

        let payload = match (part.kind(), raw_bytes) {
            (PartKind::Message(nested), _) => AttachmentPayload::NestedRfc822(nested),
            (_, Cow::Borrowed(b)) => AttachmentPayload::Bytes(b),
            (_, Cow::Owned(b)) => AttachmentPayload::OwnedBytes(b),
        };
        let size = payload.byte_len();

        attachments.push(PreparedAttachment {
            name,
            mime,
            size,
            image_index,
            payload,
        });
    }

    // Body: prefer HTML -> Markdown, fallback to text/plain.
    let html_parts: Vec<Cow<'_, str>> = msg
        .html_body()
        .filter_map(|p| match p.kind() {
            PartKind::Html => p.text().filter(|h| !h.trim().is_empty()),
            _ => None,
        })
        .collect();
    let plain_parts: Vec<Cow<'_, str>> = msg
        .text_body()
        .filter_map(|p| match p.kind() {
            PartKind::Text => p.text().filter(|t| !t.trim().is_empty()),
            _ => None,
        })
        .collect();

    let rendered_body = render_email_body(
        (!html_parts.is_empty()).then(|| html_parts.join("\n\n")),
        (!plain_parts.is_empty()).then(|| plain_parts.join("\n\n")),
        &cid_map,
    );

    if !rendered_body.is_empty() {
        ctx.push_str("\n");
        ctx.push_str(&rendered_body);
        if !rendered_body.ends_with('\n') {
            ctx.push_str("\n");
        }
    }

    render_attachments_section(
        &attachments,
        skipped_attachments,
        &rendered_body,
        depth,
        ctx,
        None,
    );
}

fn render_email_body(
    html: Option<String>,
    plain: Option<String>,
    cid_map: &HashMap<String, usize>,
) -> String {
    if let Some(html) = html
        && !looks_like_binary_text(&html)
    {
        let rewritten = rewrite_cid_urls(&html, cid_map);
        let md = html_to_markdown(&rewritten);
        let trimmed = md.trim();
        if !trimmed.is_empty() && !looks_like_binary_text(trimmed) {
            return trimmed.to_owned();
        }
    }
    plain
        .filter(|p| !looks_like_binary_text(p))
        .map(|p| p.replace("\r\n", "\n").trim().to_owned())
        .unwrap_or_default()
}

/// Convert email HTML to GitHub-Flavored Markdown via `html-to-markdown-rs` (also EPUB chapters for `grep`).
pub(crate) fn html_to_markdown(html: &str) -> String {
    let options = ConversionOptions {
        extract_metadata: false,
        skip_images: false,
        exclude_selectors: vec![
            "script".to_owned(),
            "style".to_owned(),
            "noscript".to_owned(),
            "head".to_owned(),
        ],
        preprocessing: PreprocessingOptions {
            enabled: false,
            preset: PreprocessingPreset::Minimal,
            remove_navigation: false,
            remove_forms: false,
        },
        tier_strategy: TierStrategy::Tier2,
        ..ConversionOptions::default()
    };
    match convert(html, options) {
        Ok(result) => result.content.unwrap_or_default(),
        Err(e) => {
            tracing::debug!(error = %e, "email html conversion failed");
            String::new()
        }
    }
}

/// Replace `cid:<id>` URLs in HTML with `theuth-image:<index>` (case-insensitive).
fn rewrite_cid_urls(html: &str, cid_map: &HashMap<String, usize>) -> String {
    if cid_map.is_empty() {
        return html.to_owned();
    }
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find("cid:") {
        let start = cursor + rel;
        let id_start = start + 4;
        // Content-ID ends at quote, whitespace, angle bracket, or HTML attr delimiter.
        let id_end = lower[id_start..]
            .find(['"', '\'', ' ', '\t', '\r', '\n', '>', '<', ')'])
            .map_or(html.len(), |off| id_start + off);
        let cid_candidate = &lower[id_start..id_end];
        if let Some(&idx) = cid_map.get(cid_candidate) {
            out.push_str(&html[cursor..start]);
            let _ = write!(out, "theuth-image:{idx}");
            cursor = id_end;
        } else {
            out.push_str(&html[cursor..id_start]);
            cursor = id_start;
        }
    }
    out.push_str(&html[cursor..]);
    out
}

fn render_attachments_section(
    attachments: &[PreparedAttachment<'_>],
    skipped_attachments: usize,
    rendered_body: &str,
    depth: usize,
    ctx: &mut EmailCtx,
    mut msg_cfb: Option<&mut cfb::CompoundFile<Cursor<&[u8]>>>,
) {
    if (attachments.is_empty() && skipped_attachments == 0) || ctx.truncated {
        return;
    }

    ctx.push_str("\n### Attachments\n\n");
    for att in attachments {
        let size_str = match att.size {
            Some(n) => format_size(n),
            None => "embedded".to_owned(),
        };
        ctx.push_str(&format!(
            "- {} · {} · {}\n",
            clean_inline(&att.name),
            clean_inline(&att.mime),
            size_str
        ));
    }
    if skipped_attachments > 0 {
        let noun = if skipped_attachments == 1 {
            "attachment"
        } else {
            "attachments"
        };
        ctx.push_str(&format!("\n*{skipped_attachments} {noun} not shown*\n"));
    }

    for att in attachments {
        if ctx.truncated {
            break;
        }
        if let Some(idx) = att.image_index {
            let needle = format!("(theuth-image:{idx})");
            if !rendered_body.contains(&needle) {
                let alt = escape_alt(&att.name);
                ctx.push_str(&format!("\n![{alt}](theuth-image:{idx})\n"));
            }
            continue;
        }

        match &att.payload {
            AttachmentPayload::ImageOnly => {}
            AttachmentPayload::NestedRfc822(nested) => {
                ctx.push_str(&format!("\n#### {}\n\n", clean_inline(&att.name)));
                if depth < MAX_DEPTH {
                    if nested.headers().is_empty() || nested.raw().contains(&0) {
                        ctx.push_str("*(nested message unparseable)*\n");
                    } else {
                        render_rfc5322_message(*nested, depth + 1, ctx);
                    }
                } else {
                    ctx.push_str("*(nested message omitted: maximum recursion depth reached)*\n");
                }
            }
            AttachmentPayload::EmbeddedMsgStorage(storage_path) => {
                ctx.push_str(&format!("\n#### {}\n\n", clean_inline(&att.name)));
                if depth < MAX_DEPTH {
                    if let Some(cfb) = msg_cfb.as_deref_mut() {
                        if let Err(e) = render_msg_storage(cfb, storage_path, depth + 1, ctx) {
                            ctx.push_str(&format!("*(could not convert: {e})*\n"));
                        }
                    } else {
                        ctx.push_str("*(could not read embedded message)*\n");
                    }
                } else {
                    ctx.push_str("*(nested message omitted: maximum recursion depth reached)*\n");
                }
            }
            AttachmentPayload::Bytes(_) | AttachmentPayload::OwnedBytes(_) => {
                let Some(data) = att.payload.as_bytes() else {
                    continue;
                };
                if data.is_empty() {
                    continue;
                }
                let sub_kind = if att.mime.eq_ignore_ascii_case("message/rfc822") {
                    Some(Kind::Email(EmailKind::Eml))
                } else {
                    crate::doc::detect(data, Some(Path::new(&att.name)))
                };
                if let Some(sub_kind) = sub_kind {
                    ctx.push_str(&format!("\n#### {}\n\n", clean_inline(&att.name)));
                    if depth < MAX_DEPTH {
                        match crate::doc::convert_sync_with_depth(data, sub_kind, depth + 1) {
                            Ok(converted) => {
                                ctx.merge_child_converted(converted);
                                if !ctx.out.ends_with('\n') {
                                    ctx.push_str("\n");
                                }
                            }
                            Err(e) => {
                                ctx.push_str(&format!("*(could not convert: {e})*\n"));
                            }
                        }
                    } else {
                        ctx.push_str("*(attachment omitted: maximum recursion depth reached)*\n");
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Outlook `.msg` (OLE2 / MAPI)
// ---------------------------------------------------------------------------

fn convert_msg_sync(bytes: &[u8], depth: usize, ctx: &mut EmailCtx) -> Result<(), DocError> {
    let mut cfb = cfb::CompoundFile::open(Cursor::new(bytes))
        .map_err(|e| DocError::Failed(format!("invalid Outlook .msg container: {e}")))?;
    render_msg_storage(&mut cfb, Path::new("/"), depth, ctx)
}

#[derive(Clone)]
struct CfbChild {
    upper: String,
    path: PathBuf,
    is_stream: bool,
    is_storage: bool,
}

fn list_cfb_children(
    cfb: &cfb::CompoundFile<Cursor<&[u8]>>,
    storage: &Path,
) -> Result<Vec<CfbChild>, DocError> {
    let entries = cfb
        .read_storage(storage)
        .map_err(|e| DocError::Failed(format!("cannot read .msg storage: {e}")))?;
    Ok(entries
        .map(|e| {
            let upper = e.name().to_ascii_uppercase();
            CfbChild {
                upper,
                path: e.path().to_path_buf(),
                is_stream: e.is_stream(),
                is_storage: e.is_storage(),
            }
        })
        .collect())
}

fn read_cfb_stream(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    path: &Path,
    ctx: &mut EmailCtx,
) -> Option<Vec<u8>> {
    let remaining = ctx.cfb_byte_budget.saturating_sub(ctx.cfb_bytes_read);
    if remaining == 0 {
        ctx.cfb_budget_exceeded = true;
        return None;
    }
    let stream = cfb.open_stream(path).ok()?;
    let declared = stream.len();
    let cap = (remaining as u64).min(MAX_MAPI_STREAM_BYTES);
    if declared > cap {
        ctx.cfb_budget_exceeded = true;
        return None;
    }
    let mut buf = Vec::with_capacity(usize::try_from(declared).unwrap_or(0).min(remaining));
    stream
        .take(cap.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if (buf.len() as u64) > cap {
        ctx.cfb_budget_exceeded = true;
        ctx.cfb_bytes_read = ctx.cfb_byte_budget;
        return None;
    }
    ctx.cfb_bytes_read = ctx.cfb_bytes_read.saturating_add(buf.len());
    Some(buf)
}

fn read_mapi_string(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    children: &[CfbChild],
    prop_hex: &str,
    ctx: &mut EmailCtx,
) -> Option<String> {
    let unicode_name = format!("__SUBSTG1.0_{prop_hex}001F");
    if let Some(child) = children
        .iter()
        .find(|c| c.is_stream && c.upper == unicode_name)
        && let Some(bytes) = read_cfb_stream(cfb, &child.path, ctx)
    {
        let s = decode_utf16le(&bytes);
        if !s.is_empty() {
            return Some(s);
        }
    }
    let ansi_name = format!("__SUBSTG1.0_{prop_hex}001E");
    if let Some(child) = children
        .iter()
        .find(|c| c.is_stream && c.upper == ansi_name)
        && let Some(bytes) = read_cfb_stream(cfb, &child.path, ctx)
    {
        let s = decode_ansi(&bytes);
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn read_mapi_binary(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    children: &[CfbChild],
    prop_hex: &str,
    ctx: &mut EmailCtx,
) -> Option<Vec<u8>> {
    let bin_name = format!("__SUBSTG1.0_{prop_hex}0102");
    let child = children
        .iter()
        .find(|c| c.is_stream && c.upper == bin_name)?;
    read_cfb_stream(cfb, &child.path, ctx)
}

fn read_mapi_html(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    children: &[CfbChild],
    ctx: &mut EmailCtx,
) -> Option<String> {
    if let Some(bytes) = read_mapi_binary(cfb, children, "1013", ctx) {
        let s = decode_html_bytes(&bytes);
        if !s.trim().is_empty() {
            return Some(s);
        }
    }
    read_mapi_string(cfb, children, "1013", ctx).filter(|s| !s.trim().is_empty())
}

fn render_msg_storage(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    storage: &Path,
    depth: usize,
    ctx: &mut EmailCtx,
) -> Result<(), DocError> {
    if depth > MAX_DEPTH {
        ctx.push_str("*(nested message omitted: maximum recursion depth reached)*\n");
        return Ok(());
    }

    let children = list_cfb_children(cfb, storage)?;
    let has_mapi = children
        .iter()
        .any(|c| c.upper == "__PROPERTIES_VERSION1.0" || c.upper.starts_with("__SUBSTG1.0_"));
    if !has_mapi {
        return Err(DocError::Failed(
            "not a valid Outlook .msg file (no MAPI property streams found)".into(),
        ));
    }

    let mut subject = read_mapi_string(cfb, &children, "0037", ctx)
        .or_else(|| read_mapi_string(cfb, &children, "0E1D", ctx));
    let sender_name = read_mapi_string(cfb, &children, "0C1A", ctx)
        .or_else(|| read_mapi_string(cfb, &children, "0042", ctx));
    let sender_email = ["5D01", "5D02", "0C1F", "0065"]
        .into_iter()
        .filter_map(|tag| read_mapi_string(cfb, &children, tag, ctx))
        .fold(None::<String>, |best, cand| match best {
            Some(ref b) if b.contains('@') => best,
            _ if cand.contains('@') => Some(cand),
            Some(_) => best,
            None => Some(cand),
        });
    let mut from = format_sender(sender_name.as_deref(), sender_email.as_deref());
    let mut to = read_mapi_string(cfb, &children, "0E04", ctx);
    let mut cc = read_mapi_string(cfb, &children, "0E03", ctx);
    let mut bcc = read_mapi_string(cfb, &children, "0E02", ctx);
    let mut message_id = read_mapi_string(cfb, &children, "1035", ctx);
    let mut date: Option<String> = None;

    // Fallback To/Cc/Bcc from `__recip_version1.0_#XXXXXXXX` sub-storages if display strings absent.
    if to.is_none() || cc.is_none() || bcc.is_none() {
        let (recip_to, recip_cc, recip_bcc) = extract_msg_recipients(cfb, &children, ctx);
        if to.is_none() && !recip_to.is_empty() {
            to = Some(recip_to.join(", "));
        }
        if cc.is_none() && !recip_cc.is_empty() {
            cc = Some(recip_cc.join(", "));
        }
        if bcc.is_none() && !recip_bcc.is_empty() {
            bcc = Some(recip_bcc.join(", "));
        }
    }

    // Parse PR_TRANSPORT_MESSAGE_HEADERS (`007D`) for Date, Message-ID, and any missing fields.
    if let Some(transport_headers) = read_mapi_string(cfb, &children, "007D", ctx)
        && let Some(parsed) = MessageParser::default().parse(transport_headers.as_bytes())
    {
        if date.is_none() {
            date = parsed
                .date()
                .map(|d| d.to_rfc3339())
                .or_else(|| raw_date(parsed.headers()));
        }
        if message_id.is_none() {
            message_id = parsed
                .message_id()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|id| format!("<{}>", id.trim_matches(|c| c == '<' || c == '>')));
        }
        if from.is_none() {
            from = parsed.from().and_then(format_address);
        }
        if to.is_none() {
            to = parsed.to().and_then(format_address);
        }
        if cc.is_none() {
            cc = parsed.cc().and_then(format_address);
        }
        if bcc.is_none() {
            bcc = parsed.bcc().and_then(format_address);
        }
        if subject.is_none() {
            subject = parsed
                .subject()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
    }

    // Date fallback from `__properties_version1.0` FILETIME (PR_CLIENT_SUBMIT_TIME 0x0039 /
    // PR_MESSAGE_DELIVERY_TIME 0x0E06).
    if date.is_none() {
        let is_root = storage == Path::new("/");
        date = extract_msg_filetime(cfb, &children, is_root, ctx);
    }

    let headers = MessageHeaders {
        subject: subject.unwrap_or_default(),
        from,
        to,
        cc,
        bcc,
        date,
        message_id: message_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty()),
    };
    render_header_block(&headers, ctx);

    // Collect attachments before HTML rendering so `cid:` inline images resolve.
    let mut attach_storages: Vec<CfbChild> = children
        .iter()
        .filter(|c| c.is_storage && c.upper.starts_with("__ATTACH_VERSION1.0_#"))
        .cloned()
        .collect();
    attach_storages.sort_by(|a, b| a.upper.cmp(&b.upper));

    let mut skipped_attachments = attach_storages.len().saturating_sub(MAX_ATTACHMENTS);
    let mut cid_map: HashMap<String, usize> = HashMap::new();
    let mut attachments: Vec<PreparedAttachment<'static>> = Vec::new();

    for (i, att_dir) in attach_storages.iter().take(MAX_ATTACHMENTS).enumerate() {
        let Ok(att_children) = list_cfb_children(cfb, &att_dir.path) else {
            continue;
        };
        let raw_name = read_mapi_string(cfb, &att_children, "3707", ctx)
            .or_else(|| read_mapi_string(cfb, &att_children, "3704", ctx))
            .or_else(|| read_mapi_string(cfb, &att_children, "3001", ctx));
        let content_id = read_mapi_string(cfb, &att_children, "3712", ctx)
            .map(|s| s.trim().trim_matches(|c| c == '<' || c == '>').to_owned())
            .filter(|s| !s.is_empty());

        // Check for embedded `.msg` sub-storage (`__substg1.0_3701000D`).
        if let Some(embedded_storage) = att_children
            .iter()
            .find(|c| c.is_storage && c.upper == "__SUBSTG1.0_3701000D")
        {
            let name = raw_name.unwrap_or_else(|| format!("embedded-message-{}.msg", i + 1));
            attachments.push(PreparedAttachment {
                name,
                mime: "application/vnd.ms-outlook".to_owned(),
                size: None,
                image_index: None,
                payload: AttachmentPayload::EmbeddedMsgStorage(embedded_storage.path.clone()),
            });
            continue;
        }

        let has_binary_stream = att_children
            .iter()
            .any(|c| c.is_stream && c.upper == "__SUBSTG1.0_37010102");
        let Some(data) = read_mapi_binary(cfb, &att_children, "3701", ctx) else {
            if has_binary_stream && ctx.cfb_budget_exceeded {
                skipped_attachments += 1;
            }
            continue;
        };
        let mut mime = read_mapi_string(cfb, &att_children, "370E", ctx)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();

        if mime.is_empty() || mime == "application/octet-stream" {
            if let Some(img_fmt) = crate::images::sniff(&data) {
                mime = img_fmt.to_mime_type().to_owned();
            } else if let Some(ref n) = raw_name
                && let Some(guess) = mime_guess::from_path(n).first_raw()
            {
                mime = guess.to_owned();
            } else if mime.is_empty() {
                mime = "application/octet-stream".to_owned();
            }
        }

        let name = raw_name
            .or_else(|| content_id.clone())
            .unwrap_or_else(|| default_attachment_name(i + 1, &mime, false));

        let is_image = !data.is_empty()
            && (mime.starts_with("image/") || crate::images::sniff(&data).is_some());

        let size = Some(data.len());
        let (image_index, payload) = if is_image {
            let idx = ctx.add_image(name.clone(), mime.clone(), data);
            if let (Some(idx), Some(cid)) = (idx, content_id.as_ref()) {
                cid_map.insert(cid.to_ascii_lowercase(), idx);
            }
            (idx, AttachmentPayload::ImageOnly)
        } else {
            (None, AttachmentPayload::OwnedBytes(data))
        };

        attachments.push(PreparedAttachment {
            name,
            mime,
            size,
            image_index,
            payload,
        });
    }

    let html = read_mapi_html(cfb, &children, ctx);
    let plain = read_mapi_string(cfb, &children, "1000", ctx);
    let rendered_body = render_email_body(html, plain, &cid_map);

    if !rendered_body.is_empty() {
        ctx.push_str("\n");
        ctx.push_str(&rendered_body);
        if !rendered_body.ends_with('\n') {
            ctx.push_str("\n");
        }
    }

    render_attachments_section(
        &attachments,
        skipped_attachments,
        &rendered_body,
        depth,
        ctx,
        Some(cfb),
    );
    Ok(())
}

fn extract_msg_recipients(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    children: &[CfbChild],
    ctx: &mut EmailCtx,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut recips: Vec<CfbChild> = children
        .iter()
        .filter(|c| c.is_storage && c.upper.starts_with("__RECIP_VERSION1.0_#"))
        .cloned()
        .collect();
    recips.sort_by(|a, b| a.upper.cmp(&b.upper));

    let mut to = Vec::new();
    let mut cc = Vec::new();
    let mut bcc = Vec::new();
    for recip in recips {
        let Ok(rc) = list_cfb_children(cfb, &recip.path) else {
            continue;
        };
        let display = read_mapi_string(cfb, &rc, "3001", ctx);
        let email = read_mapi_string(cfb, &rc, "39FE", ctx)
            .or_else(|| read_mapi_string(cfb, &rc, "3003", ctx));
        let Some(formatted) = format_sender(display.as_deref(), email.as_deref()) else {
            continue;
        };
        let rtype = extract_recip_type(cfb, &rc, ctx).unwrap_or(1) & 0x0FFF;
        match rtype {
            2 => cc.push(formatted),
            3 => bcc.push(formatted),
            _ => to.push(formatted),
        }
    }
    (to, cc, bcc)
}

fn extract_recip_type(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    children: &[CfbChild],
    ctx: &mut EmailCtx,
) -> Option<u32> {
    let prop_child = children
        .iter()
        .find(|c| c.is_stream && c.upper == "__PROPERTIES_VERSION1.0")?;
    let bytes = read_cfb_stream(cfb, &prop_child.path, ctx)?;
    // Recipient storage `__properties_version1.0` has an 8-byte header.
    let body = bytes.get(8..)?;
    for chunk in body.as_chunks::<16>().0 {
        let ptype = u16::from_le_bytes([chunk[0], chunk[1]]);
        let pid = u16::from_le_bytes([chunk[2], chunk[3]]);
        if ptype == 0x0003 && pid == 0x0C15 {
            return Some(u32::from_le_bytes([
                chunk[8], chunk[9], chunk[10], chunk[11],
            ]));
        }
    }
    None
}

fn extract_msg_filetime(
    cfb: &mut cfb::CompoundFile<Cursor<&[u8]>>,
    children: &[CfbChild],
    is_root: bool,
    ctx: &mut EmailCtx,
) -> Option<String> {
    let prop_child = children
        .iter()
        .find(|c| c.is_stream && c.upper == "__PROPERTIES_VERSION1.0")?;
    let bytes = read_cfb_stream(cfb, &prop_child.path, ctx)?;
    let header_len = if is_root { 32 } else { 24 };
    let body = bytes.get(header_len..)?;
    let mut submit_time: Option<u64> = None;
    let mut delivery_time: Option<u64> = None;
    for chunk in body.as_chunks::<16>().0 {
        let ptype = u16::from_le_bytes([chunk[0], chunk[1]]);
        let pid = u16::from_le_bytes([chunk[2], chunk[3]]);
        if ptype == 0x0040 {
            let val = u64::from_le_bytes([
                chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14],
                chunk[15],
            ]);
            if pid == 0x0039 {
                submit_time = Some(val);
            } else if pid == 0x0E06 {
                delivery_time = Some(val);
            }
        }
    }
    let ticks = submit_time.or(delivery_time)?;
    filetime_to_rfc3339(ticks)
}

fn filetime_to_rfc3339(ticks: u64) -> Option<String> {
    if ticks < FILETIME_UNIX_EPOCH_TICKS {
        return None;
    }
    let unix_ticks = ticks - FILETIME_UNIX_EPOCH_TICKS;
    let secs = i64::try_from(unix_ticks / 10_000_000).ok()?;
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)?;
    Some(dt.to_rfc3339())
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_end_matches('\0')
        .to_owned()
}

fn decode_ansi(bytes: &[u8]) -> String {
    let (s, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
    s.trim_end_matches('\0').to_owned()
}

fn decode_html_bytes(bytes: &[u8]) -> String {
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(trimmed) {
        Ok(s) => s.trim_end_matches('\0').to_owned(),
        Err(_) => decode_ansi(trimmed),
    }
}

fn format_sender(name: Option<&str>, email: Option<&str>) -> Option<String> {
    let name = name.map(str::trim).filter(|s| !s.is_empty());
    let email = email.map(str::trim).filter(|s| !s.is_empty());
    match (name, email) {
        (Some(n), Some(e)) if n.eq_ignore_ascii_case(e) => Some(e.to_owned()),
        (Some(n), Some(e)) => Some(format!("{n} <{e}>")),
        (Some(n), None) => Some(n.to_owned()),
        (None, Some(e)) => Some(e.to_owned()),
        (None, None) => None,
    }
}

fn format_address(addr: AddressList<'_>) -> Option<String> {
    let parts: Vec<String> = addr
        .mailboxes()
        .filter_map(|a| format_sender(a.name(), a.address()))
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// The `Date:` field as written, for a value that does not parse as a date.
fn raw_date(headers: Headers<'_>) -> Option<String> {
    let raw = headers.get(HeaderName::Date)?.raw_value();
    Some(String::from_utf8_lossy(raw).trim().to_owned()).filter(|s| !s.is_empty())
}

fn default_attachment_name(index: usize, mime: &str, is_nested_msg: bool) -> String {
    if is_nested_msg {
        return format!("message-{index}.eml");
    }
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        _ => mime_guess::get_mime_extensions_str(mime)
            .and_then(|exts| exts.first().copied())
            .unwrap_or("bin"),
    };
    let stem = if mime.starts_with("image/") {
        "image"
    } else {
        "attachment"
    };
    format!("{stem}-{index}.{ext}")
}

fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn clean_inline(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_owned()
}

fn clean_cell(s: &str) -> String {
    clean_inline(s).replace('|', "\\|")
}

fn escape_alt(s: &str) -> String {
    clean_inline(s).replace(['[', ']'], "")
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn utf16le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn msg_cumulative_cfb_byte_budget_caps_stream_reads() {
        let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        ole.create_stream("__substg1.0_0037001F")
            .unwrap()
            .write_all(&utf16le("Budget Test"))
            .unwrap();
        ole.create_stream("__substg1.0_1000001F")
            .unwrap()
            .write_all(&utf16le("Body text"))
            .unwrap();
        for i in 0..10u32 {
            let dir = format!("__attach_version1.0_#{i:08X}");
            ole.create_storage(&dir).unwrap();
            ole.create_stream(format!("/{dir}/__substg1.0_3707001F"))
                .unwrap()
                .write_all(&utf16le(&format!("file-{i}.bin")))
                .unwrap();
            ole.create_stream(format!("/{dir}/__substg1.0_37010102"))
                .unwrap()
                .write_all(&vec![b'Z'; 1024])
                .unwrap();
        }
        let msg_bytes = ole.into_inner().into_inner();

        let mut ctx = EmailCtx {
            cfb_byte_budget: 4096,
            ..EmailCtx::default()
        };
        assert_eq!(EmailCtx::default().cfb_byte_budget, crate::doc::MAX_BYTES);
        convert_msg_sync(&msg_bytes, 0, &mut ctx).unwrap();
        assert!(
            ctx.cfb_bytes_read <= 4096,
            "read {} bytes",
            ctx.cfb_bytes_read
        );
        assert!(ctx.cfb_budget_exceeded, "expected budget exceeded flag");
        assert!(ctx.out.contains("attachments not shown"), "{}", ctx.out);
    }

    #[test]
    fn merge_child_converted_neutralizes_placeholders_at_max_images_saturation() {
        fn dummy_img(i: usize) -> Image {
            Image {
                name: format!("img-{i}.png"),
                mime: "image/png".to_owned(),
                bytes: vec![1, 2, 3],
            }
        }

        // Case 1: Parent is partially capped (MAX_IMAGES - 1 already present), child has 2 images.
        let mut partial = EmailCtx::default();
        for i in 0..(MAX_IMAGES - 1) {
            partial.images.push(dummy_img(i));
        }
        partial.merge_child_converted(Converted {
            markdown: "First ![Child Zero](theuth-image:0) and ![Child One](theuth-image:1).\n"
                .to_owned(),
            images: vec![dummy_img(1000), dummy_img(1001)],
        });
        assert_eq!(partial.images.len(), MAX_IMAGES);
        assert!(
            partial
                .out
                .contains(&format!("![Child Zero](theuth-image:{})", MAX_IMAGES - 1)),
            "{}",
            partial.out
        );
        assert!(
            partial.out.contains("and Child One."),
            "dropped child image should become plain alt text: {}",
            partial.out
        );
        assert!(
            !partial.out.contains("(theuth-image:0)") && !partial.out.contains("(theuth-image:1)"),
            "no un-remapped child placeholders may remain: {}",
            partial.out
        );

        // Case 2: Parent is completely saturated (MAX_IMAGES already present, added == 0).
        let mut full = EmailCtx::default();
        for i in 0..MAX_IMAGES {
            full.images.push(dummy_img(i));
        }
        full.merge_child_converted(Converted {
            markdown: "See ![Chart A](theuth-image:0) and ![Chart B](theuth-image:1)!\n".to_owned(),
            images: vec![dummy_img(2000), dummy_img(2001)],
        });
        assert_eq!(full.images.len(), MAX_IMAGES);
        assert_eq!(full.out, "See Chart A and Chart B!\n");
        assert!(!full.out.contains("theuth-image:"), "{}", full.out);
    }

    #[test]
    fn sniff_email_text_handles_multibyte_char_straddling_8192() {
        let mut eml =
            b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: UTF-8 Test\r\n\r\n"
                .to_vec();
        // Pad so a 4-byte emoji starts at byte 8190 (straddling the 8192-byte window).
        while eml.len() < 8190 {
            eml.push(b'a');
        }
        eml.extend_from_slice("🎉 trailing text\n".as_bytes());
        assert_eq!(sniff_email_text(&eml), Some(EmailKind::Eml));

        // Genuinely invalid UTF-8 inside the sample must still be rejected.
        let mut bad = eml.clone();
        bad[100] = 0xFF;
        assert_eq!(sniff_email_text(&bad), None);

        // Truncated invalid UTF-8 at EOF (< 8192 bytes) must still be rejected.
        let mut short_trunc = b"From: alice@example.com\r\nSubject: Short\r\n\r\n".to_vec();
        short_trunc.extend_from_slice(&[0xF0, 0x9F]); // incomplete 4-byte char at EOF
        assert_eq!(sniff_email_text(&short_trunc), None);
    }

    #[test]
    fn mbox_singular_one_more_message_and_msg_recipient_bcc_separate() {
        // 1. 501-message mbox produces singular "*1 more message not shown*".
        let mut mbox = String::new();
        for i in 1..=501 {
            let _ = write!(
                mbox,
                "From u{i}@example.com Mon Jan 12 08:00:00 2026\nFrom: u{i}@example.com\nSubject: S{i}\n\nB{i}\n\n"
            );
        }
        let conv = convert_email_sync(mbox.as_bytes(), EmailKind::Mbox, 0).unwrap();
        assert!(
            conv.markdown.contains("*1 more message not shown*"),
            "{}",
            &conv.markdown[conv.markdown.len().saturating_sub(200)..]
        );

        // 2. `.msg` recipients: 1=>To, 2=>Cc, 3=>Bcc labelled separately.
        let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        ole.create_stream("__substg1.0_0037001F")
            .unwrap()
            .write_all(&utf16le("Recip Split"))
            .unwrap();
        ole.create_stream("__substg1.0_1000001F")
            .unwrap()
            .write_all(&utf16le("Hello"))
            .unwrap();

        let recips: [(u32, &str, &str, u32); 3] = [
            (0, "Alice To", "alice@example.com", 1),
            (1, "Bob Cc", "bob@example.com", 2),
            (2, "Carol Bcc", "carol@example.com", 3),
        ];
        for (idx, name, email, rtype) in recips {
            let dir = format!("__recip_version1.0_#{idx:08X}");
            ole.create_storage(&dir).unwrap();
            ole.create_stream(format!("/{dir}/__substg1.0_3001001F"))
                .unwrap()
                .write_all(&utf16le(name))
                .unwrap();
            ole.create_stream(format!("/{dir}/__substg1.0_39FE001F"))
                .unwrap()
                .write_all(&utf16le(email))
                .unwrap();
            let mut props = vec![0u8; 8];
            props.extend_from_slice(&0x0003u16.to_le_bytes()); // PtypInteger32
            props.extend_from_slice(&0x0C15u16.to_le_bytes()); // PR_RECIPIENT_TYPE
            props.extend_from_slice(&0u32.to_le_bytes());
            props.extend_from_slice(&rtype.to_le_bytes());
            props.extend_from_slice(&0u32.to_le_bytes());
            ole.create_stream(format!("/{dir}/__properties_version1.0"))
                .unwrap()
                .write_all(&props)
                .unwrap();
        }
        let msg_bytes = ole.into_inner().into_inner();
        let msg_conv = convert_email_sync(&msg_bytes, EmailKind::Msg, 0).unwrap();
        assert!(
            msg_conv
                .markdown
                .contains("| To | Alice To <alice@example.com> |"),
            "{}",
            msg_conv.markdown
        );
        assert!(
            msg_conv
                .markdown
                .contains("| Cc | Bob Cc <bob@example.com> |"),
            "{}",
            msg_conv.markdown
        );
        assert!(
            msg_conv
                .markdown
                .contains("| Bcc | Carol Bcc <carol@example.com> |"),
            "{}",
            msg_conv.markdown
        );
        assert!(
            !msg_conv
                .markdown
                .contains("| To | Alice To <alice@example.com>, Carol"),
            "Bcc must not be folded into To: {}",
            msg_conv.markdown
        );
    }
}
