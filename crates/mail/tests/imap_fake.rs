//! The IMAP/SMTP backend against an in-process scripted IMAP server and SMTP sink: sign-in,
//! folders and roles, listing and paging, PEEK reads, flags, move, delete-to-Trash, changes,
//! send with the Sent copy, drafts, search, attachments, stale ids.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use mail::config::{ImapConfig, SmtpConfig};
use mail::imap::ImapBackend;
use mail::{
    AccountConfig, AccountKind, Address, AuthKind, Draft, Filter, MailBackend, MailError, Page,
    TlsMode,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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

async fn imap_session(stream: TcpStream, state: Arc<Mutex<State>>) {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    w.write_all(b"* OK [CAPABILITY IMAP4rev1] fake ready\r\n")
        .await
        .unwrap();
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
                w.write_all(b"+ go ahead\r\n").await.unwrap();
            }
            literal = vec![0; n];
            r.read_exact(&mut literal).await.unwrap();
            let mut rest = String::new();
            r.read_line(&mut rest).await.unwrap();
            let text = String::from_utf8_lossy(&literal).into_owned();
            line = format!("{}\"{}\"{}", &line[..open], text, rest.trim_end());
        }
        let (tag, cmd) = line.split_once(' ').unwrap();
        let tag = tag.to_owned();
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
                                m.uid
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
        if w.write_all(out.as_bytes()).await.is_err() {
            return;
        }
    }
}

async fn smtp_session(stream: TcpStream, state: Arc<Mutex<State>>) {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let upper = line.to_ascii_uppercase();
        let reply: &[u8] = if upper.starts_with("EHLO") {
            b"250-fake\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME\r\n"
        } else if upper.starts_with("AUTH") {
            b"235 ok\r\n"
        } else if upper.starts_with("DATA") {
            w.write_all(b"354 go\r\n").await.unwrap();
            let mut data = String::new();
            loop {
                let mut l = String::new();
                r.read_line(&mut l).await.unwrap();
                if l == ".\r\n" {
                    break;
                }
                data.push_str(&l);
            }
            state.lock().unwrap().smtp.push(data);
            b"250 queued\r\n"
        } else if upper.starts_with("QUIT") {
            let _ = w.write_all(b"221 bye\r\n").await;
            return;
        } else {
            b"250 ok\r\n"
        };
        w.write_all(reply).await.unwrap();
    }
}

async fn serve(state: Arc<Mutex<State>>) -> (u16, u16) {
    let imap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let smtp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = (
        imap.local_addr().unwrap().port(),
        smtp.local_addr().unwrap().port(),
    );
    let s = state.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = imap.accept().await {
            tokio::spawn(imap_session(c, s.clone()));
        }
    });
    tokio::spawn(async move {
        while let Ok((c, _)) = smtp.accept().await {
            tokio::spawn(smtp_session(c, state.clone()));
        }
    });
    ports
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
