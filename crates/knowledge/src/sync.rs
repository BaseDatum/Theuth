//! Bundle sync over the mesh (design doc 67 §5.2). On every `Connected` and
//! every `knowledge.sync_secs`, open `theuth/knowledge` to each peer and
//! exchange a manifest of HEAD — per concept path its blob id and the time
//! of the commit that last touched it, deletions included as tombstones —
//! then ship the files the other side lacks or has older. Received files
//! land as one commit `sync from <engine>`; the local `sync` then refreshes
//! the FTS rows and publishes the usual `KnowledgeChanged` events.
//!
//! Rules: disjoint files always merge; the same file changed on both sides →
//! the newer commit wins (tie: the higher blob id, so both sides agree), the
//! loser stays in history. Nothing is deleted because a peer lacks it — only
//! a peer's *deletion commit* newer than the local version removes a file.
//!
//! 185 B6: each side keeps, per peer, the last-agreed manifest (the *base*,
//! `<data_dir>/knowledge-sync/<peer>.json`: per path the blob and commit
//! seconds both sides held). A path only one side changed since the base
//! takes that side's version. A path both changed is a conflict: the side
//! whose manifest says `hub` wins when exactly one does; both claiming hub
//! (the heal window) leaves the path as each has it for the next sync;
//! neither (two nodes) is newest-wins. Without a base yet (the first
//! exchange with a peer) everything is newest-wins. Each side applies only
//! what its own rule gives the peer, so an older peer (no `hub`, no base)
//! cannot push a version this side's rule refuses. Tombstones are versions.
//!
//! Frames are `u32 LE length ‖ JSON` (the mesh pairing idiom), two messages
//! each way per exchange; the dialer speaks first at each step so neither
//! side writes while the other is not reading.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context as _;
use gix::ObjectId;
use replica::{ALPN_KNOWLEDGE, ByteStream, PeerEvent, PeerId, Transport};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::repo::{CommitChanges, Repo};
use crate::store::Knowledge;

/// How long the plugin waits for the mesh to register a transport before
/// giving up on sync for this process (a single engine has no mesh).
const TRANSPORT_WAIT: Duration = Duration::from_secs(120);
/// Largest frame accepted (a manifest or a batch of files).
const MAX_FRAME: u32 = 64 * 1024 * 1024;
/// Bounded I/O timeout for one sync step (open, send, or receive) so a hung peer cannot stall.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum peers synced concurrently by the periodic/event dialer.
const MAX_CONCURRENT_DIALS: usize = 4;

/// Per-(knowledge root, peer) lock so concurrent outbound dials and inbound accepts for the same
/// peer never race on `apply()` / `save_base()`.
fn peer_sync_lock(k: &Knowledge, peer: &PeerId) -> Arc<tokio::sync::Mutex<()>> {
    type PeerSyncLocks = HashMap<(PathBuf, PeerId), Arc<tokio::sync::Mutex<()>>>;
    static LOCKS: LazyLock<Mutex<PeerSyncLocks>> = LazyLock::new(Default::default);
    let mut map = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| Arc::strong_count(v) > 1);
    map.entry((k.root().to_path_buf(), peer.clone()))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// One path in a manifest: its blob at HEAD (`None` = deleted) and the Unix
/// seconds of the commit that last touched it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Blob id at HEAD; `None` = the path's last touch was a deletion.
    pub blob: Option<String>,
    /// Unix seconds of the commit that last touched the path.
    pub seconds: i64,
}

/// What each side says about its bundle.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Manifest {
    /// Full HEAD id; `None` while unborn.
    pub head: Option<String>,
    /// Root-relative `/` paths.
    pub files: BTreeMap<String, Entry>,
    /// 185 B6: the sender holds the hub lease (`false` from an older engine).
    #[serde(default)]
    pub hub: bool,
}

/// One file shipped; `bytes: None` = the sender's newer deletion.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    /// Root-relative `/` path.
    pub path: String,
    /// File contents; `None` = the sender's newer deletion.
    pub bytes: Option<Vec<u8>>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Msg {
    Manifest(Manifest),
    Files(Vec<File>),
}

/// Start syncing `k` with every peer: accept loop, a dial on each
/// `Connected` and every `sync_secs`. Returns at once; logs and gives up
/// when no transport appears within [`TRANSPORT_WAIT`].
pub fn start(k: Arc<Knowledge>, sync_secs: u64) {
    tokio::spawn(async move {
        let Some(t) = replica::transport_within(TRANSPORT_WAIT).await else {
            tracing::info!("knowledge: no mesh transport; bundle sync off");
            return;
        };
        let (k2, t2) = (k.clone(), t.clone());
        tokio::spawn(async move {
            loop {
                match t2.accept(ALPN_KNOWLEDGE).await {
                    Ok((peer, stream)) => {
                        let k = k2.clone();
                        tokio::spawn(async move {
                            if let Err(e) = exchange(&k, stream, &peer, false, mesh::is_hub()).await
                            {
                                tracing::warn!("knowledge sync from {peer}: {e:#}");
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!("knowledge: accept: {e:#}");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
        let mut events = t.subscribe();
        let mut tick = tokio::time::interval(Duration::from_secs(sync_secs.max(5)));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_DIALS));
        let inflight: Arc<Mutex<HashSet<PeerId>>> = Arc::new(Mutex::new(HashSet::new()));
        loop {
            let peers = tokio::select! {
                _ = tick.tick() => t.peers(),
                ev = events.recv() => match ev {
                    Ok(PeerEvent::Connected(p)) => vec![p],
                    Ok(PeerEvent::Disconnected(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => t.peers(),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
            };
            for peer in peers {
                {
                    let mut set = inflight.lock().unwrap_or_else(|e| e.into_inner());
                    if !set.insert(peer.clone()) {
                        continue;
                    }
                }
                let (k, t, sem, inflight) = (k.clone(), t.clone(), sem.clone(), inflight.clone());
                tokio::spawn(async move {
                    struct ClearOnDrop(Arc<Mutex<HashSet<PeerId>>>, PeerId);
                    impl Drop for ClearOnDrop {
                        fn drop(&mut self) {
                            self.0
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&self.1);
                        }
                    }
                    let _clear = ClearOnDrop(inflight, peer.clone());
                    let Ok(_permit) = sem.acquire_owned().await else {
                        return;
                    };
                    if let Err(e) = dial(&k, &t, &peer).await {
                        tracing::warn!("knowledge sync with {peer}: {e:#}");
                    }
                });
            }
        }
    });
}

/// One exchange with `peer` as the dialer.
pub async fn dial(k: &Arc<Knowledge>, t: &Arc<dyn Transport>, peer: &PeerId) -> anyhow::Result<()> {
    let stream = tokio::time::timeout(IO_TIMEOUT, t.open(peer, ALPN_KNOWLEDGE))
        .await
        .context("knowledge sync open timed out")??;
    exchange(k, stream, peer, true, mesh::is_hub()).await
}

/// The protocol on one stream: manifests both ways, then the files each side
/// needs, then apply. `dialer` speaks first at each step. `hub`: this engine
/// holds the hub lease (185 B6).
pub async fn exchange(
    k: &Arc<Knowledge>,
    mut stream: Box<dyn ByteStream>,
    peer: &PeerId,
    dialer: bool,
    hub: bool,
) -> anyhow::Result<()> {
    let lock = peer_sync_lock(k, peer);
    let _guard = lock.lock().await;
    let repo = k.repo.clone().context("no repository: sync unavailable")?;
    let mut mine = {
        let repo = repo.clone();
        tokio::task::spawn_blocking(move || manifest(&repo)).await??
    };
    mine.hub = hub;
    let theirs = tokio::time::timeout(IO_TIMEOUT, async {
        if dialer {
            send(&mut stream, &Msg::Manifest(mine.clone())).await?;
            recv_manifest(&mut stream).await
        } else {
            let m = recv_manifest(&mut stream).await?;
            send(&mut stream, &Msg::Manifest(mine.clone())).await?;
            Ok(m)
        }
    })
    .await
    .context("knowledge sync manifest exchange timed out")??;
    let base_path = base_path(k, peer);
    let base = load_base(&base_path);
    let plan = plan(&mine, &theirs, base.as_ref());
    for (path, c) in &plan.conflicts {
        tracing::info!("knowledge: {path} changed here and on {peer}: {}", c.says());
    }
    let for_them = {
        let (repo, mine, plan) = (repo.clone(), mine.clone(), plan.clone());
        tokio::task::spawn_blocking(move || files_for(&repo, &mine, &plan)).await??
    };
    let for_me = tokio::time::timeout(IO_TIMEOUT, async {
        if dialer {
            send(&mut stream, &Msg::Files(for_them)).await?;
            recv_files(&mut stream).await
        } else {
            let f = recv_files(&mut stream).await?;
            send(&mut stream, &Msg::Files(for_them)).await?;
            Ok(f)
        }
    })
    .await
    .context("knowledge sync file exchange timed out")??;
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.shutdown()).await;
    // 185 B6: only what this side's rule gives the peer (an older peer sends by newest-wins).
    let for_me: Vec<File> = for_me
        .into_iter()
        .filter(|f| plan.take.get(&f.path) == Some(&Take::Theirs))
        .collect();
    let applied: Vec<String> = for_me.iter().map(|f| f.path.clone()).collect();
    if !for_me.is_empty() {
        apply(k, &repo, for_me, peer).await?;
    }
    let next = next_base(base.unwrap_or_default(), &mine, &theirs, &plan, &applied);
    if let Err(e) = save_base(&base_path, &next) {
        tracing::warn!("knowledge: sync base for {peer} not saved: {e:#}");
    }
    Ok(())
}

/// 185 B6: which version of one path both sides end with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Take {
    /// This side's (sent to the peer).
    Mine,
    /// The peer's (applied here).
    Theirs,
    /// Each keeps its own for now: equal, or a conflict in the heal window.
    Keep,
}

/// 185 B6: how a conflict (a path both sides changed since the base) was decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conflict {
    /// Exactly one side claims hub; it wins.
    Hub { mine: bool },
    /// Both claim hub: left for the next sync.
    Deferred,
    /// Neither claims hub: the newer commit wins.
    Newest,
}

impl Conflict {
    fn says(self) -> &'static str {
        match self {
            Self::Hub { mine: true } => "this engine is the hub; its version wins",
            Self::Hub { mine: false } => "the peer is the hub; its version wins",
            Self::Deferred => "both claim the hub; each keeps its own until the next sync",
            Self::Newest => "no hub between the two; the newer version wins",
        }
    }
}

/// 185 B6: the decision per path differing between the manifests.
#[derive(Clone, Debug, Default)]
struct Plan {
    take: BTreeMap<String, Take>,
    conflicts: Vec<(String, Conflict)>,
}

/// 185 B6: the per-peer base. `agreed`: per path the version both sides
/// last held. `pending`: per path the blob this side sent (`None` = a
/// deletion) that the peer has not shown yet. A peer still showing the old
/// agreed blob never applied it (it dropped before applying): the old base
/// stands, so the path reads as this side's change and is sent again instead
/// of the old copy being taken for the peer's edit. A peer showing the sent
/// blob, or anything else, took it (and may have edited since): the sent
/// blob is the base.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Base {
    agreed: BTreeMap<String, Entry>,
    #[serde(default)]
    pending: BTreeMap<String, Option<String>>,
}

impl Base {
    /// The blob `path` stood at when both last agreed, given the peer now holds `theirs`.
    /// ponytail: a peer that dropped the send AND then edited its old copy reads as
    /// "took it, then edited" here while its own base still says the old blob: the
    /// bases stay crossed and the two versions can swap every tick (both kept in
    /// git). Fix: each manifest carries the blobs it applied from this peer.
    fn blob(&self, path: &str, theirs: Option<&Entry>) -> Option<Option<String>> {
        let old = self.agreed.get(path).map(|e| e.blob.clone());
        match self.pending.get(path) {
            Some(sent) if theirs.map(|t| t.blob.clone()) != old => Some(sent.clone()),
            _ => old,
        }
    }
}

/// 185 B6: decide every path the manifests differ on (see the module docs).
fn plan(mine: &Manifest, theirs: &Manifest, base: Option<&Base>) -> Plan {
    let blob = |e: Option<&Entry>| e.map(|e| e.blob.clone());
    let mut out = Plan::default();
    let paths: std::collections::BTreeSet<&String> =
        mine.files.keys().chain(theirs.files.keys()).collect();
    for path in paths {
        let (m, t) = (mine.files.get(path), theirs.files.get(path));
        // Equal, or no file on either side (a deletion against a path never had).
        if blob(m) == blob(t)
            || (m.and_then(|e| e.blob.as_ref()).is_none()
                && t.and_then(|e| e.blob.as_ref()).is_none())
        {
            continue;
        }
        let newest = match (m, t) {
            (_, Some(t)) if newer(t, m) => Take::Theirs,
            (Some(m), _) if newer(m, t) => Take::Mine,
            _ => Take::Keep,
        };
        let take = match base {
            None => newest,
            Some(base) => {
                let b = base.blob(path, t);
                match (blob(m) != b, blob(t) != b) {
                    (true, false) => Take::Mine,
                    (false, true) => Take::Theirs,
                    _ => {
                        let (c, take) = match (mine.hub, theirs.hub) {
                            (true, false) => (Conflict::Hub { mine: true }, Take::Mine),
                            (false, true) => (Conflict::Hub { mine: false }, Take::Theirs),
                            (true, true) => (Conflict::Deferred, Take::Keep),
                            (false, false) => (Conflict::Newest, newest),
                        };
                        out.conflicts.push((path.clone(), c));
                        take
                    }
                }
            }
        };
        out.take.insert(path.clone(), take);
    }
    out
}

/// 185 B6: the base after this exchange — every path both manifests agreed
/// on, and every path applied here, is agreed; a path sent stays pending
/// until the peer's next manifest shows it ([`Base`]).
fn next_base(
    mut base: Base,
    mine: &Manifest,
    theirs: &Manifest,
    plan: &Plan,
    applied: &[String],
) -> Base {
    for (path, t) in &theirs.files {
        let shown = base.pending.get(path).is_some_and(|sent| *sent == t.blob);
        let agreed = mine.files.get(path).is_some_and(|m| m.blob == t.blob);
        if shown || agreed {
            base.pending.remove(path);
            let e = if agreed {
                mine.files.get(path).unwrap_or(t)
            } else {
                t
            };
            base.agreed.insert(path.clone(), e.clone());
        }
    }
    for (path, take) in &plan.take {
        if *take == Take::Mine
            && let Some(m) = mine.files.get(path)
        {
            base.pending.insert(path.clone(), m.blob.clone());
        }
    }
    for path in applied {
        if let Some(t) = theirs.files.get(path) {
            base.pending.remove(path);
            base.agreed.insert(path.clone(), t.clone());
        }
    }
    base
}

/// `<data_dir>/knowledge-sync/<peer>.json`.
fn base_path(k: &Knowledge, peer: &PeerId) -> PathBuf {
    let name: String = peer
        .0
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    k.root()
        .parent()
        .unwrap_or_else(|| k.root())
        .join("knowledge-sync")
        .join(format!("{name}.json"))
}

/// The stored base; `None` before the first exchange (or unreadable: newest-wins once, then stored again).
fn load_base(path: &Path) -> Option<Base> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn save_base(path: &Path, base: &Base) -> anyhow::Result<()> {
    write_atomic(path, &serde_json::to_vec(base)?)
}

/// Per-repo cache of the most recently computed manifest keyed by HEAD OID.
/// A sync whose HEAD has not moved returns this and does no tree walk. A
/// moved HEAD overlays commits since the cached HEAD (`git log HEAD ^cached`)
/// instead of re-diffing every historical tree against the empty root.
static MANIFEST_CACHE: OnceLock<Mutex<HashMap<PathBuf, (String, Manifest)>>> = OnceLock::new();

/// One manifest rebuild at a time. Two peers exchanging the same HEAD must
/// not both walk history: the second waits, then hits the cache the first stored.
static MANIFEST_BUILD: OnceLock<Mutex<()>> = OnceLock::new();

#[cfg(test)]
static MANIFEST_REBUILDS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

/// HEAD's paths with the time of the commit that last touched each, and
/// tombstones for paths whose last touch was a deletion.
pub fn manifest(repo: &Repo) -> anyhow::Result<Manifest> {
    let _build = MANIFEST_BUILD
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    // A put during a cold walk must not throw the walk away: store it for the
    // HEAD it computed, then overlay only the commits that landed since.
    for _ in 0..8 {
        let Some(head) = repo.head_id()? else {
            return Ok(Manifest::default());
        };
        let head_str = head.to_string();
        let cache = MANIFEST_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let key = repo.root().to_path_buf();
        let cached = {
            let guard = cache.lock().unwrap_or_else(|p| p.into_inner());
            guard.get(&key).cloned()
        };
        if let Some((h, m)) = &cached
            && h == &head_str
        {
            return Ok(m.clone());
        }

        #[cfg(test)]
        {
            let counts = MANIFEST_REBUILDS.get_or_init(|| Mutex::new(HashMap::new()));
            *counts
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .entry(key.clone())
                .or_default() += 1;
        }

        let files = if let Some((old_head, old)) = &cached {
            let old_id = ObjectId::from_hex(old_head.as_bytes()).ok();
            if let Some(old_id) = old_id
                && repo.is_ancestor(old_id, head)?
            {
                apply_commits(old.files.clone(), repo.changes_hiding(head, Some(old_id))?)
            } else {
                apply_commits(BTreeMap::new(), repo.changes_from(head)?)
            }
        } else {
            apply_commits(BTreeMap::new(), repo.changes_from(head)?)
        };
        let out = Manifest {
            head: Some(head_str.clone()),
            files,
            hub: false,
        };
        {
            let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() >= 64 && !guard.contains_key(&key) {
                guard.clear();
            }
            guard.insert(key, (head_str.clone(), out.clone()));
        }
        let now = repo.head_id()?.map(|h| h.to_string());
        if now.as_deref() == Some(head_str.as_str()) {
            return Ok(out);
        }
    }
    // HEAD kept moving. One full walk of whatever it is now; the next call
    // incrementals from this result.
    let Some(head) = repo.head_id()? else {
        return Ok(Manifest::default());
    };
    let head_str = head.to_string();
    let key = repo.root().to_path_buf();
    let files = apply_commits(BTreeMap::new(), repo.changes_from(head)?);
    let out = Manifest {
        head: Some(head_str.clone()),
        files,
        hub: false,
    };
    let cache = MANIFEST_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    cache
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, (head_str, out.clone()));
    Ok(out)
}

/// Newest commit wins: the first time a path appears in `commits` (newest
/// first) replaces whatever the cached manifest said about it. Untouched
/// paths keep their cached last-touch, including tombstones.
fn apply_commits(
    mut files: BTreeMap<String, Entry>,
    commits: Vec<CommitChanges>,
) -> BTreeMap<String, Entry> {
    let mut seen = HashSet::new();
    for c in commits {
        for f in c.files {
            if seen.insert(f.loc.clone()) {
                files.insert(
                    f.loc,
                    Entry {
                        blob: f.after.map(|b| b.to_string()),
                        seconds: c.seconds,
                    },
                );
            }
        }
    }
    files
}

/// `theirs` beats `mine` for one path: newer commit, tie by blob id.
fn newer(theirs: &Entry, mine: Option<&Entry>) -> bool {
    match mine {
        None => theirs.blob.is_some(),
        Some(m) => theirs.blob != m.blob && (theirs.seconds, &theirs.blob) > (m.seconds, &m.blob),
    }
}

/// The files the peer takes from `mine`: every path [`plan`] gives this
/// side, except a deletion of a path the peer never had.
fn files_for(repo: &Repo, mine: &Manifest, plan: &Plan) -> anyhow::Result<Vec<File>> {
    let mut out = Vec::new();
    for (path, take) in &plan.take {
        let Some(e) = mine.files.get(path).filter(|_| *take == Take::Mine) else {
            continue;
        };
        let bytes = match &e.blob {
            Some(b) => Some(repo.blob(b.parse().map_err(|_| anyhow::anyhow!("bad blob id {b}"))?)?),
            None => None,
        };
        out.push(File {
            path: path.clone(),
            bytes,
        });
    }
    Ok(out)
}

/// Write the received files under the bundle root, commit them as
/// `sync from <peer>`, then let the store's `sync` refresh rows and publish.
///
/// ponytail: files are written outside the store's write lock; a local put
/// racing the same path in the same instant ends in whichever commit lands
/// second, both kept in history.
async fn apply(
    k: &Arc<Knowledge>,
    repo: &Arc<Repo>,
    files: Vec<File>,
    peer: &PeerId,
) -> anyhow::Result<()> {
    let root = k.root().to_path_buf();
    let message = format!("sync from {peer}");
    let n = files.len();
    let repo = repo.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let mut written = Vec::new();
        let mut removed = Vec::new();
        for f in files {
            let rel = PathBuf::from(&f.path);
            anyhow::ensure!(
                rel.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "refusing path {}",
                f.path
            );
            let full = root.join(&rel);
            match f.bytes {
                Some(bytes) => {
                    write_atomic(&full, &bytes)?;
                    written.push(rel);
                }
                None => {
                    match std::fs::remove_file(&full) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(e).with_context(|| format!("remove {}", full.display()));
                        }
                    }
                    removed.push(rel);
                }
            }
        }
        repo.commit(&written, &removed, &message)?;
        Ok(())
    })
    .await??;
    k.sync().await?;
    tracing::info!("knowledge: {n} files synced from {peer}");
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    platform::files::write_atomic(path, bytes).with_context(|| format!("write {}", path.display()))
}

async fn send(stream: &mut Box<dyn ByteStream>, msg: &Msg) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(msg)?;
    anyhow::ensure!(
        bytes.len() <= MAX_FRAME as usize,
        "frame too large: {} bytes",
        bytes.len()
    );
    stream
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}

async fn recv(stream: &mut Box<dyn ByteStream>) -> anyhow::Result<Msg> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len);
    anyhow::ensure!(len <= MAX_FRAME, "frame too large: {len} bytes");
    let mut buf = vec![0u8; len as usize];
    stream.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

async fn recv_manifest(stream: &mut Box<dyn ByteStream>) -> anyhow::Result<Manifest> {
    match recv(stream).await? {
        Msg::Manifest(m) => Ok(m),
        other => anyhow::bail!("expected a manifest, got {other:?}"),
    }
}

async fn recv_files(stream: &mut Box<dyn ByteStream>) -> anyhow::Result<Vec<File>> {
    match recv(stream).await? {
        Msg::Files(f) => Ok(f),
        other => anyhow::bail!("expected files, got {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Put, Source};

    /// Guard first in the tuple: it is declared first, so it drops last.
    async fn bundle() -> (tempfile::TempDir, Arc<Knowledge>) {
        let dir = crate::test_dir("ksync");
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let k = Knowledge::open(dir.path(), rt).await.unwrap();
        (dir, k)
    }

    fn put(id: &str, body: &str) -> Put {
        Put {
            id: id.into(),
            type_: "fact".into(),
            title: id.into(),
            description: None,
            tags: vec![],
            scope: None,
            body: body.into(),
            visibility: None,
            ..Put::default()
        }
    }

    /// One exchange over an in-memory duplex: `a` dials `b`; neither claims hub.
    async fn sync_pair(a: &Arc<Knowledge>, b: &Arc<Knowledge>) {
        sync_with(a, false, b, false).await;
    }

    /// How the other side names `k`: its bundle dir, so a reversed call keeps one base per pair.
    fn peer_name(k: &Knowledge) -> PeerId {
        let dir = k.root().parent().unwrap().file_name().unwrap();
        PeerId(dir.to_string_lossy().into_owned())
    }

    /// [`sync_pair`] with each side's hub claim.
    async fn sync_with(a: &Arc<Knowledge>, a_hub: bool, b: &Arc<Knowledge>, b_hub: bool) {
        let (sa, sb) = tokio::io::duplex(1 << 20);
        let (na, nb) = (peer_name(a), peer_name(b));
        let (ra, rb) = tokio::join!(
            exchange(a, Box::new(sa), &nb, true, a_hub),
            exchange(b, Box::new(sb), &na, false, b_hub),
        );
        ra.unwrap();
        rb.unwrap();
    }

    /// `a` dials `b`, receives `b`'s files and drops before applying them (a
    /// laptop going to sleep): `b` completes its side of the exchange.
    async fn dialer_drops_after_the_send(a: &Arc<Knowledge>, b: &Arc<Knowledge>, b_hub: bool) {
        let (sa, sb) = tokio::io::duplex(1 << 20);
        let mine = manifest(a.repo.as_ref().unwrap()).unwrap();
        let na = peer_name(a);
        let dialer = async move {
            let mut s: Box<dyn ByteStream> = Box::new(sa);
            send(&mut s, &Msg::Manifest(mine)).await.unwrap();
            recv_manifest(&mut s).await.unwrap();
            send(&mut s, &Msg::Files(Vec::new())).await.unwrap();
            let got = recv_files(&mut s).await.unwrap();
            assert!(!got.is_empty(), "the acceptor sent something");
        };
        let (_, rb) = tokio::join!(dialer, exchange(b, Box::new(sb), &na, false, b_hub));
        rb.unwrap();
    }

    async fn ids(k: &Arc<Knowledge>) -> Vec<String> {
        k.list(None, None, None, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect()
    }

    #[tokio::test]
    async fn two_bundles_converge_both_ways_and_deletions_travel() {
        let (_da, a) = bundle().await;
        let (db, b) = bundle().await;
        a.put(put("facts/only-a", "from a"), Source::User)
            .await
            .unwrap();
        b.put(put("facts/only-b", "from b"), Source::User)
            .await
            .unwrap();

        sync_pair(&a, &b).await;
        assert_eq!(ids(&a).await, ["facts/only-a", "facts/only-b"]);
        assert_eq!(ids(&b).await, ["facts/only-a", "facts/only-b"]);
        assert!(b.get("facts/only-a").await.unwrap().text.contains("from a"));
        let hist = b.history(Some("facts/only-a"), 10).await.unwrap();
        assert!(
            hist.changes[0]
                .message
                .starts_with("sync from theuth-ksync-")
        );

        // Nothing to do: a second exchange writes no commit.
        let head_b = b.repo.as_ref().unwrap().head_id().unwrap();
        sync_pair(&a, &b).await;
        assert_eq!(b.repo.as_ref().unwrap().head_id().unwrap(), head_b);

        // A deletion is a commit and travels; a missing file alone never deletes.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        a.delete("facts/only-b").await.unwrap();
        sync_pair(&a, &b).await;
        assert_eq!(ids(&b).await, ["facts/only-a"]);
        assert!(!db.path().join("facts/only-b.md").exists());
        // …and the deletion does not come back from B on the next round.
        sync_pair(&b, &a).await;
        assert_eq!(ids(&a).await, ["facts/only-a"]);
    }

    #[tokio::test]
    async fn conflicting_edit_newer_wins_and_history_keeps_both() {
        let (_da, a) = bundle().await;
        let (_db, b) = bundle().await;
        a.put(put("facts/shared", "v0"), Source::User)
            .await
            .unwrap();
        sync_pair(&a, &b).await;

        // Both edit; B a second later (commit times are whole seconds).
        a.put(put("facts/shared", "a wins? no"), Source::User)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        b.put(put("facts/shared", "b is newer"), Source::User)
            .await
            .unwrap();

        sync_pair(&a, &b).await;
        assert!(
            a.get("facts/shared")
                .await
                .unwrap()
                .text
                .contains("b is newer")
        );
        assert!(
            b.get("facts/shared")
                .await
                .unwrap()
                .text
                .contains("b is newer")
        );
        let hist = a.history(Some("facts/shared"), 10).await.unwrap();
        assert!(
            hist.changes[0]
                .message
                .starts_with("sync from theuth-ksync-")
        );
        let messages: Vec<&str> = hist.changes.iter().map(|c| c.message.as_str()).collect();
        assert!(messages.len() >= 3, "{messages:?}");
        let loser = a
            .revision(&hist.changes[1].commit, Some("facts/shared"))
            .await
            .unwrap();
        assert!(
            loser.files[0].diff.contains("a wins? no"),
            "the loser stays in history"
        );

        // Converged: the manifests agree and another round is a no-op.
        let ma = manifest(a.repo.as_ref().unwrap()).unwrap();
        let mb = manifest(b.repo.as_ref().unwrap()).unwrap();
        assert_eq!(
            ma.files["facts/shared.md"].blob,
            mb.files["facts/shared.md"].blob
        );
        let head_a = a.repo.as_ref().unwrap().head_id().unwrap();
        sync_pair(&b, &a).await;
        assert_eq!(a.repo.as_ref().unwrap().head_id().unwrap(), head_a);
    }

    async fn text(k: &Arc<Knowledge>, id: &str) -> Option<String> {
        k.get(id).await.ok().map(|c| c.text)
    }

    /// Two bundles that agree on `facts/shared` (v0): the base is recorded.
    async fn agreed() -> (
        tempfile::TempDir,
        Arc<Knowledge>,
        tempfile::TempDir,
        Arc<Knowledge>,
    ) {
        let (dh, hub) = bundle().await;
        let (dn, node) = bundle().await;
        hub.put(put("facts/shared", "v0"), Source::User)
            .await
            .unwrap();
        sync_with(&hub, true, &node, false).await;
        assert!(text(&node, "facts/shared").await.unwrap().contains("v0"));
        (dh, hub, dn, node)
    }

    /// 185 B6: a concept both sides changed after a partition — the hub's
    /// version wins on both, though the node's is newer; the node's stays
    /// in its history, and the next round changes nothing.
    #[tokio::test]
    async fn after_a_partition_the_hub_wins_a_real_conflict() {
        let (_dh, hub, _dn, node) = agreed().await;
        hub.put(put("facts/shared", "hub's edit"), Source::User)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        node.put(put("facts/shared", "node's newer edit"), Source::User)
            .await
            .unwrap();
        sync_with(&node, false, &hub, true).await;
        for k in [&hub, &node] {
            assert!(
                text(k, "facts/shared")
                    .await
                    .unwrap()
                    .contains("hub's edit")
            );
        }
        let hist = node.history(Some("facts/shared"), 10).await.unwrap();
        let loser = node
            .revision(&hist.changes[1].commit, Some("facts/shared"))
            .await
            .unwrap();
        assert!(
            loser.files[0].diff.contains("node's newer edit"),
            "the loser stays in history"
        );
        let head = node.repo.as_ref().unwrap().head_id().unwrap();
        sync_with(&hub, true, &node, false).await;
        assert_eq!(node.repo.as_ref().unwrap().head_id().unwrap(), head);
        // A deletion against an edit is a conflict like any other: the hub's edit comes back.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        hub.put(put("facts/shared", "hub again"), Source::User)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        node.delete("facts/shared").await.unwrap();
        sync_with(&node, false, &hub, true).await;
        for k in [&hub, &node] {
            assert!(text(k, "facts/shared").await.unwrap().contains("hub again"));
        }
    }

    /// 185 B6: a change only one side made since the base takes that side's
    /// version, even when that side is not the hub — the hub never reverts
    /// a node's edit it did not also change; a one-sided deletion travels too.
    #[tokio::test]
    async fn a_one_sided_change_wins_even_against_the_hub() {
        let (_dh, hub, _dn, node) = agreed().await;
        node.put(put("facts/shared", "node's edit"), Source::User)
            .await
            .unwrap();
        sync_with(&hub, true, &node, false).await;
        for k in [&hub, &node] {
            assert!(
                text(k, "facts/shared")
                    .await
                    .unwrap()
                    .contains("node's edit")
            );
        }
        tokio::time::sleep(Duration::from_millis(1100)).await;
        node.delete("facts/shared").await.unwrap();
        sync_with(&node, false, &hub, true).await;
        assert_eq!(text(&hub, "facts/shared").await, None);
    }

    /// 185 B6: in the heal window both sides still claim hub — the conflict
    /// waits (each keeps its own); once one side is the hub, it wins.
    #[tokio::test]
    async fn in_the_heal_window_the_conflict_waits_for_one_hub() {
        let (_dh, hub, _dn, node) = agreed().await;
        hub.put(put("facts/shared", "hub's edit"), Source::User)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        node.put(put("facts/shared", "node's edit"), Source::User)
            .await
            .unwrap();
        sync_with(&hub, true, &node, true).await;
        assert!(
            text(&hub, "facts/shared")
                .await
                .unwrap()
                .contains("hub's edit")
        );
        assert!(
            text(&node, "facts/shared")
                .await
                .unwrap()
                .contains("node's edit")
        );
        sync_with(&hub, true, &node, false).await;
        for k in [&hub, &node] {
            assert!(
                text(k, "facts/shared")
                    .await
                    .unwrap()
                    .contains("hub's edit")
            );
        }
    }

    /// R1 MUST 1: the acceptor sends its one-sided edit, the dialer drops
    /// before applying it. The acceptor does not count the dialer's old copy
    /// as the dialer's edit: the next rounds send the edit again, both end on
    /// it, and nothing flips back.
    #[tokio::test]
    async fn a_send_the_peer_never_applied_is_sent_again_not_reverted() {
        let (_dh, hub, _dn, node) = agreed().await;
        hub.put(put("facts/shared", "hub's edit"), Source::User)
            .await
            .unwrap();
        dialer_drops_after_the_send(&node, &hub, true).await;
        assert!(text(&node, "facts/shared").await.unwrap().contains("v0"));
        for _ in 0..2 {
            sync_with(&node, false, &hub, true).await;
            for k in [&hub, &node] {
                assert!(
                    text(k, "facts/shared")
                        .await
                        .unwrap()
                        .contains("hub's edit"),
                    "flipped"
                );
            }
        }
        let heads = || [&hub, &node].map(|k| k.repo.as_ref().unwrap().head_id().unwrap());
        let before = heads();
        sync_with(&hub, true, &node, false).await;
        assert_eq!(heads(), before, "settled");
    }

    #[tokio::test]
    async fn manifest_is_cached_by_head_oid_and_invalidates_on_commit() {
        let (_dir, k) = bundle().await;
        let repo = k.repo.as_ref().unwrap();
        let key = repo.root().to_path_buf();
        let rebuilds = || {
            MANIFEST_REBUILDS
                .get()
                .and_then(|m| m.lock().unwrap().get(&key).copied())
                .unwrap_or(0)
        };

        // Unborn HEAD returns empty manifest without caching.
        assert!(manifest(repo).unwrap().head.is_none());
        assert_eq!(rebuilds(), 0);

        k.put(put("facts/one", "first"), Source::User)
            .await
            .unwrap();
        let m1 = manifest(repo).unwrap();
        assert_eq!(rebuilds(), 1);
        assert!(m1.files.contains_key("facts/one.md"));

        // Repeated calls with unchanged HEAD hit the cache.
        let m2 = manifest(repo).unwrap();
        assert_eq!(rebuilds(), 1, "unchanged HEAD must hit manifest cache");
        assert_eq!(m1.head, m2.head);
        assert_eq!(m1.files, m2.files);

        // Moving HEAD recomputes the manifest once and updates the cache.
        k.put(put("facts/two", "second"), Source::User)
            .await
            .unwrap();
        let m3 = manifest(repo).unwrap();
        assert_eq!(rebuilds(), 2, "new HEAD must recompute manifest");
        assert_ne!(m3.head, m1.head);
        assert!(m3.files.contains_key("facts/two.md"));
        let _ = manifest(repo).unwrap();
        assert_eq!(rebuilds(), 2, "recomputed HEAD must be cached");
    }

    /// (a) A second manifest() with an unchanged HEAD does no tree diff.
    #[tokio::test]
    async fn unchanged_head_manifest_does_no_tree_diff() {
        let (_dir, k) = bundle().await;
        let repo = k.repo.as_ref().unwrap();
        k.put(put("facts/one", "first"), Source::User)
            .await
            .unwrap();
        repo.clear_tree_diff_bases();
        let m1 = manifest(repo).unwrap();
        let diffs = repo.tree_diff_bases().len();
        assert!(diffs >= 1, "cold manifest walks at least the root tree");
        let m2 = manifest(repo).unwrap();
        assert_eq!(
            repo.tree_diff_bases().len(),
            diffs,
            "unchanged HEAD must not tree-diff"
        );
        assert_eq!(m1.head, m2.head);
        assert_eq!(m1.files, m2.files);
    }

    /// (b) One new commit diffs against the previous HEAD, not the empty tree.
    #[tokio::test]
    async fn changed_head_manifest_diffs_from_previous_head() {
        let (_dir, k) = bundle().await;
        let repo = k.repo.as_ref().unwrap();
        k.put(put("facts/one", "first"), Source::User)
            .await
            .unwrap();
        let before = manifest(repo).unwrap();
        let prev = repo.head_id().unwrap().unwrap().to_string();
        let kept = before.files.get("facts/one.md").unwrap().clone();
        repo.clear_tree_diff_bases();
        k.put(put("facts/two", "second"), Source::User)
            .await
            .unwrap();
        let after = manifest(repo).unwrap();
        assert_eq!(
            repo.tree_diff_bases(),
            vec![Some(prev.clone())],
            "incremental diff base must be the previous HEAD"
        );
        assert_eq!(after.files.get("facts/one.md"), Some(&kept));
        assert!(after.files.contains_key("facts/two.md"));
        assert_ne!(after.head.as_deref(), Some(prev.as_str()));
    }
}
