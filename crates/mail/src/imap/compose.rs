//! Outgoing mail: RFC 5322 bytes with mail-builder, submission over SMTP with lettre.

use std::net::Ipv4Addr;
use std::time::Duration;

use lettre::AsyncTransport as _;
use lettre::transport::smtp::AsyncSmtpTransport;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{CertificateStore, Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{Address as LettreAddress, Tokio1Executor};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address as BAddress;

use crate::backend::{Address, Draft, MailError, MailResult};
use crate::config::{SmtpConfig, TlsMode, is_loopback};

/// Largest total attachment size accepted (most providers stop at 25 MB).
const MAX_ATTACHMENTS: u64 = 25 * 1024 * 1024;

/// One composed message, in the two forms it travels in.
pub(crate) struct Composed {
    /// `Message-ID` without angle brackets.
    pub message_id: String,
    /// What SMTP transmits: no `Bcc:` header.
    pub wire: Vec<u8>,
    /// What Sent/Drafts keep: with `Bcc:`.
    pub stored: Vec<u8>,
}

fn baddr(a: &Address) -> BAddress<'static> {
    BAddress::new_address(
        a.name.clone().filter(|n| !n.trim().is_empty()),
        a.email.clone(),
    )
}

fn blist(v: &[Address]) -> BAddress<'static> {
    BAddress::new_list(v.iter().map(baddr).collect())
}

/// Build the message `from` sends. Attachments are read from disk here.
pub(crate) async fn compose(from: &Address, draft: &Draft) -> MailResult<Composed> {
    let domain = from.email.rsplit_once('@').map_or("localhost", |(_, d)| d);
    let message_id = format!("{}@{domain}", uuid::Uuid::new_v4().simple());
    let mut files = Vec::with_capacity(draft.attachments.len());
    let mut total = 0u64;
    for path in &draft.attachments {
        if !path.is_absolute() {
            return Err(MailError::Config(format!(
                "attachment `{}` must be an absolute path",
                path.display()
            )));
        }
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| MailError::Config(format!("attachment `{}`: {e}", path.display())))?;
        total += bytes.len() as u64;
        if total > MAX_ATTACHMENTS {
            return Err(MailError::Config(format!(
                "attachments exceed {} MB, more than most mail servers accept",
                MAX_ATTACHMENTS / (1024 * 1024)
            )));
        }
        let name = path.file_name().map_or_else(
            || "attachment".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mime = mime_guess::from_path(path)
            .first_or_octet_stream()
            .essence_str()
            .to_owned();
        files.push((mime, name, bytes));
    }
    let build = |with_bcc: bool| -> MailResult<Vec<u8>> {
        let mut b = MessageBuilder::new()
            .from(baddr(from))
            .subject(draft.subject.clone())
            .message_id(message_id.clone())
            .date(mail_builder::headers::date::Date::now())
            .text_body(draft.text.clone());
        if !draft.to.is_empty() {
            b = b.to(blist(&draft.to));
        }
        if !draft.cc.is_empty() {
            b = b.cc(blist(&draft.cc));
        }
        if with_bcc && !draft.bcc.is_empty() {
            b = b.bcc(blist(&draft.bcc));
        }
        if let Some(r) = draft
            .in_reply_to
            .as_deref()
            .map(clean_id)
            .filter(|r| !r.is_empty())
        {
            b = b.in_reply_to(r);
        }
        let refs: Vec<String> = draft
            .references
            .iter()
            .map(|r| clean_id(r))
            .filter(|r| !r.is_empty())
            .collect();
        if !refs.is_empty() {
            b = b.references(refs);
        }
        if let Some(h) = draft.html.as_ref().filter(|h| !h.trim().is_empty()) {
            b = b.html_body(h.clone());
        }
        for (mime, name, bytes) in &files {
            b = b.attachment(mime.clone(), name.clone(), bytes.clone());
        }
        b.write_to_vec()
            .map_err(|e| MailError::Other(format!("could not build the message: {e}")))
    };
    Ok(Composed {
        message_id: message_id.clone(),
        wire: build(false)?,
        stored: build(true)?,
    })
}

fn clean_id(s: &str) -> String {
    s.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_owned()
}

/// Map a lettre error: 5.3.x / 535 are credential problems, other replies are the server's word.
fn smtp_err(server: &str, e: lettre::transport::smtp::Error) -> MailError {
    match e.status() {
        Some(code) => {
            let c = code.to_string();
            if c == "535" || c == "534" || c == "530" {
                MailError::Auth(format!("SMTP {server}: {e}"))
            } else {
                MailError::Protocol(format!("SMTP {server}: {e}"))
            }
        }
        None => MailError::Network(format!("SMTP {server}: {e}")),
    }
}

/// An SMTP submission client for one account.
#[derive(Clone)]
pub(crate) struct Smtp {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    server: String,
}

impl Smtp {
    pub fn new(cfg: &SmtpConfig, login: &str, password: &str) -> MailResult<Self> {
        let server = format!("{}:{}", cfg.host, cfg.port);
        let tls = match cfg.tls {
            TlsMode::None => Tls::None,
            mode => {
                // Loopback only (Proton Bridge): its self-signed cert may name `localhost` or
                // nothing useful, so skip the name check along with the chain check, as IMAP does.
                let insecure = cfg.accept_invalid_certs && is_loopback(&cfg.host);
                let params = TlsParameters::builder(cfg.host.clone())
                    .certificate_store(CertificateStore::WebpkiRoots)
                    .dangerous_accept_invalid_certs(insecure)
                    .dangerous_accept_invalid_hostnames(insecure)
                    .build_rustls()
                    .map_err(|e| MailError::Config(format!("SMTP TLS for {server}: {e}")))?;
                if mode == TlsMode::Tls {
                    Tls::Wrapper(params)
                } else {
                    Tls::Required(params)
                }
            }
        };
        let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(cfg.host.clone())
            .port(cfg.port)
            .tls(tls)
            // `EHLO [127.0.0.1]` like Thunderbird: the machine's host name stays private.
            .hello_name(ClientId::Ipv4(Ipv4Addr::LOCALHOST))
            .credentials(Credentials::new(login.to_owned(), password.to_owned()))
            .timeout(Some(Duration::from_secs(60)))
            .build();
        Ok(Self { transport, server })
    }

    /// Connect, sign in, `QUIT`.
    pub async fn check(&self) -> MailResult<()> {
        match self.transport.test_connection().await {
            Ok(true) => Ok(()),
            Ok(false) => Err(MailError::Network(format!(
                "SMTP {}: no answer",
                self.server
            ))),
            Err(e) => Err(smtp_err(&self.server, e)),
        }
    }

    /// Submit `wire` from `from` to every recipient of `draft`.
    pub async fn send(&self, from: &str, draft: &Draft, wire: &[u8]) -> MailResult<()> {
        let parse = |a: &str| {
            a.trim()
                .parse::<LettreAddress>()
                .map_err(|e| MailError::Config(format!("`{a}` is not a valid address: {e}")))
        };
        let to = draft
            .recipients()
            .map(|a| parse(&a.email))
            .collect::<MailResult<Vec<_>>>()?;
        if to.is_empty() {
            return Err(MailError::Config("the message has no recipients".into()));
        }
        let envelope = lettre::address::Envelope::new(Some(parse(from)?), to)
            .map_err(|e| MailError::Config(e.to_string()))?;
        self.transport
            .send_raw(&envelope, wire)
            .await
            .map(|_| ())
            .map_err(|e| smtp_err(&self.server, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn composes_without_bcc_on_the_wire() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "attached text").unwrap();
        let draft = Draft {
            to: vec![Address::parse("Bob <bob@example.com>").unwrap()],
            cc: vec![Address::new("carol@example.com")],
            bcc: vec![Address::new("secret@example.com")],
            subject: "Grüße".into(),
            text: "Hello".into(),
            html: Some("<p>Hello</p>".into()),
            attachments: vec![file],
            in_reply_to: Some("<orig@example.com>".into()),
            references: vec!["root@example.com".into(), "orig@example.com".into()],
        };
        let from = Address::parse("Me <me@example.org>").unwrap();
        let c = compose(&from, &draft).await.unwrap();
        assert!(c.message_id.ends_with("@example.org"));
        let wire = String::from_utf8_lossy(&c.wire);
        let stored = String::from_utf8_lossy(&c.stored);
        assert!(!wire.contains("secret@example.com"));
        assert!(stored.contains("secret@example.com"));
        let m = mail_parser::MessageParser::default()
            .parse(&c.wire)
            .unwrap();
        assert_eq!(m.subject(), Some("Grüße"));
        assert_eq!(m.message_id(), Some(c.message_id.as_str()));
        assert_eq!(
            m.in_reply_to().and_then(|l| l.first()),
            Some("orig@example.com")
        );
        assert_eq!(m.references().map(|l| l.len()), Some(2));
        assert_eq!(
            m.from().unwrap().first().unwrap().address(),
            Some("me@example.org")
        );
        assert_eq!(m.attachments().len(), 1);
        assert_eq!(
            &*m.attachments().next().unwrap().decoded(),
            b"attached text"
        );
        assert_eq!(m.body_text(0).as_deref(), Some("Hello"));
    }

    #[tokio::test]
    async fn refuses_relative_attachments() {
        let draft = Draft {
            to: vec![Address::new("bob@example.com")],
            attachments: vec!["relative.txt".into()],
            ..Draft::default()
        };
        let err = compose(&Address::new("me@example.org"), &draft)
            .await
            .err()
            .unwrap();
        assert!(matches!(err, MailError::Config(_)), "{err}");
    }
}
