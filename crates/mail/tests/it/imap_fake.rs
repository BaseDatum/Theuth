//! The IMAP/SMTP backend against an in-process scripted IMAP server and SMTP sink: sign-in,
//! folders and roles, listing and paging, PEEK reads, flags, move, delete-to-Trash, changes,
//! send with the Sent copy, drafts, search, attachments, stale ids.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use mail::config::{ImapConfig, SmtpConfig};
use mail::imap::ImapBackend;
use mail::tools::{ComposeArgs, ListArgs, ReadArgs};
use mail::{
    AccountConfig, AccountKind, Address, AuthKind, Draft, Filter, MailBackend, MailError,
    MailRegistry, Page, PinSha256, ProbeProtocol, StaticSecrets, TlsConfig, TlsMode,
};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf,
};
use tokio::net::{TcpListener, TcpStream};

const PASSWORD: &str = "s3cret \"pw\"";

struct Msg {
    uid: u32,
    flags: BTreeSet<String>,
    raw: Vec<u8>,
}

struct Folder {
    name: &'static str,
    attrs: &'static str,
    uidvalidity: u32,
    uidnext: u32,
    msgs: Vec<Msg>,
}

#[derive(Default)]
struct State {
    folders: Vec<Folder>,
    /// Every command received, untagged.
    log: Vec<String>,
    /// SMTP DATA payloads.
    smtp: Vec<String>,
    /// When true, messages accepted by SMTP DATA are also delivered into INBOX (unseen).
    deliver_smtp_to_inbox: bool,
}

impl State {
    fn folder(&mut self, name: &str) -> &mut Folder {
        self.folders
            .iter_mut()
            .find(|f| f.name.eq_ignore_ascii_case(name))
            .unwrap()
    }
    fn deliver(&mut self, folder: &str, raw: String, flags: &[&str]) -> u32 {
        let f = self.folder(folder);
        let uid = f.uidnext;
        f.uidnext += 1;
        f.msgs.push(Msg {
            uid,
            flags: flags.iter().map(|s| (*s).to_owned()).collect(),
            raw: raw.into_bytes(),
        });
        uid
    }
}

fn mail(n: u32, subject: &str, body: &str) -> String {
    format!(
        "From: Sender {n} <s{n}@example.com>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
Date: Tue, 15 Dec 2026 10:00:{n:02} +0000\r\nMessage-ID: <m{n}@example.com>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
}

const WITH_ATTACHMENT: &str = "From: a@example.com\r\nTo: me@example.org\r\nSubject: Report\r\n\
Message-ID: <rep@example.com>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nSee the report.\r\n\
--b\r\nContent-Type: text/csv; name=\"r.csv\"\r\nContent-Disposition: attachment; filename=\"r.csv\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\nYSxiCjEsMgo=\r\n--b--\r\n";

fn seed() -> State {
    let folder = |name, attrs, uidvalidity| Folder {
        name,
        attrs,
        uidvalidity,
        uidnext: 1,
        msgs: Vec::new(),
    };
    let mut s = State {
        folders: vec![
            folder("INBOX", "\\HasNoChildren", 11),
            folder("Archive", "\\HasNoChildren", 12),
            folder("Sent", "\\HasNoChildren \\Sent", 13),
            folder("Trash", "\\HasNoChildren \\Trash", 14),
            folder("Drafts", "\\HasNoChildren \\Drafts", 15),
            folder("Entw&APw-rfe", "\\HasNoChildren", 16),
        ],
        ..State::default()
    };
    s.deliver("INBOX", mail(1, "Hello one", "first body"), &["\\Seen"]);
    s.deliver(
        "INBOX",
        mail(2, "Invoice 42", "please pay the invoice"),
        &[],
    );
    s.deliver("INBOX", mail(3, "Hello three", "third body"), &[]);
    s.deliver("INBOX", WITH_ATTACHMENT.to_owned(), &["\\Flagged"]);
    s.deliver(
        "Archive",
        mail(5, "Old invoice", "an archived invoice"),
        &["\\Seen"],
    );
    s
}

// ---------------------------------------------------------------------------------------------
// The scripted IMAP server.

fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == ' ' {
            chars.next();
        } else if c == '"' {
            chars.next();
            let mut t = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => t.extend(chars.next()),
                    '"' => break,
                    c => t.push(c),
                }
            }
            out.push(t);
        } else {
            let mut t = String::new();
            while let Some(&c) = chars.peek() {
                if c == ' ' {
                    break;
                }
                t.push(c);
                chars.next();
            }
            out.push(t);
        }
    }
    out
}

fn in_set(set: &str, uid: u32, max: u32) -> bool {
    set.split(',').any(|part| match part.split_once(':') {
        Some((a, b)) => {
            let a: u32 = if a == "*" { max } else { a.parse().unwrap() };
            let b: u32 = if b == "*" { max } else { b.parse().unwrap() };
            (a.min(b)..=a.max(b)).contains(&uid)
        }
        None => part.parse::<u32>().is_ok_and(|p| p == uid),
    })
}

fn matches(m: &Msg, crit: &[String], max: u32) -> bool {
    let raw = String::from_utf8_lossy(&m.raw).to_lowercase();
    let mut i = 0;
    while i < crit.len() {
        let ok = match crit[i].to_ascii_uppercase().as_str() {
            "ALL" => true,
            "UNSEEN" => !m.flags.contains("\\Seen"),
            "SEEN" => m.flags.contains("\\Seen"),
            "UID" => {
                i += 1;
                in_set(&crit[i], m.uid, max)
            }
            "TEXT" | "FROM" => {
                i += 1;
                raw.contains(&crit[i].to_lowercase())
            }
            "HEADER" => {
                i += 2;
                let (name, value) = (
                    format!("{}:", crit[i - 1].to_lowercase()),
                    crit[i].to_lowercase(),
                );
                raw.lines()
                    .any(|l| l.starts_with(&name) && l.contains(&value))
            }
            "SINCE" | "BEFORE" => {
                i += 1;
                true
            }
            other => panic!("unsupported search key {other}"),
        };
        if !ok {
            return false;
        }
        i += 1;
    }
    true
}

enum ServerStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::server::TlsStream<TcpStream>>),
}

impl AsyncRead for ServerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ServerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

async fn imap_session(
    tcp: TcpStream,
    state: Arc<Mutex<State>>,
    tls: TlsMode,
    acceptor: Option<tokio_rustls::TlsAcceptor>,
) {
    let stream = if tls == TlsMode::Tls {
        let Ok(tls_stream) = acceptor.as_ref().unwrap().accept(tcp).await else {
            return;
        };
        ServerStream::Tls(Box::new(tls_stream))
    } else {
        ServerStream::Plain(tcp)
    };
    let mut r = BufReader::new(stream);
    let greeting: &[u8] = if tls == TlsMode::Starttls {
        b"* OK [CAPABILITY IMAP4rev1 STARTTLS] fake ready\r\n"
    } else {
        b"* OK [CAPABILITY IMAP4rev1] fake ready\r\n"
    };
    if r.get_mut().write_all(greeting).await.is_err() {
        return;
    }
    let _ = r.get_mut().flush().await;
    let mut selected: Option<String> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let mut line = line.trim_end().to_owned();
        // Literals: `{n}` (synchronising) and `{n+}`.
        let mut literal = Vec::new();
        if let Some(open) = line.rfind('{').filter(|_| line.ends_with('}')) {
            let spec = line[open + 1..line.len() - 1].to_owned();
            let n: usize = spec.trim_end_matches('+').parse().unwrap();
            if !spec.ends_with('+') {
                if r.get_mut().write_all(b"+ go ahead\r\n").await.is_err() {
                    return;
                }
                let _ = r.get_mut().flush().await;
            }
            literal = vec![0; n];
            if r.read_exact(&mut literal).await.is_err() {
                return;
            }
            let mut rest = String::new();
            if r.read_line(&mut rest).await.is_err() {
                return;
            }
            let text = String::from_utf8_lossy(&literal).into_owned();
            line = format!("{}\"{}\"{}", &line[..open], text, rest.trim_end());
        }
        let Some((tag, cmd)) = line.split_once(' ') else {
            return;
        };
        let tag = tag.to_owned();
        if cmd.trim().eq_ignore_ascii_case("STARTTLS") && tls == TlsMode::Starttls {
            if r.get_mut()
                .write_all(format!("{tag} OK begin TLS\r\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
            let _ = r.get_mut().flush().await;
            let ServerStream::Plain(tcp) = r.into_inner() else {
                return;
            };
            let Ok(tls_stream) = acceptor.as_ref().unwrap().accept(tcp).await else {
                return;
            };
            r = BufReader::new(ServerStream::Tls(Box::new(tls_stream)));
            continue;
        }
        let mut out = String::new();
        let mut status = "OK done".to_owned();
        {
            let mut st = state.lock().unwrap();
            st.log.push(cmd.to_owned());
            let t = tokens(cmd);
            let mut t: Vec<String> = t;
            if t[0].eq_ignore_ascii_case("UID") {
                t.remove(0);
                t[0] = format!("UID {}", t[0].to_ascii_uppercase());
            }
            match t[0].to_ascii_uppercase().as_str() {
                "CAPABILITY" => {
                    out.push_str("* CAPABILITY IMAP4rev1 MOVE UIDPLUS SPECIAL-USE LITERAL+\r\n")
                }
                "LOGIN" => {
                    if t[2] != PASSWORD {
                        status = "NO [AUTHENTICATIONFAILED] Invalid credentials".into();
                    }
                }
                "NOOP" => {}
                "LOGOUT" => out.push_str("* BYE bye\r\n"),
                "LIST" => {
                    for f in &st.folders {
                        out.push_str(&format!("* LIST ({}) \"/\" \"{}\"\r\n", f.attrs, f.name));
                    }
                }
                "STATUS" => {
                    let f = st.folder(&t[1]);
                    let unseen = f
                        .msgs
                        .iter()
                        .filter(|m| !m.flags.contains("\\Seen"))
                        .count();
                    out.push_str(&format!(
                        "* STATUS \"{}\" (MESSAGES {} UNSEEN {unseen})\r\n",
                        f.name,
                        f.msgs.len()
                    ));
                }
                "SELECT" | "EXAMINE" => {
                    let f = st.folder(&t[1]);
                    out.push_str(&format!(
                        "* {} EXISTS\r\n* 0 RECENT\r\n* FLAGS (\\Seen \\Flagged \\Deleted \\Draft)\r\n\
* OK [UIDVALIDITY {}] ok\r\n* OK [UIDNEXT {}] ok\r\n",
                        f.msgs.len(),
                        f.uidvalidity,
                        f.uidnext
                    ));
                    selected = Some(f.name.to_owned());
                    status = "OK [READ-WRITE] selected".into();
                }
                "UID SEARCH" => {
                    let f = st.folder(selected.as_deref().unwrap());
                    let max = f.msgs.iter().map(|m| m.uid).max().unwrap_or(0);
                    let crit: Vec<String> = t[1..]
                        .iter()
                        .filter(|x| !x.eq_ignore_ascii_case("CHARSET") && *x != "UTF-8")
                        .cloned()
                        .collect();
                    let hits: Vec<String> = f
                        .msgs
                        .iter()
                        .filter(|m| matches(m, &crit, max))
                        .map(|m| m.uid.to_string())
                        .collect();
                    out.push_str(
                        &format!("* SEARCH {}\r\n", hits.join(" ")).replace(" \r\n", "\r\n"),
                    );
                }
                "UID FETCH" => {
                    let items = t[2..].join(" ");
                    let f = st.folder(selected.as_deref().unwrap());
                    let max = f.msgs.iter().map(|m| m.uid).max().unwrap_or(0);
                    for (seq, m) in f.msgs.iter().enumerate() {
                        if !in_set(&t[1], m.uid, max) {
                            continue;
                        }
                        let flags: Vec<&str> = m.flags.iter().map(String::as_str).collect();
                        out.push_str(&format!("* {} FETCH (UID {}", seq + 1, m.uid));
                        if items.contains("FLAGS") {
                            out.push_str(&format!(" FLAGS ({})", flags.join(" ")));
                        }
                        if items.contains("INTERNALDATE") {
                            out.push_str(&format!(
                                " INTERNALDATE \"15-Dec-2026 10:00:{:02} +0000\"",
                                m.uid.min(59)
                            ));
                        }
                        if items.contains("RFC822.SIZE") {
                            out.push_str(&format!(" RFC822.SIZE {}", m.raw.len()));
                        }
                        if items.contains("BODY[]") && !items.contains("BODY.PEEK") {
                            panic!("non-PEEK body fetch: {items}");
                        }
                        if items.contains("BODY.PEEK[]") {
                            let partial = if items.contains("BODY.PEEK[]<0.") {
                                "<0>"
                            } else {
                                ""
                            };
                            out.push_str(&format!(" BODY[]{partial} {{{}}}\r\n", m.raw.len()));
                            out.push_str(&String::from_utf8_lossy(&m.raw));
                        }
                        out.push_str(")\r\n");
                    }
                }
                "UID STORE" => {
                    let f = st.folder(selected.as_deref().unwrap());
                    let max = f.msgs.iter().map(|m| m.uid).max().unwrap_or(0);
                    let flags: Vec<String> = t[3..]
                        .iter()
                        .map(|x| x.trim_matches(|c| c == '(' || c == ')').to_owned())
                        .collect();
                    for m in f.msgs.iter_mut().filter(|m| in_set(&t[1], m.uid, max)) {
                        for fl in &flags {
                            if t[2].starts_with('+') {
                                m.flags.insert(fl.clone());
                            } else {
                                m.flags.remove(fl);
                            }
                        }
                    }
                }
                "UID MOVE" => {
                    let src = selected.clone().unwrap();
                    let f = st.folder(&src);
                    let max = f.msgs.iter().map(|m| m.uid).max().unwrap_or(0);
                    let (moving, kept): (Vec<Msg>, Vec<Msg>) =
                        f.msgs.drain(..).partition(|m| in_set(&t[1], m.uid, max));
                    f.msgs = kept;
                    let dest = st.folder(&t[2]);
                    for mut m in moving {
                        m.uid = dest.uidnext;
                        dest.uidnext += 1;
                        dest.msgs.push(m);
                    }
                }
                "APPEND" => {
                    let flags: Vec<String> = cmd
                        .split_once('(')
                        .and_then(|(_, r)| r.split_once(')'))
                        .map(|(f, _)| f.split(' ').map(str::to_owned).collect())
                        .unwrap_or_default();
                    let name = t[1].clone();
                    let f = st.folder(&name);
                    let uid = f.uidnext;
                    f.uidnext += 1;
                    f.msgs.push(Msg {
                        uid,
                        flags: flags.into_iter().collect(),
                        raw: literal.clone(),
                    });
                    // APPENDUID for Sent only: Drafts takes the Message-ID search path.
                    if f.name == "Sent" {
                        status = format!("OK [APPENDUID {} {uid}] appended", f.uidvalidity);
                    }
                }
                other => status = format!("BAD unknown command {other}"),
            }
        }
        out.push_str(&format!("{tag} {status}\r\n"));
        if r.get_mut().write_all(out.as_bytes()).await.is_err() {
            return;
        }
        let _ = r.get_mut().flush().await;
    }
}

async fn smtp_session(
    tcp: TcpStream,
    state: Arc<Mutex<State>>,
    tls: TlsMode,
    acceptor: Option<tokio_rustls::TlsAcceptor>,
) {
    let mut encrypted = tls == TlsMode::Tls;
    let stream = if encrypted {
        let Ok(tls_stream) = acceptor.as_ref().unwrap().accept(tcp).await else {
            return;
        };
        ServerStream::Tls(Box::new(tls_stream))
    } else {
        ServerStream::Plain(tcp)
    };
    let mut r = BufReader::new(stream);
    if r.get_mut().write_all(b"220 fake ESMTP\r\n").await.is_err() {
        return;
    }
    let _ = r.get_mut().flush().await;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("STARTTLS") && tls == TlsMode::Starttls && !encrypted {
            if r.get_mut().write_all(b"220 ready\r\n").await.is_err() {
                return;
            }
            let _ = r.get_mut().flush().await;
            let ServerStream::Plain(tcp) = r.into_inner() else {
                return;
            };
            let Ok(tls_stream) = acceptor.as_ref().unwrap().accept(tcp).await else {
                return;
            };
            r = BufReader::new(ServerStream::Tls(Box::new(tls_stream)));
            encrypted = true;
            continue;
        }
        let reply: &[u8] = if upper.starts_with("EHLO") {
            if tls == TlsMode::Starttls && !encrypted {
                b"250-fake\r\n250-STARTTLS\r\n250 8BITMIME\r\n"
            } else {
                b"250-fake\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME\r\n"
            }
        } else if upper.starts_with("AUTH") {
            b"235 ok\r\n"
        } else if upper.starts_with("DATA") {
            if r.get_mut().write_all(b"354 go\r\n").await.is_err() {
                return;
            }
            let _ = r.get_mut().flush().await;
            let mut data = String::new();
            loop {
                let mut l = String::new();
                if r.read_line(&mut l).await.unwrap_or(0) == 0 {
                    return;
                }
                if l == ".\r\n" {
                    break;
                }
                data.push_str(&l);
            }
            let mut st = state.lock().unwrap();
            if st.deliver_smtp_to_inbox {
                st.deliver("INBOX", data.clone(), &[]);
            }
            st.smtp.push(data);
            b"250 queued\r\n"
        } else if upper.starts_with("QUIT") {
            let _ = r.get_mut().write_all(b"221 bye\r\n").await;
            let _ = r.get_mut().flush().await;
            return;
        } else {
            b"250 ok\r\n"
        };
        if r.get_mut().write_all(reply).await.is_err() {
            return;
        }
        let _ = r.get_mut().flush().await;
    }
}

async fn serve(state: Arc<Mutex<State>>) -> (u16, u16) {
    serve_with_tls(state, TlsMode::None, None, None).await
}

async fn serve_with_tls(
    state: Arc<Mutex<State>>,
    tls: TlsMode,
    imap_tls: Option<Arc<rustls::ServerConfig>>,
    smtp_tls: Option<Arc<rustls::ServerConfig>>,
) -> (u16, u16) {
    let imap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let smtp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = (
        imap.local_addr().unwrap().port(),
        smtp.local_addr().unwrap().port(),
    );
    let imap_acc = imap_tls.map(tokio_rustls::TlsAcceptor::from);
    let smtp_acc = smtp_tls.map(tokio_rustls::TlsAcceptor::from);
    let s = state.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = imap.accept().await {
            tokio::spawn(imap_session(c, s.clone(), tls, imap_acc.clone()));
        }
    });
    tokio::spawn(async move {
        while let Ok((c, _)) = smtp.accept().await {
            tokio::spawn(smtp_session(c, state.clone(), tls, smtp_acc.clone()));
        }
    });
    ports
}

fn self_signed_server_config(sans: &[&str]) -> (Arc<rustls::ServerConfig>, PinSha256) {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .expect("generate P-256 test key");
    let params =
        rcgen::CertificateParams::new(sans.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
            .expect("cert params");
    let cert = params.self_signed(&key).expect("self-sign test cert");
    let cert_der = rustls::pki_types::CertificateDer::from(cert.der().to_vec());
    let pin = PinSha256::from_der(cert_der.as_ref());
    let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
        rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()),
    );
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("server cert");
    (Arc::new(cfg), pin)
}

fn account(imap: u16, smtp: u16) -> AccountConfig {
    AccountConfig {
        name: "fake".into(),
        address: "me@example.org".into(),
        display_name: Some("Me".into()),
        kind: AccountKind::Imap,
        jmap: None,
        imap: Some(ImapConfig {
            host: "127.0.0.1".into(),
            port: imap,
            tls: TlsMode::None,
            accept_invalid_certs: false,
        }),
        smtp: Some(SmtpConfig {
            host: "127.0.0.1".into(),
            port: smtp,
            tls: TlsMode::None,
            accept_invalid_certs: false,
        }),
        tls: None,
        username: Some("me".into()),
        password: "{{secret:fake}}".into(),
        auth: AuthKind::Basic,
        watch: None,
    }
}

fn page(limit: u32, cursor: Option<String>) -> Page {
    Page { limit, cursor }
}

#[tokio::test]
async fn imap_backend_against_a_fake_server() {
    let state = Arc::new(Mutex::new(seed()));
    let (imap, smtp) = serve(state.clone()).await;
    let a = account(imap, smtp);
    a.validate().unwrap();

    let Err(e) = ImapBackend::connect(&a, "wrong").await else {
        panic!("bad password accepted")
    };
    assert!(matches!(e, MailError::Auth(_)), "{e:?}");
    let b = ImapBackend::connect(&a, PASSWORD).await.unwrap();

    // Folders: inbox first, roles from SPECIAL-USE, modified UTF-7 decoded, counts.
    let boxes = b.mailboxes().await.unwrap();
    let paths: Vec<&str> = boxes.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(
        paths,
        ["INBOX", "Archive", "Drafts", "Entwürfe", "Sent", "Trash"]
    );
    assert_eq!(boxes[0].role.as_deref(), Some("inbox"));
    assert_eq!(boxes[0].total, Some(4));
    assert_eq!(boxes[0].unread, Some(3));
    assert_eq!(
        boxes[1].role.as_deref(),
        Some("archive"),
        "guessed from the name"
    );
    assert_eq!(boxes[4].role.as_deref(), Some("sent"));

    // Listing: newest first, cursor paging, totals, flags, attachment detection.
    let l = b
        .list("inbox", &Filter::default(), &page(3, None))
        .await
        .unwrap();
    assert_eq!(l.total, Some(4));
    let subjects: Vec<&str> = l.items.iter().map(|s| s.subject.as_str()).collect();
    assert_eq!(subjects, ["Report", "Hello three", "Invoice 42"]);
    assert!(l.items[0].has_attachment && l.items[0].flagged);
    assert_eq!(l.items[0].id, "INBOX:11:4");
    assert_eq!(l.items[2].from[0].email, "s2@example.com");
    assert_eq!(l.items[2].preview, "please pay the invoice");
    let l2 = b
        .list("INBOX", &Filter::default(), &page(3, l.next_cursor.clone()))
        .await
        .unwrap();
    assert_eq!(l2.items.len(), 1);
    assert_eq!(l2.items[0].subject, "Hello one");
    assert!(l2.items[0].seen);
    assert_eq!(l2.next_cursor, None);
    let unread = b
        .list(
            "inbox",
            &Filter {
                unread: Some(true),
                ..Filter::default()
            },
            &page(10, None),
        )
        .await
        .unwrap();
    assert_eq!(unread.items.len(), 3);
    let attach = b
        .list(
            "inbox",
            &Filter {
                has_attachment: Some(false),
                ..Filter::default()
            },
            &page(10, None),
        )
        .await
        .unwrap();
    assert_eq!(attach.items.len(), 3);

    // Reading never marks read.
    let m = b.get("INBOX:11:2").await.unwrap();
    assert_eq!(m.summary.subject, "Invoice 42");
    assert_eq!(
        m.text.as_deref().map(str::trim),
        Some("please pay the invoice")
    );
    assert_eq!(m.message_id, ["m2@example.com"]);
    assert!(!m.summary.seen);
    assert!(
        state.lock().unwrap().folder("INBOX").msgs[1]
            .flags
            .is_empty()
    );

    // Attachments by IMAP part number.
    let rep = b.get("INBOX:11:4").await.unwrap();
    assert_eq!(rep.attachments.len(), 1);
    assert_eq!(rep.attachments[0].part, "2");
    assert_eq!(rep.attachments[0].name.as_deref(), Some("r.csv"));
    assert_eq!(
        b.attachment("INBOX:11:4", "2").await.unwrap(),
        b"a,b\n1,2\n"
    );

    // Stale and foreign ids.
    assert!(matches!(
        b.get("INBOX:99:2").await,
        Err(MailError::NotFound(_))
    ));
    assert!(matches!(b.get("M123").await, Err(MailError::NotFound(_))));
    assert!(matches!(
        b.get("INBOX:11:77").await,
        Err(MailError::NotFound(_))
    ));
    assert!(matches!(
        b.get("Nowhere:1:1").await,
        Err(MailError::NotFound(_))
    ));

    // Flags.
    b.set_flags(
        &["INBOX:11:2".into(), "INBOX:11:3".into()],
        Some(true),
        Some(true),
    )
    .await
    .unwrap();
    b.set_flags(&["INBOX:11:3".into()], None, Some(false))
        .await
        .unwrap();
    {
        let mut st = state.lock().unwrap();
        let inbox = st.folder("INBOX");
        assert!(
            inbox.msgs[1].flags.contains("\\Seen") && inbox.msgs[1].flags.contains("\\Flagged")
        );
        assert!(
            inbox.msgs[2].flags.contains("\\Seen") && !inbox.msgs[2].flags.contains("\\Flagged")
        );
    }

    // Changes: baseline, then a new INBOX message.
    let base = b.changes(None).await.unwrap();
    assert!(base.created.is_empty());
    assert_eq!(base.new_state, "11:5");
    let uid = state
        .lock()
        .unwrap()
        .deliver("INBOX", mail(6, "Fresh", "new"), &[]);
    let ch = b.changes(Some(&base.new_state)).await.unwrap();
    assert_eq!(ch.created, [format!("INBOX:11:{uid}")]);
    assert_eq!(ch.new_state, "11:6");
    assert!(
        b.changes(Some(&ch.new_state))
            .await
            .unwrap()
            .created
            .is_empty()
    );
    let stale = b.changes(Some("10:5")).await.unwrap_err();
    assert!(stale.to_string().contains("cannotCalculateChanges"));

    // Move, then delete = move to Trash.
    b.move_to(&["INBOX:11:1".into()], "archive").await.unwrap();
    b.delete(&["INBOX:11:3".into()]).await.unwrap();
    {
        let mut st = state.lock().unwrap();
        assert_eq!(st.folder("INBOX").msgs.len(), 3);
        assert_eq!(st.folder("Archive").msgs.len(), 2);
        assert_eq!(st.folder("Trash").msgs.len(), 1);
        assert!(
            st.log
                .iter()
                .all(|c| !c.to_ascii_uppercase().contains("EXPUNGE"))
        );
    }

    // Search across folders.
    let s = b.search("invoice", &page(10, None)).await.unwrap();
    let mut found: Vec<&str> = s.items.iter().map(|i| i.subject.as_str()).collect();
    found.sort_unstable();
    assert_eq!(found, ["Invoice 42", "Old invoice"]);
    assert!(s.items.iter().any(|i| i.mailbox_ids == ["Archive"]));

    // Send: SMTP without Bcc, a Sent copy with it, an id that resolves.
    let draft = Draft {
        to: vec![Address::parse("Bob <bob@example.com>").unwrap()],
        bcc: vec![Address::new("hidden@example.com")],
        subject: "Status".into(),
        text: "All good.".into(),
        ..Draft::default()
    };
    let sent_id = b.send(&draft).await.unwrap();
    assert!(sent_id.starts_with("Sent:13:"), "{sent_id}");
    {
        let st = state.lock().unwrap();
        assert_eq!(st.smtp.len(), 1);
        assert!(
            st.smtp[0].contains("Subject: Status") && !st.smtp[0].contains("hidden@example.com")
        );
    }
    let copy = b.get(&sent_id).await.unwrap();
    assert_eq!(copy.bcc, [Address::new("hidden@example.com")]);
    assert_eq!(copy.summary.from[0].name.as_deref(), Some("Me"));
    assert!(copy.summary.seen);

    // Drafts.
    let draft_id = b
        .save_draft(&Draft {
            subject: "Later".into(),
            ..Draft::default()
        })
        .await
        .unwrap();
    assert!(draft_id.starts_with("Drafts:15:"), "{draft_id}");
    assert!(
        state.lock().unwrap().folder("Drafts").msgs[0]
            .flags
            .contains("\\Draft")
    );

    let h = b.test().await;
    assert!(h.ok, "{h:?}");
    assert_eq!(h.mailboxes, 6);
}

fn tls_account(
    imap: u16,
    smtp: u16,
    tls: TlsMode,
    accept_invalid_certs: bool,
    pin_sha256: Option<String>,
) -> AccountConfig {
    AccountConfig {
        name: "proton".into(),
        address: "me@example.org".into(),
        display_name: Some("Me".into()),
        kind: AccountKind::Imap,
        jmap: None,
        imap: Some(ImapConfig {
            host: "127.0.0.1".into(),
            port: imap,
            tls,
            accept_invalid_certs,
        }),
        smtp: Some(SmtpConfig {
            host: "127.0.0.1".into(),
            port: smtp,
            tls,
            accept_invalid_certs,
        }),
        tls: pin_sha256.map(|p| TlsConfig {
            pin_sha256: Some(p),
        }),
        username: Some("me".into()),
        password: "{{secret:proton}}".into(),
        auth: AuthKind::Basic,
        watch: None,
    }
}

/// Full send -> list -> read round-trip through the real `MailRegistry` + `tools` crate wiring
/// over STARTTLS with a self-signed certificate pinned via `tls.pin_sha256` (Proton Bridge shape).
#[tokio::test]
async fn send_list_read_round_trip_over_pinned_starttls() {
    let mut initial = seed();
    initial.deliver_smtp_to_inbox = true;
    let state = Arc::new(Mutex::new(initial));
    let (server_tls, pin) = self_signed_server_config(&["127.0.0.1", "localhost"]);
    let (imap, smtp) = serve_with_tls(
        state.clone(),
        TlsMode::Starttls,
        Some(server_tls.clone()),
        Some(server_tls),
    )
    .await;

    let acc = tls_account(
        imap,
        smtp,
        TlsMode::Starttls,
        false,
        Some(pin.to_colon_hex()),
    );
    acc.validate().unwrap();
    let reg = MailRegistry::new(
        vec![acc],
        Arc::new(StaticSecrets(HashMap::from([(
            "proton".into(),
            PASSWORD.into(),
        )]))),
        None,
    );

    // 1. Send through mail::tools::send (real registry -> ImapBackend -> SMTP + Sent copy).
    let sent = mail::tools::send(
        &reg,
        ComposeArgs {
            account: Some("proton".into()),
            to: vec!["me@example.org".into()],
            subject: "Bridge round trip".into(),
            text: "End-to-end body over pinned STARTTLS.".into(),
            ..ComposeArgs::default()
        },
    )
    .await
    .unwrap();
    let sent_id = sent["sent_id"].as_str().expect("sent_id");
    assert!(sent_id.starts_with("Sent:13:"), "{sent_id}");

    // 2. List INBOX through mail::tools::list and locate the delivered message.
    let (_list_text, listed) = mail::tools::list(
        &reg,
        ListArgs {
            account: Some("proton".into()),
            mailbox: Some("inbox".into()),
            limit: Some(10),
            ..ListArgs::default()
        },
    )
    .await
    .unwrap();
    let items = listed["items"].as_array().expect("items array");
    let delivered = items
        .iter()
        .find(|item| item["subject"].as_str() == Some("Bridge round trip"))
        .expect("sent message must appear in INBOX listing");
    let delivered_id = delivered["id"].as_str().expect("delivered id").to_owned();
    assert!(delivered_id.starts_with("INBOX:11:"), "{delivered_id}");
    assert_eq!(delivered["seen"].as_bool(), Some(false));

    // 3. Read the delivered message through mail::tools::read (BODY.PEEK, leaves it unread).
    let (read_text, read_json) = mail::tools::read(
        &reg,
        ReadArgs {
            account: Some("proton".into()),
            id: delivered_id.clone(),
            ..ReadArgs::default()
        },
    )
    .await
    .unwrap();
    assert!(
        read_text.contains("Subject: Bridge round trip"),
        "{read_text}"
    );
    assert!(
        read_text.contains("End-to-end body over pinned STARTTLS."),
        "{read_text}"
    );
    assert_eq!(read_json["subject"].as_str(), Some("Bridge round trip"));
    assert_eq!(
        read_json["text"].as_str().map(str::trim),
        Some("End-to-end body over pinned STARTTLS.")
    );
    assert_eq!(read_json["seen"].as_bool(), Some(false));
}

/// Pinning works for both IMAP and SMTP (STARTTLS and implicit TLS): the right pin connects
/// (hex and base64 forms), a wrong pin is refused on both IMAP and SMTP with a clear mismatch
/// error, and `probe_cert_fingerprint` retrieves the exact matching fingerprint.
#[tokio::test]
async fn tls_pin_right_connects_and_wrong_is_refused_for_imap_and_smtp() {
    let (cert_a, pin_a) = self_signed_server_config(&["127.0.0.1", "localhost"]);
    let (cert_b, pin_b) = self_signed_server_config(&["127.0.0.1", "localhost"]);
    assert_ne!(pin_a, pin_b);

    for mode in [TlsMode::Starttls, TlsMode::Tls] {
        let state = Arc::new(Mutex::new(seed()));
        let (imap, smtp) = serve_with_tls(
            state.clone(),
            mode,
            Some(cert_a.clone()),
            Some(cert_a.clone()),
        )
        .await;

        // Probe helper returns the exact DER SHA-256 fingerprint for both IMAP and SMTP.
        let probed_imap =
            mail::tls::probe_cert_fingerprint("127.0.0.1", imap, mode, ProbeProtocol::Imap)
                .await
                .unwrap();
        assert_eq!(probed_imap.sha256, pin_a.to_colon_hex());
        let probed_smtp =
            mail::tls::probe_cert_fingerprint("127.0.0.1", smtp, mode, ProbeProtocol::Smtp)
                .await
                .unwrap();
        assert_eq!(probed_smtp.sha256, pin_a.to_colon_hex());

        // Right pin (colon-hex and sha256/<base64>) connects and passes IMAP + SMTP health check.
        for pin_str in [
            probed_imap.sha256.clone(),
            format!("sha256/{}", pin_a.to_base64()),
        ] {
            let acc = tls_account(imap, smtp, mode, false, Some(pin_str));
            acc.validate().unwrap();
            let b = ImapBackend::connect(&acc, PASSWORD).await.unwrap();
            let h = b.test().await;
            assert!(h.ok, "{mode:?}: {h:?}");
            let sent_id = b
                .send(&Draft {
                    to: vec![Address::new("bob@example.com")],
                    subject: format!("Pinned {mode:?}"),
                    text: "ok".into(),
                    ..Draft::default()
                })
                .await
                .unwrap();
            assert!(sent_id.starts_with("Sent:13:"), "{sent_id}");
        }

        // Wrong pin on IMAP is refused with a clear pin-mismatch error (even with accept_invalid_certs=true).
        let wrong_imap = tls_account(imap, smtp, mode, true, Some(pin_b.to_colon_hex()));
        let Err(e) = ImapBackend::connect(&wrong_imap, PASSWORD).await else {
            panic!("wrong pin must be refused on IMAP ({mode:?})");
        };
        assert!(matches!(e, MailError::Network(_)), "{e:?}");
        let msg = e.user_message();
        assert!(
            msg.contains("pin mismatch"),
            "expected clear pin mismatch error on IMAP, got: {msg}"
        );

        // Wrong pin on SMTP: IMAP serves cert_a (matches pin_a), SMTP serves cert_b (mismatches pin_a).
        let split_state = Arc::new(Mutex::new(seed()));
        let (imap_ok, smtp_bad) = serve_with_tls(
            split_state,
            mode,
            Some(cert_a.clone()),
            Some(cert_b.clone()),
        )
        .await;
        let split_acc = tls_account(imap_ok, smtp_bad, mode, true, Some(pin_a.to_colon_hex()));
        let b = ImapBackend::connect(&split_acc, PASSWORD).await.unwrap();
        let health = b.test().await;
        assert!(
            !health.ok,
            "wrong SMTP pin must fail health check ({mode:?})"
        );
        let h_err = health.error.unwrap_or_default();
        assert!(
            h_err.contains("pin mismatch"),
            "expected clear pin mismatch error on SMTP health check, got: {h_err}"
        );
        let send_err = b
            .send(&Draft {
                to: vec![Address::new("bob@example.com")],
                subject: "Must fail".into(),
                text: "nope".into(),
                ..Draft::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(send_err, MailError::Network(_)), "{send_err:?}");
        assert!(
            send_err.user_message().contains("pin mismatch"),
            "expected clear pin mismatch error on SMTP send, got: {}",
            send_err.user_message()
        );
    }
}

/// Without a pin, a self-signed certificate is refused (and non-loopback `accept_invalid_certs`
/// is refused both in config validation and at the TLS layer); with a pin, a non-loopback
/// self-signed certificate is accepted only for that exact certificate.
#[tokio::test]
async fn unpinned_non_loopback_self_signed_host_is_refused() {
    let (cert, pin) = self_signed_server_config(&["mail.example.com"]);
    let (_other_cert, wrong_pin) = self_signed_server_config(&["mail.example.com"]);
    let state = Arc::new(Mutex::new(seed()));
    let (imap, smtp) =
        serve_with_tls(state, TlsMode::Tls, Some(cert.clone()), Some(cert.clone())).await;

    // Config validation: remote host without pin cannot set accept_invalid_certs.
    let mut remote = tls_account(imap, smtp, TlsMode::Tls, true, None);
    remote.imap.as_mut().unwrap().host = "mail.example.com".into();
    remote.smtp.as_mut().unwrap().host = "mail.example.com".into();
    assert!(
        remote.validate().is_err(),
        "remote accept_invalid_certs without pin must fail validation"
    );

    // Config validation: remote host WITH pin and accept_invalid_certs=false is allowed.
    let mut remote_pinned = tls_account(imap, smtp, TlsMode::Tls, false, Some(pin.to_colon_hex()));
    remote_pinned.imap.as_mut().unwrap().host = "mail.example.com".into();
    remote_pinned.smtp.as_mut().unwrap().host = "mail.example.com".into();
    remote_pinned.validate().unwrap();

    // Transport layer: unpinned self-signed cert on a loopback host with accept_invalid_certs=false fails.
    let unpinned_loopback = tls_account(imap, smtp, TlsMode::Tls, false, None);
    let Err(e) = ImapBackend::connect(&unpinned_loopback, PASSWORD).await else {
        panic!("unpinned self-signed cert without accept_invalid_certs must be refused");
    };
    assert!(matches!(e, MailError::Network(_)), "{e:?}");

    // Transport layer: non-loopback host name without a pin is refused EVEN if accept_invalid_certs=true.
    let tcp = TcpStream::connect(("127.0.0.1", imap)).await.unwrap();
    let err = mail::tls::wrap_tls(tcp, "mail.example.com", imap, true, None, "IMAP")
        .await
        .unwrap_err();
    assert!(matches!(err, MailError::Network(_)), "{err:?}");

    // Transport layer: non-loopback host name WITH the right pin succeeds against the self-signed cert.
    let tcp = TcpStream::connect(("127.0.0.1", imap)).await.unwrap();
    mail::tls::wrap_tls(tcp, "mail.example.com", imap, false, Some(pin), "IMAP")
        .await
        .expect("right pin must allow self-signed cert on non-loopback host");

    // Transport layer: non-loopback host name WITH a wrong pin is refused.
    let tcp = TcpStream::connect(("127.0.0.1", imap)).await.unwrap();
    let err = mail::tls::wrap_tls(
        tcp,
        "mail.example.com",
        imap,
        false,
        Some(wrong_pin),
        "IMAP",
    )
    .await
    .unwrap_err();
    assert!(
        err.user_message().contains("pin mismatch"),
        "expected pin mismatch on non-loopback wrong pin, got: {err}"
    );
}

/// When nothing listens on the configured host and port, IMAP, SMTP, and the fingerprint probe
/// return a clear "not reachable" error mentioning Proton Mail Bridge for loopback hosts.
#[tokio::test]
async fn closed_port_reports_bridge_not_reachable() {
    let closed_imap = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let closed_smtp = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };

    // Closed IMAP port.
    let acc = tls_account(closed_imap, closed_smtp, TlsMode::Starttls, true, None);
    let Err(e) = ImapBackend::connect(&acc, PASSWORD).await else {
        panic!("closed IMAP port must fail");
    };
    assert!(matches!(e, MailError::Network(_)), "{e:?}");
    let msg = e.user_message();
    assert!(
        msg.contains("not reachable") && msg.contains("Proton Mail Bridge"),
        "expected clear Bridge-not-reachable error for IMAP, got: {msg}"
    );

    // Reachable IMAP port + closed SMTP port.
    let state = Arc::new(Mutex::new(seed()));
    let (live_imap, _live_smtp) = serve(state).await;
    let mut half = account(live_imap, closed_smtp);
    half.smtp.as_mut().unwrap().tls = TlsMode::Starttls;
    let b = ImapBackend::connect(&half, PASSWORD).await.unwrap();
    let h = b.test().await;
    assert!(!h.ok, "closed SMTP port must fail test()");
    let h_msg = h.error.unwrap_or_default();
    assert!(
        h_msg.contains("not reachable") && h_msg.contains("Proton Mail Bridge"),
        "expected clear Bridge-not-reachable error for SMTP test(), got: {h_msg}"
    );
    let send_err = b
        .send(&Draft {
            to: vec![Address::new("bob@example.com")],
            subject: "Unreachable".into(),
            text: "hi".into(),
            ..Draft::default()
        })
        .await
        .unwrap_err();
    let s_msg = send_err.user_message();
    assert!(
        s_msg.contains("not reachable") && s_msg.contains("Proton Mail Bridge"),
        "expected clear Bridge-not-reachable error for SMTP send(), got: {s_msg}"
    );

    // Closed port in fingerprint probe.
    let probe_err = mail::tls::probe_cert_fingerprint(
        "127.0.0.1",
        closed_imap,
        TlsMode::Starttls,
        ProbeProtocol::Imap,
    )
    .await
    .unwrap_err();
    let p_msg = probe_err.user_message();
    assert!(
        p_msg.contains("not reachable") && p_msg.contains("Proton Mail Bridge"),
        "expected clear Bridge-not-reachable error for probe, got: {p_msg}"
    );
}
