//! IMAP (read) + SMTP (send) backend: Gmail, iCloud, Outlook.com, Proton Mail Bridge, Dovecot,
//! Stalwart, ... (CONTRACT.md §2, §3).
//!
//! - Transport: `async-imap` over tokio-rustls (implicit TLS or STARTTLS; `tls: none` and
//!   `accept_invalid_certs` only for loopback hosts, i.e. Proton Bridge), a small pool of
//!   signed-in connections that reconnects on demand ([`conn`]).
//! - Ids: mailbox id = folder path with `/` separators; message id
//!   `<mailbox path>:<uidvalidity>:<uid>`. A UIDVALIDITY change makes old ids `NotFound`.
//! - Reading uses `BODY.PEEK[]`, so nothing is marked read; MIME is parsed by mail-parser.
//! - Moving uses `UID MOVE`, else `UID COPY` + `\Deleted` + `UID EXPUNGE` (plain `EXPUNGE`
//!   without UIDPLUS). Delete moves to the special-use Trash folder and never expunges.
//! - Sending: mail-builder bytes over SMTP submission (lettre), then a copy is `APPEND`ed to
//!   Sent, except where the provider files one itself (Gmail, Outlook.com/Microsoft 365): there
//!   the server's copy is looked up first and only appended when it does not show up.
//! - `changes`: INBOX only. State `<uidvalidity>:<uidnext>` (new UIDs), plus `:<highestmodseq>`
//!   when the server has CONDSTORE (flag updates) and QRESYNC (`VANISHED` = destroyed).
//! - `auth: bearer` (XOAUTH2) is not supported yet: Gmail, iCloud and Outlook.com take app
//!   passwords (`auth: basic`).

mod compose;
mod conn;
mod parse;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_imap::types::{Flag, NameAttribute, UnsolicitedResponse};
use chrono::{DateTime, Utc};
use futures::TryStreamExt as _;

use crate::backend::{
    AccountHealth, Address, Changes, Draft, Filter, Listing, MailBackend, MailError, MailResult,
    MailboxInfo, Message, Page, Summary,
};
use crate::config::{AccountConfig, AccountKind, AuthKind};
use conn::{Conn, Endpoint, OP_TIMEOUT, Pool, imap_err};
use parse::{Fetched, format_id, parse_id, quote, search_string, uid_set};

/// How long the folder list is trusted before it is listed again.
const FOLDER_TTL: Duration = Duration::from_secs(300);
/// Bytes fetched per message for listings: headers plus the start of the body.
const SUMMARY_BYTES: u32 = 32 * 1024;
/// Most new INBOX UIDs reported by one `changes` call.
const MAX_CREATED: usize = 200;
/// Deepest result position `search` reaches across folders.
const MAX_SEARCH_DEPTH: usize = 1000;

const NO_BEARER: &str = "IMAP/SMTP accounts do not support `auth: bearer` (OAuth2 XOAUTH2) yet. \
Use an app password with `auth: basic`: Gmail, iCloud and Outlook.com issue app passwords in \
their account security settings; Proton Mail needs the Bridge app running and its bridge password.";

/// One selectable folder.
#[derive(Clone, Debug)]
struct Folder {
    /// The name on the wire (modified UTF-7, server delimiter).
    wire: String,
    info: MailboxInfo,
}

/// An IMAP/SMTP account.
pub struct ImapBackend {
    pool: Pool,
    smtp: compose::Smtp,
    from: Address,
    /// The SMTP host, for the provider-saves-Sent check.
    smtp_host: String,
    folders: tokio::sync::Mutex<Option<(Instant, Arc<Vec<Folder>>)>>,
}

/// Run `$body` (a future using `$c: &mut Conn`) on a pooled connection under [`OP_TIMEOUT`].
macro_rules! with_conn {
    ($self:ident, $c:ident => $body:expr) => {{
        let mut lease = $self.pool.lease().await?;
        let r = {
            let $c = lease.conn();
            tokio::time::timeout(OP_TIMEOUT, $body).await
        };
        lease.finish(r)
    }};
}

impl ImapBackend {
    /// Connect and sign in to `account.imap` with `password` (the resolved vault secret).
    pub async fn connect(account: &AccountConfig, password: &str) -> MailResult<Self> {
        if account.kind != AccountKind::Imap {
            return Err(MailError::Config(format!(
                "mail account `{}` is not kind imap",
                account.name
            )));
        }
        if account.auth == AuthKind::Bearer {
            return Err(MailError::Unsupported(NO_BEARER.into()));
        }
        let (Some(imap), Some(smtp)) = (&account.imap, &account.smtp) else {
            return Err(MailError::Config(format!(
                "mail account `{}`: kind imap needs `imap:` and `smtp:` blocks",
                account.name
            )));
        };
        let pin = account.tls_pin()?;
        let endpoint = Endpoint {
            host: imap.host.trim().to_owned(),
            port: imap.port,
            tls: imap.tls,
            accept_invalid_certs: imap.accept_invalid_certs,
            pin,
            login: account.login().to_owned(),
            password: password.to_owned(),
        };
        let smtp_client = compose::Smtp::new(smtp, pin, account.login(), password)?;
        let (session, caps) = conn::open(&endpoint).await?;
        tracing::debug!(target: "mail", server = %endpoint.server(), ?caps, "IMAP signed in");
        Ok(Self {
            pool: Pool::new(endpoint, session, caps),
            smtp: smtp_client,
            from: Address {
                name: account
                    .display_name
                    .clone()
                    .filter(|n| !n.trim().is_empty()),
                email: account.address.trim().to_owned(),
            },
            smtp_host: smtp.host.trim().to_ascii_lowercase(),
            folders: tokio::sync::Mutex::new(None),
        })
    }

    /// Providers that file a copy of SMTP-submitted mail in Sent themselves.
    fn provider_saves_sent(&self) -> bool {
        self.pool.caps().gmail
            || [
                "gmail.com",
                "googlemail.com",
                "office365.com",
                "outlook.com",
                "hotmail.com",
                "live.com",
            ]
            .iter()
            .any(|d| self.smtp_host == *d || self.smtp_host.ends_with(&format!(".{d}")))
    }

    // ---------------------------------------------------------------------------------------
    // Folders.

    async fn folders(&self, c: &mut Conn, refresh: bool) -> MailResult<Arc<Vec<Folder>>> {
        let mut cache = self.folders.lock().await;
        if !refresh
            && let Some((at, f)) = cache.as_ref()
            && at.elapsed() < FOLDER_TTL
        {
            return Ok(f.clone());
        }
        let names: Vec<_> = c
            .session
            .list(Some(""), Some("*"))
            .await
            .map_err(imap_err)?
            .try_collect()
            .await
            .map_err(imap_err)?;
        let mut out: Vec<Folder> = Vec::new();
        for n in &names {
            let attrs = n.attributes();
            if attrs.iter().any(|a| {
                matches!(a, NameAttribute::NoSelect)
                    || matches!(a, NameAttribute::Extension(e) if e.eq_ignore_ascii_case("\\NonExistent"))
            }) {
                continue;
            }
            let wire = n.name().to_owned();
            let decoded = parse::utf7_decode(&wire);
            let delim = n.delimiter().filter(|d| !d.is_empty());
            let (path, name) = match delim {
                Some(d) => (
                    if d == "/" {
                        decoded.clone()
                    } else {
                        decoded.replace(d, "/")
                    },
                    decoded.rsplit(d).next().unwrap_or(&decoded).to_owned(),
                ),
                None => (decoded.clone(), decoded.clone()),
            };
            let role = if wire.eq_ignore_ascii_case("INBOX") {
                Some("inbox")
            } else {
                parse::role_from_attrs(attrs)
            };
            out.push(Folder {
                wire,
                info: MailboxInfo {
                    id: path.clone(),
                    name,
                    path,
                    role: role.map(str::to_owned),
                    total: None,
                    unread: None,
                },
            });
        }
        // Servers without SPECIAL-USE: guess the missing roles from well-known names,
        // preferring shallow folders (`Sent` over `Archive/Sent`).
        for role in ["sent", "drafts", "trash", "junk", "archive"] {
            if out.iter().any(|f| f.info.role.as_deref() == Some(role)) {
                continue;
            }
            let guess = out
                .iter_mut()
                .filter(|f| {
                    f.info.role.is_none() && parse::role_from_name(&f.info.name) == Some(role)
                })
                .min_by_key(|f| f.info.path.matches('/').count());
            if let Some(f) = guess {
                f.info.role = Some(role.to_owned());
            }
        }
        out.sort_by(|a, b| {
            let inbox = |f: &Folder| f.info.role.as_deref() != Some("inbox");
            inbox(a)
                .cmp(&inbox(b))
                .then_with(|| a.info.path.to_lowercase().cmp(&b.info.path.to_lowercase()))
        });
        let out = Arc::new(out);
        *cache = Some((Instant::now(), out.clone()));
        Ok(out)
    }

    /// Resolve a mailbox argument: id (path), path, name, role (case-insensitive, that order),
    /// then the raw wire name. Lists again once on a miss.
    async fn resolve(&self, c: &mut Conn, arg: &str) -> MailResult<Folder> {
        let arg = arg.trim().trim_matches('/');
        for refresh in [false, true] {
            let folders = self.folders(c, refresh).await?;
            if let Some(f) = find_folder(&folders, arg) {
                return Ok(f.clone());
            }
        }
        let folders = self.folders(c, false).await?;
        let known: Vec<&str> = folders
            .iter()
            .map(|f| f.info.path.as_str())
            .take(40)
            .collect();
        Err(MailError::NotFound(format!(
            "mailbox `{arg}`; this account has: {}",
            known.join(", ")
        )))
    }

    async fn role_folder(&self, c: &mut Conn, role: &str) -> MailResult<Folder> {
        let folders = self.folders(c, false).await?;
        folders
            .iter()
            .find(|f| f.info.role.as_deref() == Some(role))
            .cloned()
            .ok_or_else(|| MailError::NotFound(format!("this account has no {role} folder")))
    }

    async fn mailboxes_on(&self, c: &mut Conn) -> MailResult<Vec<MailboxInfo>> {
        let folders = self.folders(c, true).await?;
        let mut out = Vec::with_capacity(folders.len());
        for f in folders.iter() {
            let mut info = f.info.clone();
            // One STATUS per folder; a folder that refuses it just has no counts.
            if let Ok(st) = c.session.status(&f.wire, "(MESSAGES UNSEEN)").await {
                info.total = Some(st.exists);
                info.unread = st.unseen;
            }
            out.push(info);
        }
        Ok(out)
    }

    // ---------------------------------------------------------------------------------------
    // Reading.

    /// SELECT the folder a message id names and check its UIDVALIDITY.
    async fn open_msg(&self, c: &mut Conn, r: &parse::MsgRef) -> MailResult<Folder> {
        let folder = self.resolve(c, &r.mailbox).await?;
        let mb = c.select(&folder.wire, false, false).await?;
        if mb.uid_validity.unwrap_or(0) != r.uidvalidity {
            return Err(MailError::NotFound(format!(
                "message {} (the mailbox `{}` was rebuilt on the server; list it again for new ids)",
                format_id(&r.mailbox, r.uidvalidity, r.uid),
                folder.info.path
            )));
        }
        Ok(folder)
    }

    async fn uid_search(&self, c: &mut Conn, criteria: &str, utf8: bool) -> MailResult<Vec<u32>> {
        let q = if utf8 {
            format!("CHARSET UTF-8 {criteria}")
        } else {
            criteria.to_owned()
        };
        let mut uids: Vec<u32> = c
            .session
            .uid_search(q)
            .await
            .map_err(imap_err)?
            .into_iter()
            .collect();
        uids.sort_unstable_by(|a, b| b.cmp(a));
        Ok(uids)
    }

    /// Summaries of `uids` in the selected folder, by UID.
    async fn summaries(
        &self,
        c: &mut Conn,
        folder: &Folder,
        uidvalidity: u32,
        uids: &[u32],
    ) -> MailResult<HashMap<u32, Summary>> {
        let mut out = HashMap::with_capacity(uids.len());
        if uids.is_empty() {
            return Ok(out);
        }
        let query = format!(
            "(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE BODY.PEEK[]<0.{SUMMARY_BYTES}>)"
        );
        let mut stream = c
            .session
            .uid_fetch(uid_set(uids), query)
            .await
            .map_err(imap_err)?;
        while let Some(f) = stream.try_next().await.map_err(imap_err)? {
            let Some(uid) = f.uid else { continue };
            let (seen, flagged) = flags(&f);
            let s = parse::summary(&Fetched {
                mailbox: &folder.info.id,
                uidvalidity,
                uid,
                seen,
                flagged,
                internal_date: f.internal_date().map(|d| d.with_timezone(&Utc)),
                size: f.size,
                has_attachment: f.bodystructure().map(parse::has_attachment),
                raw: f.body().unwrap_or_default(),
            });
            out.insert(uid, s);
        }
        Ok(out)
    }

    async fn list_on(
        &self,
        c: &mut Conn,
        mailbox: &str,
        filter: &Filter,
        page: &Page,
    ) -> MailResult<Listing> {
        let mailbox = if mailbox.trim().is_empty() {
            "inbox"
        } else {
            mailbox
        };
        let folder = self.resolve(c, mailbox).await?;
        let mb = c.select(&folder.wire, false, false).await?;
        let uv = mb.uid_validity.unwrap_or(0);
        let caps = self.pool.caps();
        let (criteria, utf8) = criteria(filter, caps.gmail, caps.literal_plus);
        let all = self.uid_search(c, &criteria, utf8).await?;
        let total = all.len() as u64;
        let mut candidates = all;
        if let Some(cur) = page
            .cursor
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            let below: u32 = cur.parse().map_err(|_| {
                MailError::Config(format!("cursor `{cur}` is not from this mailbox listing"))
            })?;
            candidates.retain(|u| *u < below);
        }
        let limit = page.limit.clamp(1, 100) as usize;
        let mut items = Vec::with_capacity(limit);
        let mut examined = 0usize;
        // Post-filters (exact dates, attachments) can drop items; read on, a bounded amount.
        'chunks: for chunk in candidates.chunks(limit).take(10) {
            let mut got = self.summaries(c, &folder, uv, chunk).await?;
            for uid in chunk {
                examined += 1;
                if let Some(s) = got.remove(uid)
                    && keep(&s, filter)
                {
                    items.push(s);
                    if items.len() == limit {
                        break 'chunks;
                    }
                }
            }
        }
        let next_cursor = (examined < candidates.len() && examined > 0)
            .then(|| candidates[examined - 1].to_string());
        Ok(Listing {
            items,
            next_cursor,
            total: Some(total),
        })
    }

    async fn search_on(&self, c: &mut Conn, query: &str, page: &Page) -> MailResult<Listing> {
        let query = query.trim();
        if query.is_empty() {
            return Err(MailError::Config("search needs a query".into()));
        }
        let caps = self.pool.caps();
        let offset: usize = match page
            .cursor
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            Some(cur) => cur.parse().map_err(|_| {
                MailError::Config(format!("cursor `{cur}` is not from this search"))
            })?,
            None => 0,
        };
        let limit = page.limit.clamp(1, 100) as usize;
        let depth = (offset + limit).min(MAX_SEARCH_DEPTH);
        let folders = self.folders(c, false).await?;
        let all_mail = folders
            .iter()
            .find(|f| f.info.role.as_deref() == Some("all"));
        // Gmail's All Mail holds every message once; elsewhere search each folder.
        let targets: Vec<&Folder> = match all_mail {
            Some(all) if caps.gmail => vec![all],
            _ => folders
                .iter()
                .filter(|f| f.info.role.as_deref() != Some("all"))
                .collect(),
        };
        let (s, utf8) = search_string(query, caps.literal_plus);
        let criteria = if caps.gmail {
            format!("X-GM-RAW {s}")
        } else {
            format!("TEXT {s}")
        };
        let mut total = 0u64;
        // (folder index, uidvalidity, uid, received)
        let mut hits: Vec<(usize, u32, u32, DateTime<Utc>)> = Vec::new();
        for (i, f) in targets.iter().enumerate() {
            let Ok(mb) = c.select(&f.wire, false, false).await else {
                continue;
            };
            let uv = mb.uid_validity.unwrap_or(0);
            let mut uids = self.uid_search(c, &criteria, utf8).await?;
            total += uids.len() as u64;
            uids.truncate(depth);
            if uids.is_empty() {
                continue;
            }
            let mut stream = c
                .session
                .uid_fetch(uid_set(&uids), "(UID INTERNALDATE)")
                .await
                .map_err(imap_err)?;
            while let Some(fe) = stream.try_next().await.map_err(imap_err)? {
                if let Some(uid) = fe.uid {
                    let at = fe
                        .internal_date()
                        .map_or(DateTime::<Utc>::MIN_UTC, |d| d.with_timezone(&Utc));
                    hits.push((i, uv, uid, at));
                }
            }
        }
        hits.sort_by(|a, b| b.3.cmp(&a.3).then(b.2.cmp(&a.2)));
        let page_hits: Vec<_> = hits.iter().skip(offset).take(limit).copied().collect();
        let mut by_folder: BTreeMap<usize, (u32, Vec<u32>)> = BTreeMap::new();
        for (i, uv, uid, _) in &page_hits {
            by_folder
                .entry(*i)
                .or_insert((*uv, Vec::new()))
                .1
                .push(*uid);
        }
        let mut got: HashMap<(usize, u32), Summary> = HashMap::new();
        for (i, (uv, uids)) in by_folder {
            let f = targets[i];
            c.select(&f.wire, false, false).await?;
            for (uid, s) in self.summaries(c, f, uv, &uids).await? {
                got.insert((i, uid), s);
            }
        }
        let items: Vec<Summary> = page_hits
            .iter()
            .filter_map(|(i, _, uid, _)| got.remove(&(*i, *uid)))
            .collect();
        let reached = offset + limit;
        let next_cursor =
            ((reached as u64) < total && reached < MAX_SEARCH_DEPTH).then(|| reached.to_string());
        Ok(Listing {
            items,
            next_cursor,
            total: Some(total),
        })
    }

    async fn fetch_full(
        &self,
        c: &mut Conn,
        id: &str,
    ) -> MailResult<(parse::MsgRef, Folder, FullFetch)> {
        let r = parse_id(id)?;
        let folder = self.open_msg(c, &r).await?;
        let mut stream = c
            .session
            .uid_fetch(
                r.uid.to_string(),
                "(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE BODY.PEEK[])",
            )
            .await
            .map_err(imap_err)?;
        let mut found = None;
        while let Some(f) = stream.try_next().await.map_err(imap_err)? {
            if f.uid == Some(r.uid) {
                let (seen, flagged) = flags(&f);
                found = Some(FullFetch {
                    seen,
                    flagged,
                    internal_date: f.internal_date().map(|d| d.with_timezone(&Utc)),
                    size: f.size,
                    has_attachment: f.bodystructure().map(parse::has_attachment),
                    raw: f.body().unwrap_or_default().to_vec(),
                });
            }
        }
        let found = found.ok_or_else(|| MailError::NotFound(format!("message {id}")))?;
        Ok((r, folder, found))
    }

    async fn get_on(&self, c: &mut Conn, id: &str) -> MailResult<Message> {
        let (r, folder, f) = self.fetch_full(c, id).await?;
        parse::message(&Fetched {
            mailbox: &folder.info.id,
            uidvalidity: r.uidvalidity,
            uid: r.uid,
            seen: f.seen,
            flagged: f.flagged,
            internal_date: f.internal_date,
            size: f.size,
            has_attachment: f.has_attachment,
            raw: &f.raw,
        })
    }

    async fn attachment_on(&self, c: &mut Conn, id: &str, part: &str) -> MailResult<Vec<u8>> {
        let (_, _, f) = self.fetch_full(c, id).await?;
        parse::part_bytes(&f.raw, part)
    }

    // ---------------------------------------------------------------------------------------
    // Changing.

    /// Ids grouped by (mailbox, uidvalidity), in first-seen order.
    fn group(ids: &[String]) -> MailResult<Vec<(parse::MsgRef, Vec<u32>)>> {
        let mut out: Vec<(parse::MsgRef, Vec<u32>)> = Vec::new();
        for id in ids {
            let r = parse_id(id)?;
            match out
                .iter_mut()
                .find(|(g, _)| g.mailbox == r.mailbox && g.uidvalidity == r.uidvalidity)
            {
                Some((_, uids)) => uids.push(r.uid),
                None => {
                    let uid = r.uid;
                    out.push((r, vec![uid]));
                }
            }
        }
        Ok(out)
    }

    async fn set_flags_on(
        &self,
        c: &mut Conn,
        ids: &[String],
        seen: Option<bool>,
        flagged: Option<bool>,
    ) -> MailResult<()> {
        let mut add = Vec::new();
        let mut remove = Vec::new();
        for (flag, v) in [("\\Seen", seen), ("\\Flagged", flagged)] {
            match v {
                Some(true) => add.push(flag),
                Some(false) => remove.push(flag),
                None => {}
            }
        }
        for (r, uids) in Self::group(ids)? {
            self.open_msg(c, &r).await?;
            let set = uid_set(&uids);
            for (op, list) in [("+", &add), ("-", &remove)] {
                if !list.is_empty() {
                    c.session
                        .run_command_and_check_ok(format!(
                            "UID STORE {set} {op}FLAGS.SILENT ({})",
                            list.join(" ")
                        ))
                        .await
                        .map_err(imap_err)?;
                }
            }
        }
        Ok(())
    }

    async fn move_on(&self, c: &mut Conn, ids: &[String], dest: &Folder) -> MailResult<()> {
        let caps = self.pool.caps();
        let target = quote(&dest.wire);
        for (r, uids) in Self::group(ids)? {
            let src = self.open_msg(c, &r).await?;
            if src.wire == dest.wire {
                continue;
            }
            let set = uid_set(&uids);
            if caps.mv {
                c.session
                    .run_command_and_check_ok(format!("UID MOVE {set} {target}"))
                    .await
                    .map_err(imap_err)?;
                continue;
            }
            c.session
                .run_command_and_check_ok(format!("UID COPY {set} {target}"))
                .await
                .map_err(imap_err)?;
            c.session
                .run_command_and_check_ok(format!("UID STORE {set} +FLAGS.SILENT (\\Deleted)"))
                .await
                .map_err(imap_err)?;
            let expunge = if caps.uidplus {
                format!("UID EXPUNGE {set}")
            } else {
                "EXPUNGE".to_owned()
            };
            c.session
                .run_command_and_check_ok(expunge)
                .await
                .map_err(imap_err)?;
        }
        Ok(())
    }

    async fn move_to_on(&self, c: &mut Conn, ids: &[String], mailbox: &str) -> MailResult<()> {
        let dest = self.resolve(c, mailbox).await?;
        self.move_on(c, ids, &dest).await
    }

    async fn delete_on(&self, c: &mut Conn, ids: &[String]) -> MailResult<()> {
        let trash = self.role_folder(c, "trash").await.map_err(|_| {
            MailError::NotFound(
                "this account has no Trash folder, and messages are never expunged; move them to another folder instead"
                    .into(),
            )
        })?;
        self.move_on(c, ids, &trash).await
    }

    /// The id of the message with `Message-ID: <message_id>` in `folder`, newest if several.
    /// Servers that index asynchronously (Stalwart) may need a moment, hence `tries`.
    async fn find_by_message_id(
        &self,
        c: &mut Conn,
        folder: &Folder,
        message_id: &str,
        tries: u32,
    ) -> MailResult<Option<String>> {
        for attempt in 0..tries {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let mb = c.select(&folder.wire, true, false).await?;
            // HEADER matches substrings: the bare id finds `<id>` whatever the server stored.
            let uids = self
                .uid_search(
                    c,
                    &format!("HEADER Message-ID {}", quote(message_id)),
                    false,
                )
                .await?;
            if let Some(uid) = uids.first() {
                return Ok(Some(format_id(
                    &folder.info.id,
                    mb.uid_validity.unwrap_or(0),
                    *uid,
                )));
            }
        }
        Ok(None)
    }

    /// File `bytes` in the `role` folder (unless the provider already did) and return its id.
    async fn store_copy(
        &self,
        c: &mut Conn,
        role: &str,
        message_id: &str,
        bytes: &[u8],
        flags: &str,
        provider_files_it: bool,
    ) -> MailResult<String> {
        let folder = self.role_folder(c, role).await?;
        if provider_files_it
            && let Some(id) = self.find_by_message_id(c, &folder, message_id, 6).await?
        {
            return Ok(id);
        }
        if let Some((uidvalidity, uid)) = c.append(&folder.wire, flags, bytes).await? {
            return Ok(format_id(&folder.info.id, uidvalidity, uid));
        }
        self.find_by_message_id(c, &folder, message_id, 5)
            .await?
            .ok_or_else(|| {
                MailError::Protocol(format!(
                    "the copy in {} cannot be found after APPEND",
                    folder.info.path
                ))
            })
    }

    // ---------------------------------------------------------------------------------------
    // Changes.

    async fn changes_on(&self, c: &mut Conn, since: Option<&str>) -> MailResult<Changes> {
        let caps = self.pool.caps();
        let inbox = self.role_folder(c, "inbox").await?;
        let mb = c.select(&inbox.wire, true, caps.condstore).await?;
        let uv = mb.uid_validity.unwrap_or(0);
        let next = match mb.uid_next {
            Some(n) => n,
            None => self
                .uid_search(c, "ALL", false)
                .await?
                .first()
                .map_or(1, |u| u + 1),
        };
        let modseq = mb.highest_modseq.filter(|_| caps.condstore);
        let Some(since) = since else {
            return Ok(Changes {
                new_state: state(uv, next, modseq),
                ..Changes::default()
            });
        };
        let (old_uv, old_next, old_modseq) = parse_state(since)?;
        if old_uv != uv {
            return Err(MailError::Protocol(
                "cannotCalculateChanges: the INBOX UIDVALIDITY changed; re-baseline".into(),
            ));
        }
        let mut created: Vec<u32> = Vec::new();
        if next > old_next {
            created = self
                .uid_search(c, &format!("UID {old_next}:*"), false)
                .await?;
            created.retain(|u| *u >= old_next);
            created.sort_unstable();
        }
        let has_more = created.len() > MAX_CREATED;
        created.truncate(MAX_CREATED);
        let new_next = if has_more {
            created.last().map_or(next, |u| u + 1)
        } else {
            next.max(old_next)
        };
        let mut updated = Vec::new();
        let mut destroyed = Vec::new();
        if let (Some(old), Some(now)) = (old_modseq, modseq)
            && now > old
            && old_next > 1
        {
            c.drain_unsolicited();
            let vanished = if caps.qresync { " VANISHED" } else { "" };
            {
                let mut stream = c
                    .session
                    .uid_fetch(
                        format!("1:{}", old_next - 1),
                        format!("(UID FLAGS) (CHANGEDSINCE {old}{vanished})"),
                    )
                    .await
                    .map_err(imap_err)?;
                while let Some(f) = stream.try_next().await.map_err(imap_err)? {
                    if let Some(uid) = f.uid.filter(|u| *u < old_next) {
                        updated.push(uid);
                    }
                }
            }
            for u in c.drain_unsolicited() {
                if let UnsolicitedResponse::Other(resp) = u
                    && let async_imap::imap_proto::Response::Vanished { uids, .. } = resp.parsed()
                {
                    for range in uids {
                        destroyed.extend(range.clone().filter(|u| *u < old_next).take(10_000));
                    }
                }
            }
        }
        let new_modseq = if has_more {
            old_modseq
        } else {
            modseq.or(old_modseq)
        };
        let ids = |v: Vec<u32>| {
            v.into_iter()
                .map(|u| format_id(&inbox.info.id, uv, u))
                .collect()
        };
        Ok(Changes {
            created: ids(created),
            updated: ids(updated),
            destroyed: ids(destroyed),
            new_state: state(uv, new_next, new_modseq),
            has_more,
        })
    }
}

/// What a full `UID FETCH` returned.
struct FullFetch {
    seen: bool,
    flagged: bool,
    internal_date: Option<DateTime<Utc>>,
    size: Option<u32>,
    has_attachment: Option<bool>,
    raw: Vec<u8>,
}

fn flags(f: &async_imap::types::Fetch) -> (bool, bool) {
    let mut seen = false;
    let mut flagged = false;
    for fl in f.flags() {
        match fl {
            Flag::Seen => seen = true,
            Flag::Flagged => flagged = true,
            _ => {}
        }
    }
    (seen, flagged)
}

fn find_folder<'f>(folders: &'f [Folder], arg: &str) -> Option<&'f Folder> {
    let eq = |a: &str| a.eq_ignore_ascii_case(arg);
    folders
        .iter()
        .find(|f| f.info.id == arg)
        .or_else(|| folders.iter().find(|f| eq(&f.info.path)))
        .or_else(|| folders.iter().find(|f| eq(&f.info.name)))
        .or_else(|| {
            folders
                .iter()
                .find(|f| f.info.role.as_deref().is_some_and(eq))
        })
        .or_else(|| folders.iter().find(|f| f.wire == arg))
}

/// SEARCH criteria for a [`Filter`] (dates widened by a day; [`keep`] applies them exactly).
fn criteria(filter: &Filter, gmail: bool, literal_plus: bool) -> (String, bool) {
    let mut parts = Vec::new();
    let mut utf8 = false;
    match filter.unread {
        Some(true) => parts.push("UNSEEN".to_owned()),
        Some(false) => parts.push("SEEN".to_owned()),
        None => {}
    }
    if let Some(from) = filter
        .from
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        let (s, u) = search_string(from, literal_plus);
        utf8 |= u;
        parts.push(format!("FROM {s}"));
    }
    if let Some(since) = filter.since {
        parts.push(format!(
            "SINCE {}",
            parse::imap_date(since.date_naive() - chrono::Days::new(1))
        ));
    }
    if let Some(until) = filter.until {
        parts.push(format!(
            "BEFORE {}",
            parse::imap_date(until.date_naive() + chrono::Days::new(2))
        ));
    }
    if filter.has_attachment == Some(true) {
        parts.push(if gmail {
            "X-GM-RAW \"has:attachment\"".to_owned()
        } else {
            "HEADER Content-Type \"multipart/mixed\"".to_owned()
        });
    }
    if parts.is_empty() {
        parts.push("ALL".to_owned());
    }
    (parts.join(" "), utf8)
}

/// The exact part of a [`Filter`] that SEARCH only approximates.
fn keep(s: &Summary, filter: &Filter) -> bool {
    filter.since.is_none_or(|t| s.received_at >= t)
        && filter.until.is_none_or(|t| s.received_at <= t)
        && filter.has_attachment.is_none_or(|h| s.has_attachment == h)
}

fn state(uidvalidity: u32, uidnext: u32, modseq: Option<u64>) -> String {
    match modseq {
        Some(m) => format!("{uidvalidity}:{uidnext}:{m}"),
        None => format!("{uidvalidity}:{uidnext}"),
    }
}

fn parse_state(s: &str) -> MailResult<(u32, u32, Option<u64>)> {
    let bad = || {
        MailError::Protocol(format!(
            "cannotCalculateChanges: `{s}` is not an IMAP state of this backend"
        ))
    };
    let mut it = s.trim().split(':');
    let uv = it.next().and_then(|x| x.parse().ok()).ok_or_else(bad)?;
    let next = it.next().and_then(|x| x.parse().ok()).ok_or_else(bad)?;
    let modseq = match it.next() {
        Some(m) => Some(m.parse().map_err(|_| bad())?),
        None => None,
    };
    if it.next().is_some() {
        return Err(bad());
    }
    Ok((uv, next, modseq))
}

#[async_trait::async_trait]
impl MailBackend for ImapBackend {
    fn kind(&self) -> AccountKind {
        AccountKind::Imap
    }

    async fn mailboxes(&self) -> MailResult<Vec<MailboxInfo>> {
        with_conn!(self, c => self.mailboxes_on(c))
    }

    async fn list(&self, mailbox: &str, filter: &Filter, page: &Page) -> MailResult<Listing> {
        with_conn!(self, c => self.list_on(c, mailbox, filter, page))
    }

    async fn search(&self, query: &str, page: &Page) -> MailResult<Listing> {
        with_conn!(self, c => self.search_on(c, query, page))
    }

    async fn get(&self, id: &str) -> MailResult<Message> {
        with_conn!(self, c => self.get_on(c, id))
    }

    async fn attachment(&self, id: &str, part: &str) -> MailResult<Vec<u8>> {
        with_conn!(self, c => self.attachment_on(c, id, part))
    }

    async fn send(&self, draft: &Draft) -> MailResult<String> {
        let composed = compose::compose(&self.from, draft).await?;
        self.smtp
            .send(&self.from.email, draft, &composed.wire)
            .await?;
        let auto = self.provider_saves_sent();
        let mid = composed.message_id.clone();
        let filed: MailResult<String> = with_conn!(self, c => self.store_copy(c, "sent", &mid, &composed.stored, "(\\Seen)", auto));
        // The message is out; never report failure (the caller would send it again).
        Ok(filed.unwrap_or_else(|e| {
            tracing::warn!(target: "mail", "sent, but no copy could be filed in Sent: {e}");
            format!("<{mid}>")
        }))
    }

    async fn save_draft(&self, draft: &Draft) -> MailResult<String> {
        let composed = compose::compose(&self.from, draft).await?;
        let mid = composed.message_id.clone();
        with_conn!(self, c => self.store_copy(c, "drafts", &mid, &composed.stored, "(\\Seen \\Draft)", false))
    }

    async fn move_to(&self, ids: &[String], mailbox: &str) -> MailResult<()> {
        with_conn!(self, c => self.move_to_on(c, ids, mailbox))
    }

    async fn set_flags(
        &self,
        ids: &[String],
        seen: Option<bool>,
        flagged: Option<bool>,
    ) -> MailResult<()> {
        if seen.is_none() && flagged.is_none() {
            return Ok(());
        }
        with_conn!(self, c => self.set_flags_on(c, ids, seen, flagged))
    }

    async fn delete(&self, ids: &[String]) -> MailResult<()> {
        with_conn!(self, c => self.delete_on(c, ids))
    }

    async fn changes(&self, since_state: Option<&str>) -> MailResult<Changes> {
        with_conn!(self, c => self.changes_on(c, since_state))
    }

    async fn test(&self) -> AccountHealth {
        let server = self.pool.endpoint().server();
        let listed: MailResult<usize> =
            async { with_conn!(self, c => async { Ok(self.folders(c, true).await?.len()) }) }.await;
        let count = match listed {
            Ok(n) => n,
            Err(e) => return AccountHealth::failed(AccountKind::Imap, server, &e),
        };
        if let Err(e) = self.smtp.check().await {
            let mut h = AccountHealth::failed(AccountKind::Imap, server, &e);
            h.mailboxes = u32::try_from(count).unwrap_or(u32::MAX);
            return h;
        }
        AccountHealth {
            ok: true,
            kind: AccountKind::Imap,
            server,
            mailboxes: u32::try_from(count).unwrap_or(u32::MAX),
            error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn folder(path: &str, role: Option<&str>) -> Folder {
        Folder {
            wire: path.replace('/', "."),
            info: MailboxInfo {
                id: path.into(),
                name: path.rsplit('/').next().unwrap().into(),
                path: path.into(),
                role: role.map(str::to_owned),
                total: None,
                unread: None,
            },
        }
    }

    #[test]
    fn resolves_id_path_name_role_then_wire() {
        let fs = vec![
            folder("INBOX", Some("inbox")),
            folder("Archive", Some("archive")),
            folder("Archive/2026", None),
            folder("Projects/Sent", None),
            folder("Sent Items", Some("sent")),
        ];
        assert_eq!(find_folder(&fs, "inbox").unwrap().info.id, "INBOX");
        assert_eq!(
            find_folder(&fs, "archive/2026").unwrap().info.id,
            "Archive/2026"
        );
        assert_eq!(find_folder(&fs, "2026").unwrap().info.id, "Archive/2026");
        assert_eq!(
            find_folder(&fs, "SENT").unwrap().info.id,
            "Projects/Sent",
            "name before role"
        );
        assert_eq!(
            find_folder(&fs, "sent items").unwrap().info.id,
            "Sent Items"
        );
        assert_eq!(
            find_folder(&fs, "Archive.2026").unwrap().info.id,
            "Archive/2026",
            "wire name last"
        );
        assert!(find_folder(&fs, "Nope").is_none());
    }

    #[test]
    fn builds_search_criteria() {
        let f = Filter {
            unread: Some(true),
            from: Some("Zoë".into()),
            since: Some(Utc.with_ymd_and_hms(2026, 12, 10, 8, 0, 0).unwrap()),
            until: Some(Utc.with_ymd_and_hms(2026, 12, 12, 8, 0, 0).unwrap()),
            has_attachment: Some(true),
        };
        let (c, utf8) = criteria(&f, false, true);
        assert_eq!(
            c,
            "UNSEEN FROM {4+}\r\nZoë SINCE 09-Dec-2026 BEFORE 14-Dec-2026 HEADER Content-Type \"multipart/mixed\""
        );
        assert!(utf8);
        assert_eq!(
            criteria(&Filter::default(), false, false),
            ("ALL".into(), false)
        );
        assert_eq!(
            criteria(
                &Filter {
                    has_attachment: Some(true),
                    unread: Some(false),
                    ..Filter::default()
                },
                true,
                false
            )
            .0,
            "SEEN X-GM-RAW \"has:attachment\""
        );
    }

    #[test]
    fn post_filter_is_exact() {
        let at = Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
        let s = Summary {
            id: "INBOX:1:1".into(),
            thread_id: None,
            mailbox_ids: vec![],
            from: vec![],
            to: vec![],
            subject: String::new(),
            received_at: at,
            preview: String::new(),
            seen: false,
            flagged: false,
            has_attachment: false,
            size: 0,
        };
        assert!(keep(&s, &Filter::default()));
        assert!(!keep(
            &s,
            &Filter {
                since: Some(at + chrono::Duration::seconds(1)),
                ..Filter::default()
            }
        ));
        assert!(keep(
            &s,
            &Filter {
                until: Some(at),
                ..Filter::default()
            }
        ));
        assert!(!keep(
            &s,
            &Filter {
                has_attachment: Some(true),
                ..Filter::default()
            }
        ));
    }

    #[test]
    fn change_states_round_trip_and_reject_garbage() {
        assert_eq!(parse_state(&state(7, 42, None)).unwrap(), (7, 42, None));
        assert_eq!(
            parse_state(&state(7, 42, Some(9001))).unwrap(),
            (7, 42, Some(9001))
        );
        for bad in ["", "abc", "1", "1:2:x", "1:2:3:4", "Sa1b2"] {
            let e = parse_state(bad).unwrap_err();
            assert!(
                e.to_string().contains("cannotCalculateChanges"),
                "{bad}: {e}"
            );
        }
    }

    #[tokio::test]
    async fn bearer_auth_is_a_clear_error() {
        let a = AccountConfig {
            name: "g".into(),
            address: "me@gmail.com".into(),
            display_name: None,
            kind: AccountKind::Imap,
            jmap: None,
            imap: Some(crate::config::ImapConfig {
                host: "imap.gmail.com".into(),
                port: 993,
                tls: crate::config::TlsMode::Tls,
                accept_invalid_certs: false,
            }),
            smtp: Some(crate::config::SmtpConfig {
                host: "smtp.gmail.com".into(),
                port: 465,
                tls: crate::config::TlsMode::Tls,
                accept_invalid_certs: false,
            }),
            tls: None,
            username: None,
            password: "{{secret:g}}".into(),
            auth: AuthKind::Bearer,
            watch: None,
        };
        let Err(MailError::Unsupported(m)) = ImapBackend::connect(&a, "token").await else {
            panic!("bearer must be refused before connecting");
        };
        assert!(m.contains("app password"));
    }

    /// A refused TCP connection is a network error, not a hang.
    #[tokio::test]
    async fn unreachable_server_is_a_network_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let ep = Endpoint {
            host: "127.0.0.1".into(),
            port,
            tls: crate::config::TlsMode::None,
            accept_invalid_certs: false,
            pin: None,
            login: "u".into(),
            password: "p".into(),
        };
        assert!(matches!(conn::open(&ep).await, Err(MailError::Network(_))));
    }
}
