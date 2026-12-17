//! Pure helpers of the IMAP backend: mailbox-name encoding, message ids, search strings,
//! special-use roles, BODYSTRUCTURE and MIME (mail-parser) to the contract types.

use std::collections::HashMap;

use async_imap::imap_proto::BodyStructure;
use async_imap::types::NameAttribute;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use mail_parser::{MessageParser, MimeHeaders, PartType};

use crate::backend::{Address, AttachmentMeta, MailError, MailResult, Message, Summary};

// ---------------------------------------------------------------------------------------------
// Modified UTF-7 (RFC 3501 §5.1.3) mailbox names.

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

/// Decode an IMAP mailbox name; malformed input is returned unchanged.
pub(crate) fn utf7_decode(s: &str) -> String {
    fn inner(s: &str) -> Option<String> {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(amp) = rest.find('&') {
            out.push_str(&rest[..amp]);
            let after = &rest[amp + 1..];
            let end = after.find('-')?;
            let run = &after[..end];
            if run.is_empty() {
                out.push('&');
            } else {
                let mut bits: u32 = 0;
                let mut nbits = 0;
                let mut units = Vec::new();
                for b in run.bytes() {
                    let v = B64.iter().position(|&c| c == b)? as u32;
                    bits = (bits << 6) | v;
                    nbits += 6;
                    if nbits >= 16 {
                        nbits -= 16;
                        units.push(((bits >> nbits) & 0xffff) as u16);
                    }
                }
                out.push_str(&String::from_utf16(&units).ok()?);
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Some(out)
    }
    inner(s).unwrap_or_else(|| s.to_owned())
}

// ---------------------------------------------------------------------------------------------
// Message ids: `<mailbox path>:<uidvalidity>:<uid>`.

/// A message's place on the server.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MsgRef {
    pub mailbox: String,
    pub uidvalidity: u32,
    pub uid: u32,
}

pub(crate) fn format_id(mailbox: &str, uidvalidity: u32, uid: u32) -> String {
    format!("{mailbox}:{uidvalidity}:{uid}")
}

pub(crate) fn parse_id(id: &str) -> MailResult<MsgRef> {
    let bad = || {
        MailError::NotFound(format!(
            "`{id}` is not a message id of this IMAP account (expected <mailbox>:<uidvalidity>:<uid>)"
        ))
    };
    let mut it = id.trim().rsplitn(3, ':');
    let uid = it.next().and_then(|u| u.parse().ok()).ok_or_else(bad)?;
    let uidvalidity = it.next().and_then(|u| u.parse().ok()).ok_or_else(bad)?;
    let mailbox = it.next().filter(|m| !m.is_empty()).ok_or_else(bad)?;
    Ok(MsgRef {
        mailbox: mailbox.to_owned(),
        uidvalidity,
        uid,
    })
}

/// `1,3:5,9` from UIDs (any order, duplicates fine).
pub(crate) fn uid_set(uids: &[u32]) -> String {
    let mut v = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut out = String::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end + 1 {
            i += 1;
            end = v[i];
        }
        if !out.is_empty() {
            out.push(',');
        }
        if start == end {
            out.push_str(&start.to_string());
        } else {
            out.push_str(&format!("{start}:{end}"));
        }
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------------------------
// SEARCH arguments.

/// An IMAP string for a SEARCH key: quoted when ASCII, a non-synchronising literal for UTF-8
/// when the server takes `LITERAL+`, else quoted UTF-8 (fine for UTF8=ACCEPT servers, Gmail).
/// The second value says whether the command needs `CHARSET UTF-8`.
pub(crate) fn search_string(s: &str, literal_plus: bool) -> (String, bool) {
    let s: String = s.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    if s.is_ascii() {
        return (quote(&s), false);
    }
    if literal_plus {
        return (format!("{{{}+}}\r\n{s}", s.len()), true);
    }
    (quote(&s), true)
}

pub(crate) fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        if c != '\r' && c != '\n' {
            out.push(c);
        }
    }
    out.push('"');
    out
}

/// `17-Dec-2026` (SEARCH SINCE/BEFORE date).
pub(crate) fn imap_date(d: NaiveDate) -> String {
    d.format("%d-%b-%Y").to_string()
}

// ---------------------------------------------------------------------------------------------
// Special-use roles.

/// RFC 6154 role from LIST attributes.
pub(crate) fn role_from_attrs(attrs: &[NameAttribute<'_>]) -> Option<&'static str> {
    attrs.iter().find_map(|a| match a {
        NameAttribute::All => Some("all"),
        NameAttribute::Archive => Some("archive"),
        NameAttribute::Drafts => Some("drafts"),
        NameAttribute::Flagged => Some("flagged"),
        NameAttribute::Junk => Some("junk"),
        NameAttribute::Sent => Some("sent"),
        NameAttribute::Trash => Some("trash"),
        NameAttribute::Extension(e) => match e.to_ascii_lowercase().as_str() {
            "\\spam" => Some("junk"),
            "\\allmail" => Some("all"),
            "\\starred" => Some("flagged"),
            _ => None,
        },
        _ => None,
    })
}

/// Role guessed from a folder's last name segment, for servers without SPECIAL-USE.
pub(crate) fn role_from_name(name: &str) -> Option<&'static str> {
    match name.trim().to_lowercase().as_str() {
        "sent" | "sent items" | "sent messages" | "sent mail" | "gesendet" | "envoyés" => {
            Some("sent")
        }
        "drafts" | "draft" | "entwürfe" | "brouillons" => Some("drafts"),
        "trash" | "deleted items" | "deleted messages" | "bin" | "papierkorb" | "corbeille" => {
            Some("trash")
        }
        "junk" | "spam" | "junk e-mail" | "junk email" | "junk mail" | "bulk mail" => Some("junk"),
        "archive" | "archives" | "archiv" => Some("archive"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// BODYSTRUCTURE.

/// Whether a BODYSTRUCTURE has a real (non-inline) attachment.
pub(crate) fn has_attachment(bs: &BodyStructure<'_>) -> bool {
    match bs {
        // multipart/related: the first part is the document, the rest are its resources
        // (inline images), attachments only when they say so.
        BodyStructure::Multipart { common, bodies, .. }
            if common.ty.subtype.eq_ignore_ascii_case("related") =>
        {
            bodies.first().is_some_and(has_attachment)
                || bodies.iter().skip(1).any(|b| match b {
                    BodyStructure::Multipart { .. } => has_attachment(b),
                    BodyStructure::Basic { common, .. }
                    | BodyStructure::Text { common, .. }
                    | BodyStructure::Message { common, .. } => common
                        .disposition
                        .as_ref()
                        .is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment")),
                })
        }
        BodyStructure::Multipart { bodies, .. } => bodies.iter().any(has_attachment),
        BodyStructure::Text { common, .. } => common
            .disposition
            .as_ref()
            .is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment")),
        BodyStructure::Basic { common, .. } | BodyStructure::Message { common, .. } => !common
            .disposition
            .as_ref()
            .is_some_and(|d| d.ty.eq_ignore_ascii_case("inline")),
    }
}

// ---------------------------------------------------------------------------------------------
// MIME.

fn addresses(a: Option<&mail_parser::Address<'_>>) -> Vec<Address> {
    let Some(a) = a else { return Vec::new() };
    a.iter()
        .filter_map(|x| {
            let email = x.address()?.trim();
            (!email.is_empty()).then(|| Address {
                name: x
                    .name()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned),
                email: email.to_owned(),
            })
        })
        .collect()
}

fn ids(v: &mail_parser::HeaderValue<'_>) -> Vec<String> {
    let strip = |s: &str| {
        s.trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_owned()
    };
    match v {
        mail_parser::HeaderValue::Text(t) => vec![strip(t)],
        mail_parser::HeaderValue::TextList(l) => l.iter().map(|t| strip(t)).collect(),
        _ => Vec::new(),
    }
}

fn to_utc(d: &mail_parser::DateTime) -> Option<DateTime<Utc>> {
    Utc.timestamp_opt(d.to_timestamp(), 0).single()
}

fn truncate_chars(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match s.char_indices().nth(n) {
        Some((i, _)) => s[..i].to_owned(),
        None => s,
    }
}

/// Server-side facts about a fetched message.
pub(crate) struct Fetched<'a> {
    pub mailbox: &'a str,
    pub uidvalidity: u32,
    pub uid: u32,
    pub seen: bool,
    pub flagged: bool,
    pub internal_date: Option<DateTime<Utc>>,
    pub size: Option<u32>,
    pub has_attachment: Option<bool>,
    /// The message, or (for listings) its first bytes.
    pub raw: &'a [u8],
}

/// A [`Summary`] from a (possibly truncated) message.
pub(crate) fn summary(f: &Fetched<'_>) -> Summary {
    let parsed = MessageParser::default().parse(f.raw);
    let (from, to, subject, date, preview, mime_attach) = match &parsed {
        Some(m) => (
            addresses(m.from()),
            addresses(m.to()),
            m.subject().unwrap_or_default().to_owned(),
            m.date().and_then(to_utc),
            m.body_preview(256)
                .map(|p| truncate_chars(&p, 256))
                .unwrap_or_default(),
            m.attachments().any(|p| {
                !p.is_content_type("message", "delivery-status")
                    && !p.content_disposition().is_some_and(|d| d.is_inline())
            }),
        ),
        None => (
            Vec::new(),
            Vec::new(),
            String::new(),
            None,
            String::new(),
            false,
        ),
    };
    Summary {
        id: format_id(f.mailbox, f.uidvalidity, f.uid),
        thread_id: None,
        mailbox_ids: vec![f.mailbox.to_owned()],
        from,
        to,
        subject,
        received_at: f.internal_date.or(date).unwrap_or_else(Utc::now),
        preview,
        seen: f.seen,
        flagged: f.flagged,
        has_attachment: f.has_attachment.unwrap_or(mime_attach),
        size: f.size.map_or(f.raw.len() as u64, u64::from),
    }
}

/// IMAP section numbers (`1`, `2.1`, ...) of mail-parser part ids.
pub(crate) fn sections(m: &mail_parser::Message<'_>) -> HashMap<u32, String> {
    fn walk(m: &mail_parser::Message<'_>, id: u32, sec: String, out: &mut HashMap<u32, String>) {
        if let Some(PartType::Multipart(children)) = m.parts.get(id as usize).map(|p| &p.body) {
            for (i, c) in children.iter().enumerate() {
                walk(m, *c, format!("{sec}.{}", i + 1), out);
            }
        }
        out.insert(id, sec);
    }
    let mut out = HashMap::new();
    match m.parts.first().map(|p| &p.body) {
        Some(PartType::Multipart(children)) => {
            for (i, c) in children.iter().enumerate() {
                walk(m, *c, (i + 1).to_string(), &mut out);
            }
        }
        Some(_) => {
            out.insert(0, "1".to_owned());
        }
        None => {}
    }
    out
}

fn mime_of(p: &mail_parser::MessagePart<'_>) -> String {
    match p.content_type() {
        Some(ct) => match ct.subtype() {
            Some(sub) => format!("{}/{}", ct.ctype(), sub).to_ascii_lowercase(),
            None => ct.ctype().to_ascii_lowercase(),
        },
        None if p.is_message() => "message/rfc822".into(),
        None => "text/plain".into(),
    }
}

/// Headers worth showing besides the structured ones.
const EXTRA_HEADERS: &[&str] = &[
    "List-Id",
    "List-Unsubscribe",
    "List-Unsubscribe-Post",
    "Authentication-Results",
    "Auto-Submitted",
    "Precedence",
    "Return-Path",
];

/// A full [`Message`] from the complete RFC 5322 bytes.
pub(crate) fn message(f: &Fetched<'_>) -> MailResult<Message> {
    let m = MessageParser::default().parse(f.raw).ok_or_else(|| {
        MailError::Protocol("the server returned a message that is not MIME".into())
    })?;
    let mut summary = summary(f);
    let secs = sections(&m);
    let text: Vec<String> = m
        .text_body
        .iter()
        .filter_map(|id| match &m.parts.get(*id as usize)?.body {
            PartType::Text(t) => Some(t.to_string()),
            _ => None,
        })
        .collect();
    let html: Vec<String> = m
        .html_body
        .iter()
        .filter_map(|id| match &m.parts.get(*id as usize)?.body {
            PartType::Html(h) => Some(mail_parser::decoders::html::html_to_text(h)),
            _ => None,
        })
        .collect();
    let attachments: Vec<AttachmentMeta> = m
        .attachments
        .iter()
        .filter_map(|id| {
            let p = m.parts.get(*id as usize)?;
            Some(AttachmentMeta {
                part: secs.get(id).cloned().unwrap_or_else(|| id.to_string()),
                name: p.attachment_name().map(str::to_owned),
                mime: mime_of(p),
                size: p.contents().len() as u64,
                inline: p.content_disposition().is_some_and(|d| d.is_inline()),
            })
        })
        .collect();
    if f.has_attachment.is_none() {
        summary.has_attachment = attachments.iter().any(|a| !a.inline);
    }
    if summary.preview.is_empty() {
        summary.preview = m
            .body_preview(256)
            .map(|p| truncate_chars(&p, 256))
            .unwrap_or_default();
    }
    let headers = EXTRA_HEADERS
        .iter()
        .filter_map(|h| {
            let v = m.header_raw(*h)?;
            let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
            Some(((*h).to_owned(), v))
        })
        .collect();
    Ok(Message {
        summary,
        cc: addresses(m.cc()),
        bcc: addresses(m.bcc()),
        reply_to: addresses(m.reply_to()),
        message_id: m
            .message_id()
            .map(|i| vec![i.to_owned()])
            .unwrap_or_default(),
        in_reply_to: ids(m.in_reply_to()),
        references: ids(m.references()),
        sent_at: m.date().and_then(to_utc),
        headers,
        text: (!text.is_empty()).then(|| text.join("\n\n")),
        html_as_text: (text.is_empty() && !html.is_empty()).then(|| html.join("\n\n")),
        attachments,
    })
}

/// The decoded bytes of the part numbered `part` (IMAP section) in `raw`.
pub(crate) fn part_bytes(raw: &[u8], part: &str) -> MailResult<Vec<u8>> {
    let m = MessageParser::default().parse(raw).ok_or_else(|| {
        MailError::Protocol("the server returned a message that is not MIME".into())
    })?;
    let secs = sections(&m);
    let want = part.trim();
    secs.iter()
        .find(|(_, s)| s.as_str() == want)
        .and_then(|(id, _)| m.parts.get(*id as usize))
        .filter(|p| !p.is_multipart())
        .map(|p| p.contents().to_vec())
        .ok_or_else(|| MailError::NotFound(format!("attachment part `{part}`")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_modified_utf7() {
        for (wire, text) in [
            ("INBOX", "INBOX"),
            ("Entw&APw-rfe", "Entwürfe"),
            ("&ZeVnLIqe-", "日本語"),
            ("Tom &- Jerry", "Tom & Jerry"),
            ("[Gmail]/Gesendet", "[Gmail]/Gesendet"),
            ("&2D3eAA-", "😀"),
        ] {
            assert_eq!(utf7_decode(wire), text, "decode {wire}");
        }
        assert_eq!(utf7_decode("broken&abc"), "broken&abc");
    }

    #[test]
    fn ids_round_trip_with_colons_and_slashes() {
        let id = format_id("Archive/2026: Q1", 42, 7);
        assert_eq!(
            parse_id(&id).unwrap(),
            MsgRef {
                mailbox: "Archive/2026: Q1".into(),
                uidvalidity: 42,
                uid: 7
            }
        );
        assert!(parse_id("M1234").is_err());
        assert!(parse_id(":1:2").is_err());
        assert!(parse_id("INBOX:x:2").is_err());
    }

    #[test]
    fn uid_sets_compress_runs() {
        assert_eq!(uid_set(&[5, 1, 2, 3, 9, 3]), "1:3,5,9");
        assert_eq!(uid_set(&[7]), "7");
    }

    #[test]
    fn search_strings_quote_or_literal() {
        assert_eq!(
            search_string(r#"say "hi"\"#, false),
            (r#""say \"hi\"\\""#.to_owned(), false)
        );
        assert_eq!(
            search_string("grüße", true),
            ("{7+}\r\ngrüße".to_owned(), true)
        );
        assert_eq!(
            search_string("grüße", false),
            ("\"grüße\"".to_owned(), true)
        );
        assert_eq!(search_string("a\r\nb", false).0, "\"ab\"");
    }

    #[test]
    fn roles_from_names() {
        assert_eq!(role_from_name("Sent Items"), Some("sent"));
        assert_eq!(role_from_name("Deleted Messages"), Some("trash"));
        assert_eq!(role_from_name("Spam"), Some("junk"));
        assert_eq!(role_from_name("Junk Mail"), Some("junk"));
        assert_eq!(role_from_name("Projects"), None);
        assert_eq!(
            role_from_attrs(&[NameAttribute::NoInferiors, NameAttribute::Sent]),
            Some("sent")
        );
        assert_eq!(
            role_from_attrs(&[NameAttribute::Extension("\\Spam".into())]),
            Some("junk")
        );
    }

    const MIXED: &str = "From: Ada <ada@example.com>\r\n\
To: bob@example.com, \"Carol C\" <carol@example.com>\r\n\
Cc: dan@example.com\r\n\
Subject: =?utf-8?q?Gr=C3=BC=C3=9Fe?=\r\n\
Date: Tue, 15 Dec 2026 10:00:00 +0000\r\n\
Message-ID: <m1@example.com>\r\n\
In-Reply-To: <m0@example.com>\r\n\
References: <a@x> <m0@example.com>\r\n\
List-Unsubscribe: <mailto:unsub@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: multipart/alternative; boundary=\"b2\"\r\n\
\r\n\
--b2\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Hello Bob,\r\nsee attached.\r\n\
--b2\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>Hello <b>Bob</b>,</p><p>see attached.</p>\r\n\
--b2--\r\n\
--b1\r\n\
Content-Type: application/pdf; name=\"report.pdf\"\r\n\
Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b1--\r\n";

    fn fetched(raw: &[u8]) -> Fetched<'_> {
        Fetched {
            mailbox: "INBOX",
            uidvalidity: 9,
            uid: 3,
            seen: false,
            flagged: true,
            internal_date: None,
            size: Some(raw.len() as u32),
            has_attachment: None,
            raw,
        }
    }

    #[test]
    fn parses_a_multipart_message() {
        let m = message(&fetched(MIXED.as_bytes())).unwrap();
        assert_eq!(m.summary.id, "INBOX:9:3");
        assert_eq!(m.summary.subject, "Grüße");
        assert_eq!(
            m.summary.from,
            vec![Address {
                name: Some("Ada".into()),
                email: "ada@example.com".into()
            }]
        );
        assert_eq!(m.summary.to.len(), 2);
        assert_eq!(m.summary.to[1].name.as_deref(), Some("Carol C"));
        assert_eq!(m.cc, vec![Address::new("dan@example.com")]);
        assert!(m.summary.flagged && !m.summary.seen && m.summary.has_attachment);
        assert_eq!(
            m.summary.received_at.to_rfc3339(),
            "2026-12-15T10:00:00+00:00"
        );
        assert_eq!(m.message_id, vec!["m1@example.com"]);
        assert_eq!(m.in_reply_to, vec!["m0@example.com"]);
        assert_eq!(m.references, vec!["a@x", "m0@example.com"]);
        assert_eq!(
            m.text.as_deref().map(str::trim),
            Some("Hello Bob,\r\nsee attached.".trim())
        );
        assert_eq!(
            m.html_as_text, None,
            "only when there is no text/plain body"
        );
        let html_only =
            "From: x@y.z\r\nSubject: H\r\nContent-Type: text/html\r\n\r\n<p>Only <b>HTML</b></p>";
        let h = message(&fetched(html_only.as_bytes())).unwrap();
        assert_eq!(h.text, None);
        assert!(h.html_as_text.as_deref().unwrap().contains("Only HTML"));
        assert!(m.summary.preview.starts_with("Hello Bob, see attached."));
        assert_eq!(
            m.headers,
            vec![(
                "List-Unsubscribe".into(),
                "<mailto:unsub@example.com>".into()
            )]
        );
        assert_eq!(m.attachments.len(), 1);
        let a = &m.attachments[0];
        assert_eq!(
            (
                a.part.as_str(),
                a.name.as_deref(),
                a.mime.as_str(),
                a.inline
            ),
            ("2", Some("report.pdf"), "application/pdf", false)
        );
        assert_eq!(part_bytes(MIXED.as_bytes(), "2").unwrap(), b"%PDF-1.4\n");
        assert_eq!(
            part_bytes(MIXED.as_bytes(), "1.1").unwrap(),
            b"Hello Bob,\r\nsee attached."
        );
        assert!(matches!(
            part_bytes(MIXED.as_bytes(), "1"),
            Err(MailError::NotFound(_))
        ));
        assert!(matches!(
            part_bytes(MIXED.as_bytes(), "7"),
            Err(MailError::NotFound(_))
        ));
    }

    #[test]
    fn summary_of_a_truncated_single_part_message() {
        let raw =
            "From: x@y.z\r\nSubject: Hi\r\nContent-Type: text/plain\r\n\r\nBody text that was cut";
        let s = summary(&fetched(raw.as_bytes()));
        assert_eq!(s.subject, "Hi");
        assert_eq!(s.preview, "Body text that was cut");
        assert!(!s.has_attachment);
        let m = mail_parser::MessageParser::default()
            .parse(raw.as_bytes())
            .unwrap();
        assert_eq!(sections(&m).get(&0).map(String::as_str), Some("1"));
    }
}
