//! The secrets hook (37 §3.4): where `{{secret:NAME}}` / `{{secret:NAME:-N}}`
//! placeholders in tool arguments become values, and where values in tool
//! output become placeholders again.
//!
//! The vault itself lives in the `secrets` plugin, above this crate; it calls
//! [`install`] once at start. Until then, and when the plugin is off, every
//! function here is the identity. A process global rather than a message
//! because the readers — the registry, jobs, `mcp::expand` and the python
//! bridge — are four actors across two crates sharing one immutable handle set
//! once at start, and a registration message to each would be four edges and
//! a race with the first tool call; `tracing::subscriber::set_global_default`
//! is the shape.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::{Arc, LazyLock, OnceLock};

use futures::future::BoxFuture;
use regex::Regex;
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::ToolOutput;

/// Regex source for a `{{secret:…}}` placeholder (221 §3.1).
/// External: group 1 = backend, group 2 = `CONN/REF`, group 3 = `#KEY`.
/// Local: group 4 = name. Both: group 5 = versions back (`1..=4`).
pub const PLACEHOLDER: &str = r"\{\{secret:(?:([A-Za-z0-9_.\-]+)/([A-Za-z0-9/_+=.@\-]{1,600}?)(?:#([^}]{1,128}?))?|([A-Za-z0-9_.\-]+))(?::-([1-4]))?\}\}";

/// Compiled [`PLACEHOLDER`] regex.
pub fn placeholder_re() -> &'static Regex {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(PLACEHOLDER).expect("PLACEHOLDER is a valid regex"));
    &RE
}

/// One unescaped `{{secret:…}}` placeholder extracted from text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Placeholder {
    /// Local vault secret (`{{secret:NAME}}` or `{{secret:NAME:-N}}`).
    Local {
        /// Secret name.
        name: String,
        /// Versions back (`0` = current, `1..=4` = historical).
        back: u8,
    },
    /// External backend reference (`{{secret:<backend>/<conn>/<id>[#key][:-N]}}`).
    External {
        /// Backend namespace (`aws`, `bw`, or another prefix).
        backend: String,
        /// Connection name (the segment before the first `/` in `rest`), if present and non-empty.
        conn: Option<String>,
        /// Everything after `<backend>/` (excluding `#key` and `:-N`).
        rest: String,
    },
}

/// Parse every unescaped `{{secret:…}}` placeholder in `text`, in order (`\{{secret:…}}` is ignored).
pub fn placeholders(text: &str) -> Vec<Placeholder> {
    if !text.contains("{{secret:") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for c in placeholder_re().captures_iter(text) {
        let Some(m) = c.get(0) else {
            continue;
        };
        if m.start() > 0 && text.as_bytes()[m.start() - 1] == b'\\' {
            continue;
        }
        if let (Some(backend), Some(rest)) = (c.get(1), c.get(2)) {
            let rest_str = rest.as_str();
            let conn = rest_str
                .split_once('/')
                .filter(|(conn, id)| !conn.is_empty() && !id.is_empty())
                .map(|(conn, _)| conn.to_owned());
            out.push(Placeholder::External {
                backend: backend.as_str().to_owned(),
                conn,
                rest: rest_str.to_owned(),
            });
        } else if let Some(name) = c.get(4) {
            let back = c.get(5).map_or(0, |v| v.as_str().parse().unwrap_or(0));
            out.push(Placeholder::Local {
                name: name.as_str().to_owned(),
                back,
            });
        }
    }
    out
}

/// Where a secret read comes from (vault or an external secret manager).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SecretSourceKind {
    /// Local encrypted vault.
    Vault,
    /// Bitwarden connection.
    Bw,
    /// AWS Secrets Manager connection.
    Aws,
    /// Any other external backend.
    External,
}

/// Metadata identifying one secret read by a tool call (never carries a value or length).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretReadRef {
    /// Canonical deduplication key: `"vault:<name>"`, `"aws/<conn>/<name>"`, or `"bw/<conn>/<item-id>"`.
    pub id: String,
    /// Human-readable chip label.
    pub label: String,
    /// Secret store kind.
    pub source: SecretSourceKind,
    /// Connection name for external secrets; `None` (`null` on the wire) for vault secrets.
    #[serde(default)]
    pub conn: Option<String>,
}

/// 221 §3.3: which way a call uses an external connection. Each is one always-ask entry per
/// connection, `secret:<backend>/<conn>:<dir>` (D6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// A placeholder expands its value, or a tool reads metadata.
    Read,
    /// A value is created or replaced in the manager.
    Write,
    /// An entry is deleted (D13).
    Delete,
    /// A Bitwarden Send hands a secret out (§12).
    Send,
}

impl Direction {
    /// The directions a `backend` has: `send` is Bitwarden's only.
    pub fn of(backend: &str) -> &'static [Direction] {
        if backend == "bw" {
            &[Self::Read, Self::Write, Self::Delete, Self::Send]
        } else {
            &[Self::Read, Self::Write, Self::Delete]
        }
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::Send => "send",
        })
    }
}

/// One external connection a call touches, and how (221 §3.3).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExternalAccess {
    /// `aws` | `bw`.
    pub backend: &'static str,
    /// The connection name.
    pub conn: String,
    /// Read, write, delete or send.
    pub dir: Direction,
}

impl ExternalAccess {
    /// The 219 entry that makes this access always ask: `secret:<backend>/<conn>:<dir>`.
    pub fn always_ask_key(&self) -> String {
        always_ask_key(self.backend, &self.conn, self.dir)
    }
}

/// `secret:<backend>/<conn>:<dir>` (221 D6).
pub fn always_ask_key(backend: &str, conn: &str, dir: Direction) -> String {
    format!("secret:{backend}/{conn}:{dir}")
}

/// The always-ask entries a new connection is seeded with (D6, D20): one per direction.
pub fn ask_keys(backend: &str, conn: &str) -> Vec<String> {
    Direction::of(backend)
        .iter()
        .map(|d| always_ask_key(backend, conn, *d))
        .collect()
}

/// Add [`ask_keys`] to the harness-wide always-ask set (`tools.always_ask`), before the
/// connection is registered, so it is never un-gated (221 §6.3). Entries already there stay.
pub async fn seed_ask(
    registry: &kameo::actor::ActorRef<crate::ToolRegistry>,
    backend: &str,
    conn: &str,
) -> Result<(), String> {
    for tool in ask_keys(backend, conn) {
        registry
            .ask(crate::registry::SetAlwaysAsk {
                session: None,
                tool,
                on: true,
            })
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Who resolves: the call's session and id (for the unlock card and the audit line).
#[derive(Clone, Debug)]
pub struct ResolveCx {
    /// The calling session.
    pub session: SessionId,
    /// The tool call id.
    pub call_id: String,
    /// When `false`, a `Locked` external backend fails fast with an actionable error instead of
    /// awaiting interactive human unlock (used by environment reconciliation so it never freezes
    /// the `Agents` actor mailbox).
    pub allow_interactive_unlock: bool,
}

/// `(placeholder text) → value` for one call's external references, filled by
/// [`resolve_external`] and read by [`expand_with`]. Zeroized on drop; never Debug-printed.
#[derive(Default)]
pub struct Fetched(HashMap<String, Zeroizing<String>>);

impl Fetched {
    /// Keep `value` for `placeholder` (the whole `{{secret:…}}` text).
    pub fn insert(&mut self, placeholder: String, value: Zeroizing<String>) {
        self.0.insert(placeholder, value);
    }

    /// The value fetched for `placeholder`.
    pub fn get(&self, placeholder: &str) -> Option<&str> {
        self.0.get(placeholder).map(|v| v.as_str())
    }

    /// Whether `placeholder` was fetched.
    pub fn contains(&self, placeholder: &str) -> bool {
        self.0.contains_key(placeholder)
    }

    /// How many references were fetched.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Nothing fetched.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Fetched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fetched({} value(s))", self.0.len())
    }
}

/// What the registry, jobs and the python bridge need from a vault. One
/// implementation (the `secrets` plugin); `tools` cannot depend on it.
pub trait Secrets: Send + Sync {
    /// Replace every placeholder in every string leaf of `args` (keys untouched)
    /// with its value; returns the count. `Err` = unknown name or version, and
    /// `args` may be partially expanded — the whole call must fail.
    fn expand(&self, args: &mut serde_json::Value) -> Result<usize, String>;
    /// [`Secrets::expand`] that also replaces the external placeholders [`Secrets::resolve_external`]
    /// fetched; an external placeholder missing from `fetched` is an error. Without backends:
    /// `expand`, and any fetched value is an error.
    fn expand_with(
        &self,
        args: &mut serde_json::Value,
        fetched: &Fetched,
    ) -> Result<usize, String> {
        if fetched.is_empty() {
            self.expand(args)
        } else {
            Err("external secrets are not supported here".to_owned())
        }
    }
    /// Which external references `args` names, and in which direction this call uses them.
    /// Sync, no I/O: a parse. The registry ORs their always-ask entries into `always()` (221
    /// D10). `tool` lets the `secret_external_*` tools declare a write (their args name a
    /// destination, not a placeholder).
    fn external_access(&self, _tool: &str, _args: &serde_json::Value) -> Vec<ExternalAccess> {
        Vec::new()
    }
    /// Every secret this call reads (local vault placeholders, external placeholders, or bare
    /// refs for secret-reading tools like `secret_show`). Sync, no I/O; deduplicated by `id`.
    /// `consumes_secrets` reflects [`crate::Tool::CONSUMES_SECRETS`]: placeholder scanning only
    /// applies when `consumes_secrets` is `true`, so literal `{{secret:...}}` text in tools that
    /// treat arguments as data cannot inject phantom secret reads. Never carries values or lengths.
    fn secret_reads(
        &self,
        _tool: &str,
        _args: &serde_json::Value,
        _consumes_secrets: bool,
    ) -> Vec<SecretReadRef> {
        Vec::new()
    }
    /// Fetch every external reference in `args` (after the approval, before `expand_with`).
    /// Each value joins the scrub set before this returns. `Err` = unknown backend or
    /// connection, locked, not found, denied by the provider, timeout: the call fails whole.
    fn resolve_external<'a>(
        &'a self,
        _args: &'a serde_json::Value,
        _cx: ResolveCx,
    ) -> BoxFuture<'a, Result<Fetched, String>> {
        Box::pin(async { Ok(Fetched::default()) })
    }
    /// Fetch every external reference in `args` for unattended MCP config expansion
    /// (221 §3.3, D20): each referenced connection must have `mcp_config_refs` enabled
    /// and its `read` direction must not be always-ask. Each value joins the scrub set
    /// before this returns. Default: empty `Fetched` (leaving external placeholders
    /// unresolved for [`Secrets::expand_with`] to reject).
    fn resolve_external_mcp<'a>(
        &'a self,
        _args: &'a serde_json::Value,
    ) -> BoxFuture<'a, Result<Fetched, String>> {
        Box::pin(async { Ok(Fetched::default()) })
    }
    /// Every kept version of every value (and its base64) → its placeholder.
    /// `Cow::Borrowed` when nothing matched.
    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str>;
    /// [`Secrets::redact`] over every string in a JSON value.
    fn redact_value(&self, v: &mut serde_json::Value);
    /// Byte ranges [`Secrets::redact`] would replace, ascending and
    /// non-overlapping. Nothing by default (51 §7.2).
    fn redact_spans(&self, _text: &str) -> Vec<Range<usize>> {
        Vec::new()
    }
    /// Longest literal [`Secrets::redact_spans`] can match, in bytes; `0` = none.
    fn max_literal_len(&self) -> usize {
        0
    }
    /// 251 §4: bytes at the end of `text` that could be the start of a value
    /// [`Secrets::redact`] replaces — the longest suffix that is a proper prefix of one. A
    /// stream (a guest's view of a reply) holds them back until more text decides. The
    /// default knows no values, so it holds every byte one could start in.
    fn partial_tail(&self, text: &str) -> usize {
        self.max_literal_len().saturating_sub(1).min(text.len())
    }
    /// 225: `Some(text)` while the vault is sealed ("sky-cloud is sealed — unlock it …").
    /// Schedules defer their fires on it; the expansion itself fails with the same text.
    fn sealed(&self) -> Option<String> {
        None
    }
    /// Whether a local vault secret `name` (at `back` versions back, `0` = current) exists,
    /// without reading or copying its value. `None` when the implementation cannot report existence.
    fn has_secret(&self, _name: &str, _back: u8) -> Option<bool> {
        None
    }
    /// Whether an external secret connection `(backend, conn)` (e.g. `("aws", "prod")`) is configured.
    /// `None` when the implementation cannot report external connections.
    fn has_connection(&self, _backend: &str, _conn: &str) -> Option<bool> {
        None
    }
}

static INSTALLED: OnceLock<Arc<dyn Secrets>> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
struct TestLockState {
    readers: usize,
    writer: bool,
    writers_waiting: usize,
}

/// Process-wide test lock protecting global test hooks ([`TEST_OVERRIDE`],
/// [`TEST_GRANTS_OVERRIDE`], and `::oauth::IS_HUB`).
///
/// - Blocks the calling OS thread on a [`std::sync::Condvar`] until shared
///   (`read`) or exclusive (`lock`) access is available.
/// - **Not reentrant**: never take the same `TestLock` twice on one thread (in
///   any combination of `read` and `lock`), or it will deadlock — `lock` always
///   blocks on itself, and writer-preferring `read` blocks if a writer arrives
///   between two nested `read` calls.
/// - **Must not be held across a nested runtime's `block_on`** (or any blocking
///   wait on work that might acquire the same lock on the same thread).
/// - **Lock order**: whenever a test needs both [`TEST_GRANTS_LOCK`] and
///   [`TEST_OVERRIDE_LOCK`], always acquire [`TEST_GRANTS_LOCK`] first.
#[cfg(any(test, feature = "test-support"))]
struct TestLock {
    state: std::sync::Mutex<TestLockState>,
    ready: std::sync::Condvar,
}

#[cfg(any(test, feature = "test-support"))]
impl TestLock {
    const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(TestLockState {
                readers: 0,
                writer: false,
                writers_waiting: 0,
            }),
            ready: std::sync::Condvar::new(),
        }
    }

    fn read(&'static self) -> TestReadGuard {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while st.writer || st.writers_waiting > 0 {
            st = self
                .ready
                .wait(st)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        st.readers += 1;
        TestReadGuard(self)
    }

    fn try_read(&'static self) -> Option<TestReadGuard> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.writer || st.writers_waiting > 0 {
            return None;
        }
        st.readers += 1;
        Some(TestReadGuard(self))
    }

    fn lock(&'static self) -> TestLockGuard {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.writers_waiting += 1;
        while st.writer || st.readers > 0 {
            st = self
                .ready
                .wait(st)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        st.writers_waiting -= 1;
        st.writer = true;
        TestLockGuard(self)
    }
}

/// Shared reader guard for a [`TestLock`]; allows concurrent readers while
/// excluding any writer override until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct TestReadGuard(&'static TestLock);

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestReadGuard {
    fn drop(&mut self) {
        let mut st = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.readers -= 1;
        if st.readers == 0 {
            self.0.ready.notify_all();
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
struct TestLockGuard(&'static TestLock);

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestLockGuard {
    fn drop(&mut self) {
        let mut st = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.writer = false;
        self.0.ready.notify_all();
    }
}

#[cfg(any(test, feature = "test-support"))]
static TEST_OVERRIDE_LOCK: TestLock = TestLock::new();

#[cfg(any(test, feature = "test-support"))]
static TEST_OVERRIDE: std::sync::RwLock<Option<Arc<dyn Secrets>>> = std::sync::RwLock::new(None);

/// Hold shared read access to [`TEST_OVERRIDE_LOCK`] so no concurrent test can
/// install a [`test_override`] while this test reads `secrets::*` hooks.
#[cfg(any(test, feature = "test-support"))]
pub fn test_secrets_read() -> TestReadGuard {
    TEST_OVERRIDE_LOCK.read()
}

/// Non-blocking shared read access to [`TEST_OVERRIDE_LOCK`]; returns `None`
/// when a writer holds or is waiting on the lock.
#[cfg(any(test, feature = "test-support"))]
pub fn test_secrets_try_read() -> Option<TestReadGuard> {
    TEST_OVERRIDE_LOCK.try_read()
}

/// Scoped test-only override for [`INSTALLED`]; serializes tests that install an
/// override and restores `None` on drop before releasing the lock.
/// Not re-entrant: acquiring a second guard on the same thread while one is held deadlocks.
#[cfg(any(test, feature = "test-support"))]
pub struct TestSecretsGuard {
    _lock: TestLockGuard,
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestSecretsGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = TEST_OVERRIDE.write() {
            *g = None;
        }
    }
}

/// Install a scoped test-only [`Secrets`] override for the current process, serialized
/// against other callers and cleared when the returned guard drops.
#[cfg(any(test, feature = "test-support"))]
pub fn test_override(s: Arc<dyn Secrets>) -> TestSecretsGuard {
    let lock = TEST_OVERRIDE_LOCK.lock();
    *TEST_OVERRIDE.write().expect("test secrets lock") = Some(s);
    TestSecretsGuard { _lock: lock }
}

fn active() -> Option<Arc<dyn Secrets>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(g) = TEST_OVERRIDE.read()
        && let Some(s) = g.as_ref()
    {
        return Some(Arc::clone(s));
    }
    INSTALLED.get().cloned()
}

/// Install the vault. Once per process; a second call is logged and ignored.
pub fn install(s: Arc<dyn Secrets>) {
    if INSTALLED.set(s).is_err() {
        tracing::warn!("secrets hook already installed; second install ignored");
    }
}

static OAUTH_GRANTS: OnceLock<Arc<dyn ::oauth::Grants>> = OnceLock::new();

#[cfg(test)]
static TEST_GRANTS_LOCK: TestLock = TestLock::new();

#[cfg(test)]
static TEST_GRANTS_OVERRIDE: std::sync::RwLock<Option<Arc<dyn ::oauth::Grants>>> =
    std::sync::RwLock::new(None);

/// Hold shared read access to [`TEST_GRANTS_LOCK`] so no concurrent test can
/// install a [`test_grants_override`] or mutate `::oauth::IS_HUB` while this
/// test reads [`oauth_grants`] or `::oauth::is_hub`.
#[cfg(test)]
pub(crate) fn test_grants_read() -> TestReadGuard {
    TEST_GRANTS_LOCK.read()
}

/// Non-blocking shared read access to [`TEST_GRANTS_LOCK`]; returns `None`
/// when a writer holds or is waiting on the lock.
#[cfg(test)]
pub(crate) fn test_grants_try_read() -> Option<TestReadGuard> {
    TEST_GRANTS_LOCK.try_read()
}

/// Private RAII guard restoring `::oauth::IS_HUB` on drop. Stored inside
/// [`TestGrantsGuard`] ahead of `_lock` so `::oauth::IS_HUB` cannot be mutated
/// without holding [`TEST_GRANTS_LOCK`] and is always restored before the lock
/// is released.
#[cfg(test)]
struct HubGuard {
    prev: bool,
}

#[cfg(test)]
impl Drop for HubGuard {
    fn drop(&mut self) {
        ::oauth::set_hub(self.prev);
    }
}

/// Scoped test-only override for [`OAUTH_GRANTS`] (and optionally
/// `::oauth::IS_HUB`); serializes tests that install an override and restores
/// `None` and the previous hub state on drop before releasing
/// [`TEST_GRANTS_LOCK`].
/// Not re-entrant: acquiring a second guard on the same thread while one is held deadlocks.
#[cfg(test)]
pub(crate) struct TestGrantsGuard {
    // Drop order is load-bearing: `hub` restores `::oauth::IS_HUB` before
    // `_lock` releases `TEST_GRANTS_LOCK`.
    hub: Option<HubGuard>,
    _lock: TestLockGuard,
}

#[cfg(test)]
impl TestGrantsGuard {
    /// Override `::oauth::IS_HUB` while this grants guard is held. May be
    /// called multiple times to toggle hub mode mid-test; the initial value
    /// before the first call is restored on drop before releasing
    /// [`TEST_GRANTS_LOCK`].
    pub(crate) fn set_hub(&mut self, hub: bool) {
        let _ = self.hub.get_or_insert_with(|| HubGuard {
            prev: ::oauth::is_hub(),
        });
        ::oauth::set_hub(hub);
    }

    /// Builder form of [`Self::set_hub`] for tests that set hub state up front.
    pub(crate) fn with_hub(mut self, hub: bool) -> Self {
        self.set_hub(hub);
        self
    }
}

#[cfg(test)]
impl Drop for TestGrantsGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = TEST_GRANTS_OVERRIDE.write() {
            *g = None;
        }
    }
}

#[cfg(test)]
pub(crate) fn test_grants_override(g: Arc<dyn ::oauth::Grants>) -> TestGrantsGuard {
    let lock = TEST_GRANTS_LOCK.lock();
    *TEST_GRANTS_OVERRIDE.write().expect("test grants lock") = Some(g);
    TestGrantsGuard {
        hub: None,
        _lock: lock,
    }
}

/// Install the vault-backed OAuth grants store (for replicated MCP OAuth
/// credentials). Once per process; a second call is logged and ignored.
pub fn install_grants(g: Arc<dyn ::oauth::Grants>) {
    if OAUTH_GRANTS.set(g).is_err() {
        tracing::warn!("oauth grants hook already installed; second install ignored");
    }
}

/// The installed vault-backed OAuth grants store, if any.
pub fn oauth_grants() -> Option<Arc<dyn ::oauth::Grants>> {
    #[cfg(test)]
    if let Ok(g) = TEST_GRANTS_OVERRIDE.read()
        && let Some(grants) = g.as_ref()
    {
        return Some(Arc::clone(grants));
    }
    OAUTH_GRANTS.get().cloned()
}

/// Whether `s` contains an unescaped `{{secret:` prefix (`\{{secret:` is escaped).
fn mentions_str(s: &str) -> bool {
    let mut from = 0;
    while let Some(i) = s[from..].find("{{secret:") {
        let start = from + i;
        if start == 0 || s.as_bytes()[start - 1] != b'\\' {
            return true;
        }
        from = start + "{{secret:".len();
    }
    false
}

/// Whether any string leaf of `args` contains an unescaped placeholder. A cheap scan
/// that needs no vault: the gate uses it to raise the action to `Ask`.
pub fn mentions(args: &serde_json::Value) -> bool {
    match args {
        serde_json::Value::String(s) => mentions_str(s),
        serde_json::Value::Array(a) => a.iter().any(mentions),
        serde_json::Value::Object(o) => o.values().any(mentions),
        _ => false,
    }
}

/// 225: `Some(text)` while this engine's vault is sealed; `None` unsealed or without a vault.
pub fn sealed() -> Option<String> {
    active().and_then(|s| s.sealed())
}

/// Whether local vault secret `name` (`back` versions back, `0` = current) exists, without reading
/// its value. `None` when no vault is installed or the hook cannot report existence.
pub fn has_secret(name: &str, back: u8) -> Option<bool> {
    active().and_then(|s| s.has_secret(name, back))
}

/// Whether external secret connection `(backend, conn)` is configured.
/// `None` when no vault is installed or the hook cannot report external connections.
pub fn has_connection(backend: &str, conn: &str) -> Option<bool> {
    active().and_then(|s| s.has_connection(backend, conn))
}

/// Expand placeholders in `args`; `Ok(0)` when nothing is installed.
pub fn expand(args: &mut serde_json::Value) -> Result<usize, String> {
    active().map_or(Ok(0), |s| s.expand(args))
}

/// [`Secrets::expand_with`]; without a hook, `Ok(0)` when nothing was fetched.
pub fn expand_with(args: &mut serde_json::Value, fetched: &Fetched) -> Result<usize, String> {
    match active() {
        Some(s) => s.expand_with(args, fetched),
        None if fetched.is_empty() => Ok(0),
        None => Err("external secrets are not supported here".to_owned()),
    }
}

/// [`Secrets::external_access`]; empty when nothing is installed.
pub fn external_access(tool: &str, args: &serde_json::Value) -> Vec<ExternalAccess> {
    active().map_or_else(Vec::new, |s| s.external_access(tool, args))
}

/// [`Secrets::secret_reads`]; empty when nothing is installed.
pub fn secret_reads(
    tool: &str,
    args: &serde_json::Value,
    consumes_secrets: bool,
) -> Vec<SecretReadRef> {
    active().map_or_else(Vec::new, |s| s.secret_reads(tool, args, consumes_secrets))
}

/// [`Secrets::resolve_external`]; nothing fetched when nothing is installed.
pub async fn resolve_external(args: &serde_json::Value, cx: ResolveCx) -> Result<Fetched, String> {
    match active() {
        Some(s) => s.resolve_external(args, cx).await,
        None => Ok(Fetched::default()),
    }
}

/// [`Secrets::resolve_external_mcp`]; nothing fetched when nothing is installed.
pub async fn resolve_external_mcp(args: &serde_json::Value) -> Result<Fetched, String> {
    match active() {
        Some(s) => s.resolve_external_mcp(args).await,
        None => Ok(Fetched::default()),
    }
}

/// Replace known values in `text` with their placeholders; identity when
/// nothing is installed.
pub fn redact(text: &str) -> Cow<'_, str> {
    match active() {
        Some(s) => match s.redact(text) {
            Cow::Borrowed(_) => Cow::Borrowed(text),
            Cow::Owned(o) => Cow::Owned(o),
        },
        None => Cow::Borrowed(text),
    }
}

/// [`redact`] over every string in a JSON value; identity when nothing is installed.
pub fn redact_value(v: &mut serde_json::Value) {
    if let Some(s) = active() {
        s.redact_value(v);
    }
}

/// Byte ranges [`redact`] would replace; empty when nothing is installed.
pub fn redact_spans(text: &str) -> Vec<Range<usize>> {
    active().map_or_else(Vec::new, |s| s.redact_spans(text))
}

/// Longest literal [`redact_spans`] can match; `0` when nothing is installed.
pub fn max_literal_len() -> usize {
    active().map_or(0, |s| s.max_literal_len())
}

/// [`Secrets::partial_tail`] of the installed redactor; `0` when nothing is installed.
pub fn partial_tail(text: &str) -> usize {
    active().map_or(0, |s| s.partial_tail(text))
}

std::thread_local! {
    static REDACT_SESSION: std::cell::Cell<Option<SessionId>> = const { std::cell::Cell::new(None) };
}

/// Run `f` with `session` active as the redaction/L7-learning scope for this thread (232 M9).
pub fn with_session<R>(session: SessionId, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<SessionId>);
    impl Drop for Reset {
        fn drop(&mut self) {
            REDACT_SESSION.with(|c| c.set(self.0));
        }
    }
    let prev = REDACT_SESSION.with(|c| c.replace(Some(session)));
    let _reset = Reset(prev);
    f()
}

/// Active redaction session set by [`with_session`], if any.
#[must_use]
pub fn current_session() -> Option<SessionId> {
    REDACT_SESSION.with(std::cell::Cell::get)
}

/// [`redact`] over `content` and every string in `structured`.
pub fn redact_output(out: &mut ToolOutput) {
    let Some(s) = active() else { return };
    if let Cow::Owned(clean) = s.redact(&out.content) {
        out.content = clean;
    }
    if let Some(v) = out.structured.as_mut() {
        s.redact_value(v);
    }
}

/// [`redact_output`] scoped to `session` so any L7 surfaced secrets learned from `out`
/// remain isolated to `session` (232 M9).
pub fn redact_output_for_session(session: SessionId, out: &mut ToolOutput) {
    with_session(session, || redact_output(out));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_scans_nested_string_leaves_only() {
        let args = serde_json::json!({
            "{{secret:key}}": 1,
            "list": [{"deep": "x {{secret:GITHUB}} y"}]
        });
        assert!(mentions(&args));
        assert!(!mentions(&serde_json::json!({"{{secret:key}}": ["plain"]})));
    }

    #[test]
    fn mentions_ignores_escaped_placeholders_and_handles_utf8() {
        assert!(!mentions(&serde_json::json!({"a": r"\{{secret:GITHUB}}"})));
        assert!(!mentions(
            &serde_json::json!({"a": r"é\{{secret:GITHUB}}→"})
        ));
        assert!(mentions(&serde_json::json!({"a": "é{{secret:GITHUB}}→"})));
        assert!(mentions(&serde_json::json!({
            "a": r"\{{secret:A}} {{secret:B}}"
        })));
        assert!(!mentions(&serde_json::json!({"a": r"é\"})));
    }

    #[test]
    fn identity_when_nothing_installed() {
        let _grants = test_grants_read();
        let _secrets = test_secrets_read();
        assert!(oauth_grants().is_none());
        let mut args = serde_json::json!({"a": "{{secret:X}}"});
        assert_eq!(expand(&mut args), Ok(0));
        assert!(matches!(redact("{{secret:X}} hunter22"), Cow::Borrowed(_)));
        let mut out = ToolOutput::ok("hunter22");
        redact_output(&mut out);
        assert_eq!(out.content, "hunter22");
    }

    #[test]
    fn test_lock_try_read_returns_none_while_writer_active_or_waiting() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        static LOCAL_LOCK: TestLock = TestLock::new();

        // 1. Writer holding TEST_OVERRIDE_LOCK: try_read must return None
        // without blocking (bounded by a 5 s channel timeout on a worker thread).
        let writer = TEST_OVERRIDE_LOCK.lock();
        let (tx, rx) = mpsc::channel();
        let probe = std::thread::spawn(move || {
            let _ = tx.send(test_secrets_try_read().is_none());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("try_read must not block while writer holds TEST_OVERRIDE_LOCK"),
            "try_read must return None while writer holds TEST_OVERRIDE_LOCK"
        );
        probe.join().expect("probe thread panicked");
        drop(writer);

        // 2. Private TestLock: deterministic immediate checks for an active
        // writer, post-drop acquisition, and a queued waiting writer
        // (writer-preferring path), without polling global TEST_OVERRIDE_LOCK.
        let local_writer = LOCAL_LOCK.lock();
        assert!(LOCAL_LOCK.try_read().is_none());
        drop(local_writer);
        assert!(LOCAL_LOCK.try_read().is_some());

        let reader = LOCAL_LOCK.read();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _ = started_tx.send(());
            let _w = LOCAL_LOCK.lock();
            let _ = done_tx.send(());
        });
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("waiter thread should start");
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while LOCAL_LOCK
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .writers_waiting
            == 0
        {
            assert!(
                Instant::now() < wait_deadline,
                "timed out waiting for writer to queue"
            );
            std::thread::yield_now();
        }
        assert!(
            LOCAL_LOCK.try_read().is_none(),
            "try_read must return None while a writer is waiting"
        );
        drop(reader);
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("queued writer should acquire lock after reader drops");
        waiter.join().expect("waiter thread panicked");
        assert!(LOCAL_LOCK.try_read().is_some());
    }

    #[test]
    fn has_secret_and_has_connection_delegate_to_active_hook() {
        struct FakeHook;
        impl Secrets for FakeHook {
            fn expand(&self, _: &mut serde_json::Value) -> Result<usize, String> {
                Ok(0)
            }
            fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
                Cow::Borrowed(text)
            }
            fn redact_value(&self, _: &mut serde_json::Value) {}
            fn redact_spans(&self, _: &str) -> Vec<Range<usize>> {
                Vec::new()
            }
            fn has_secret(&self, name: &str, back: u8) -> Option<bool> {
                Some(name == "PRESENT" && back == 0)
            }
            fn has_connection(&self, backend: &str, conn: &str) -> Option<bool> {
                Some(backend == "aws" && conn == "prod")
            }
        }

        let _guard = test_override(Arc::new(FakeHook));
        assert_eq!(has_secret("PRESENT", 0), Some(true));
        assert_eq!(has_secret("PRESENT", 1), Some(false));
        assert_eq!(has_secret("MISSING", 0), Some(false));
        assert_eq!(has_connection("aws", "prod"), Some(true));
        assert_eq!(has_connection("aws", "staging"), Some(false));
        assert_eq!(has_connection("bw", "prod"), Some(false));
    }
}
