//! The vault (design doc 37 §3.5, replicated per 67 §5.4): rows in
//! `<data_dir>/secrets.sqlite`, one per `(name, version)`, each value sealed
//! with XChaCha20-Poly1305 under the **mesh key** — one key every paired
//! engine shares, so a row written anywhere opens everywhere. The mesh key
//! itself sits in the local `meta` table sealed under this engine's own key
//! (OS keychain or `secrets.key`), so a stolen `secrets.sqlite` is exactly as
//! useful as a stolen `secrets.vault` was. Reads are served from an in-memory
//! copy that [`Vault::refresh`] rebuilds after every own write, when the
//! plugin sees the file move (a peer's rows, `t --secret-set`), or on demand.
//! Values never leave this module except through [`Vault::get`] and
//! [`Vault::expand`]; [`Vault::redact`] turns them back into placeholders.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, PoisonError, RwLock, RwLockReadGuard};
use std::time::SystemTime;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use anyhow::Context as _;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD};
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use platform::time::now_ms;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use zeroize::Zeroizing;

pub use ::tools::secrets::Fetched;

use crate::store;

mod rotation;
pub use rotation::{
    LEGACY_CHECK_MS, MAX_EPOCH_JUMP, REMOVED_MACHINE, RETIRE_GRACE_MS, SWEEP_BATCH, SWEEP_GRACE_MS,
    SWEEP_HOLD_MS, key_id,
};

/// Versions kept per name. Not config: a sixth is the one nobody asked for.
pub const KEEP: usize = 5;

/// Values shorter than this (in chars) are not scrubbed from tool output:
/// too many false positives, and the receipt says so.
pub const MIN_REDACT: usize = 8;

/// External values [`Vault::remember_external`] keeps for scrubbing (most recently used kept).
pub const MAX_EXTERNAL: usize = 256;

/// 232 §17.4 L7 / M9: maximum dynamically learned surfaced-secret values kept per session.
pub const MAX_LEARNED_PER_SESSION: usize = 512;

/// Maximum number of distinct sessions tracked in the per-session L7 learned-secret map.
const MAX_LEARNED_SESSIONS: usize = 256;

/// Minimum character length for entropy-based `KEY=VALUE` L7 secret learning (M9).
const MIN_ENTROPY_LEN: usize = 16;

/// Minimum Shannon entropy (bits/char) for entropy-based `KEY=VALUE` L7 secret learning (M9).
const MIN_ENTROPY_BITS: f64 = 3.5;

/// Regex source for a placeholder (221 §3.1). External: group 1 = backend, group 2 =
/// `CONN/REF` (split and checked by [`crate::external::parse_ref`]), group 3 = `#KEY`. Local:
/// group 4 = name. Both: group 5 = versions back (1..=4). Any `x/…` matches the external
/// branch, so an unknown backend is an error rather than literal text.
pub const PLACEHOLDER: &str = r"\{\{secret:(?:([A-Za-z0-9_.\-]+)/([A-Za-z0-9/_+=.@\-]{1,600}?)(?:#([^}]{1,128}?))?|([A-Za-z0-9_.\-]+))(?::-([1-4]))?\}\}";

/// [`PLACEHOLDER`], compiled once.
pub fn placeholder_re() -> &'static Regex {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(PLACEHOLDER).expect("PLACEHOLDER is a valid regex"));
    &RE
}

/// Whether byte offset `start` in `s` is immediately preceded by an ASCII `\`.
/// Since `b'\\'` (`0x5C`) cannot appear inside a multi-byte UTF-8 sequence,
/// `start - 1` is always a valid char boundary whenever this returns `true`.
pub(crate) fn is_escaped(s: &str, start: usize) -> bool {
    start > 0 && s.as_bytes()[start - 1] == b'\\'
}

/// Strip the single escape backslash before every `\{{secret:...}}` placeholder
/// in `args` without resolving any secret or requiring an unsealed vault.
pub(crate) fn unescape_placeholders(args: &mut serde_json::Value) {
    let _ = strings(args, &mut |s| {
        if !s.contains(r"\{{secret:") {
            return Ok(());
        }
        let mut out = String::new();
        let mut last = 0;
        let mut changed = false;
        for m in placeholder_re().find_iter(s) {
            if is_escaped(s, m.start()) {
                out.push_str(&s[last..m.start() - 1]);
                out.push_str(m.as_str());
                last = m.end();
                changed = true;
            }
        }
        if changed {
            out.push_str(&s[last..]);
            *s = out;
        }
        Ok(())
    });
}

/// Header of the pre-67 single-file vault, still read once for migration.
const MAGIC: &[u8] = b"theuth-secrets-1\n";
/// The pre-67 file; renamed to `secrets.vault.migrated` once its rows are in.
const LEGACY_FILE: &str = "secrets.vault";
const NONCE: usize = 24;
/// `meta` key of the sealed mesh key; its aad.
const MESH_KEY: &str = "mesh_key";
const MESH_KEY_AAD: &[u8] = b"theuth-mesh-key-1";

/// Where the vault key lives (`secrets.key_store`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStore {
    /// Keychain, else file (logged).
    #[default]
    Auto,
    /// OS keychain only; fail if unavailable.
    Keychain,
    /// `secrets.key` only.
    File,
    /// 225: never a key file or a keychain item: a fresh vault keeps its key in memory until a
    /// master password or device unlock is added (cloud nodes); an existing one boots sealed
    /// unless such a method opens it.
    Sealed,
}

/// One kept version. Wire-visible: never a value, never a length.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct VersionInfo {
    /// Per-name monotonic number; never reused.
    pub v: u32,
    /// RFC 3339 UTC.
    pub created: String,
    /// Who wrote it: `user`, `cli`, `shell`, `import`, `restore v3`, `provider add`, …
    pub source: String,
}

/// One secret as the model and the UIs see it.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretInfo {
    /// `[A-Za-z0-9_.-]{1,64}`.
    pub name: String,
    /// Per-name description, shown in lists.
    pub note: String,
    /// Backend; always `local` in v0.
    pub source: String,
    /// `v` of the current version.
    pub current: u32,
    /// Newest first, at most [`KEEP`].
    pub versions: Vec<VersionInfo>,
    /// `created` of the current version.
    pub updated: String,
    /// When the current version expires and the secret is deleted (RFC 3339 UTC); `None` = never.
    #[serde(default)]
    pub expires: Option<String>,
}

/// `secret_list` / `list_secrets` result.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretsList {
    /// `keychain` or `file`.
    pub key_store: String,
    /// Sorted by name.
    pub secrets: Vec<SecretInfo>,
}

/// 183 §14.7 (D7): one mesh key's identity and order. Keys order by `(epoch, initiator)`;
/// the legacy key is `(0, "")`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct KeyInfo {
    /// `hex(sha256("theuth-mesh-key-id-1" ‖ key)[0..8])` (W-29); rows carry it in `vault.key_id`.
    pub id: String,
    /// `0` = the legacy key.
    pub epoch: u32,
    /// The engine that minted it; `""` for the legacy key.
    pub initiator: String,
    /// Engines it was minted for or granted to (W-34).
    pub members: Vec<String>,
    /// When it was minted (ms since epoch; 0 for the legacy key).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub minted_ms: u64,
}

/// 183 §14.7: a key as it travels on `theuth/mesh/1` (`PairHello`/`PairAck.keyring`,
/// `KeyGrant`). Engine-internal: carries key bytes, never ts-exported, never logged.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireKey {
    /// Which key.
    pub info: KeyInfo,
    /// The 32 key bytes, base32 (no padding), as `PairHello.vault_key`.
    pub key: Zeroizing<String>,
}

impl std::fmt::Debug for WireKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireKey")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// 183 §14.7: where a rotation is (§12.9 banner).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum RotationPhase {
    /// The new key is being minted and stored.
    Minting,
    /// Rows are being re-sealed under it.
    Sweeping,
    /// Every local row is swept; waiting for offline machines and the retire grace.
    Waiting,
    /// The old key is retired.
    Done,
    /// Stopped; the old key stays current (`error`, Retry = `vault_rotate`).
    Failed,
}

/// 183 §14.7: one remaining machine as the rotation sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RotationPeer {
    /// Engine id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Connected now.
    pub online: bool,
    /// It acknowledged the new key (`KeyAck`).
    pub has_key: bool,
    /// Connected 5 s without sending `KeyEpoch`: a pre-183 build (§6.9.10).
    pub old_build: bool,
}

/// 183 §14.7: the newest rotation (`meta["rotation"]`, `vault_rotation`,
/// `SecretsEvent::Rotation`). Names only, never values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RotationState {
    /// The key rotated to.
    pub key: KeyInfo,
    /// Engines whose unpair started it; empty for a manual rotation.
    pub removed: Vec<String>,
    /// Where it is.
    pub phase: RotationPhase,
    /// When it started (ms since epoch).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub started_ms: u64,
    /// `vault` rows to re-seal.
    pub rows_total: u32,
    /// Rows already under the new key.
    pub rows_done: u32,
    /// Secret names whose rows open under no held key (§13 row 41).
    pub rows_stuck: Vec<String>,
    /// Every remaining machine.
    pub peers: Vec<RotationPeer>,
    /// The previous key is retired here.
    pub old_destroyed: bool,
    /// Why it failed.
    pub error: Option<String>,
    /// 183 R1: the unpair asked for a device-key reset that is not finished yet
    /// ([`Vault::finish_device_reset`]).
    #[serde(default)]
    pub device_reset_pending: bool,
    /// 183 R2: the removed machines' names, in `removed` order ("a removed machine" when none
    /// was known): what the UI shows, never an engine id.
    #[serde(default)]
    pub removed_names: Vec<String>,
    /// 183 R4: the sweep hold's end (ms; [`Vault::rotate`]), kept so a restart still holds.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(skip))]
    pub sweep_hold_until_ms: u64,
}

/// 183 §14.7 (§6.9.11): while one is held, no non-current key is retired. Drop releases it.
#[derive(Debug)]
pub struct RetireHold {
    count: Arc<AtomicUsize>,
    _who: &'static str,
}

impl Drop for RetireHold {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A local name: `[A-Za-z0-9_.-]{1,64}`. `/` is reserved for backends (37 §11).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// Prefix of the OAuth grant rows (67 §5.4): `oauth/<ns>`.
pub const OAUTH_PREFIX: &str = "oauth/";

/// Prefix of the mesh's own rows (69 decision 1): `mesh/<name>`, e.g.
/// `mesh/device_key`. Like `oauth/`, writable only through
/// [`Vault::set_if_version`], never listed, never expandable by placeholder.
pub const MESH_PREFIX: &str = "mesh/";

/// Prefix of a sandbox VM's rows (79 decision 4): `sandbox/<vm>/vnc`. Same
/// rules as `mesh/`; the segments after the prefix are each a `valid_name`.
pub const SANDBOX_PREFIX: &str = "sandbox/";

/// Prefix of public sharing's name-key rows (210 §8.3): `share/<domain>/<name>/tls`, e.g.
/// `share/tun.zip/sky/tls`. `sandbox/`'s rules: written only through
/// [`Vault::set_if_version`], never listed, never expandable, every segment a `valid_name`.
pub const SHARE_PREFIX: &str = "share/";

/// Prefix of external plugins' rows (216): `plugins/<name>/<key>`. `share/`'s rules: written
/// only through [`Vault::set_if_version`], never listed, never expandable, every segment a
/// `valid_name`.
pub const PLUGINS_PREFIX: &str = "plugins/";

/// Prefix of cloud-node provider credentials (224 §13.3): `cloud/digitalocean`, `cloud/fly`,
/// a JSON value (`access_token`, `refresh_token`, …). `mesh/`'s rules: written only through
/// [`Vault::set_if_version`], never listed, never expandable, one `valid_name` after the prefix.
pub const CLOUD_PREFIX: &str = "cloud/";

/// 216 D9: the name of the key that MACs `plugins/grants.yaml` ([`Vault::plugins_grants_key`]).
/// It is kept in this engine's local-only `meta` table, not in a `vault` row, because vault
/// rows replicate across the mesh and an approval must verify only on the engine that made it.
pub const PLUGINS_GRANTS_KEY: &str = "plugins/grants-key";

/// Associated data sealing [`PLUGINS_GRANTS_KEY`] under this engine's key.
const PLUGINS_GRANTS_AAD: &[u8] = b"theuth-plugins-grants-key-1";

/// `valid_name`, or one of the `/` families a local caller may write
/// ([`Vault::set_if_version`]): `oauth/<ns>`, `mesh/<name>`, `cloud/<provider>`,
/// `sandbox/<vm>/<key>`, `share/<domain>/<name>/<key>`, `plugins/<name>/<key>`.
fn writable_name(name: &str) -> bool {
    valid_name(name)
        || [OAUTH_PREFIX, MESH_PREFIX, CLOUD_PREFIX]
            .iter()
            .any(|p| name.strip_prefix(p).is_some_and(valid_name))
        || [SANDBOX_PREFIX, SHARE_PREFIX, PLUGINS_PREFIX]
            .iter()
            .any(|p| {
                name.strip_prefix(p)
                    .is_some_and(|rest| rest.split('/').all(valid_name))
            })
}

/// A 32-byte key row's value (base64url, no padding); `name` labels the errors.
fn decode_key32(name: &str, v: &str) -> anyhow::Result<Zeroizing<[u8; 32]>> {
    decode_key::<32>(name, v)
}

/// An `N`-byte key row's value (base64url, no padding); `name` labels the errors.
fn decode_key<const N: usize>(name: &str, v: &str) -> anyhow::Result<Zeroizing<[u8; N]>> {
    let bytes = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(v)
            .with_context(|| format!("{name}: not base64url"))?,
    );
    anyhow::ensure!(bytes.len() == N, "{name}: expected {N} bytes");
    let mut key = Zeroizing::new([0u8; N]);
    key.copy_from_slice(&bytes);
    Ok(key)
}

#[derive(Deserialize)]
struct Version {
    v: u32,
    value: Zeroizing<String>,
    created: String,
    source: String,
    /// `updated_ms` of the row (183 W-36: the Unpair preview's window).
    #[serde(default)]
    ms: u64,
    /// The row's `expires_ms`: set by the write that made this version.
    #[serde(default)]
    expires_ms: Option<u64>,
}

#[derive(Deserialize)]
struct Entry {
    note: String,
    /// Newest first, never empty.
    versions: Vec<Version>,
}

#[derive(Deserialize)]
struct Plain {
    secrets: BTreeMap<String, Entry>,
}

/// Every kept value ≥ [`MIN_REDACT`] chars and its base64, each paired with
/// the placeholder that names it.
struct Scrubber {
    ac: AhoCorasick,
    placeholders: Vec<String>,
    /// Longest pattern, in bytes.
    max_len: usize,
    /// Every distinct entry of `placeholders`: the spans [`hits`] leaves alone.
    held: HashSet<String>,
    /// Longest of `held`, in bytes.
    held_max: usize,
    /// The patterns `ac` matches, for [`tail_in`] (a stream's held-back tail, 251 §4).
    patterns: Vec<Zeroizing<String>>,
}

/// Per-session dynamically learned L7 secrets with their own compiled scrubber automaton (M9).
#[derive(Default)]
struct SessionLearned {
    entries: Vec<(String, Zeroizing<String>)>,
    values: HashSet<String>,
    scrubber: Option<Scrubber>,
    rebuilds: usize,
}

struct Inner {
    entries: BTreeMap<String, Entry>,
    /// 221 §3.4: every external value fetched in this process, with its placeholder. Scrubbed
    /// for the life of the process; never persisted.
    external: Vec<(String, Zeroizing<String>)>,
    scrubber: Option<Scrubber>,
    /// 232 §17.4 L7 / M9: surfaced secrets learned dynamically from tool output, scoped per
    /// session (`SessionId(Uuid::nil())` for unscoped callers) with cap [`MAX_LEARNED_PER_SESSION`].
    learned: HashMap<runtime::SessionId, SessionLearned>,
}

/// What [`Vault::delete_where`] checks inside its transaction.
#[derive(Clone, Copy)]
enum Guard {
    /// Nothing: the user's delete.
    None,
    /// The current version expired at or before this time (ms).
    ExpiredBy(u64),
    /// The current version is this one (D24 `confirm`).
    Version(u32),
}

/// The encrypted, versioned store. `Send + Sync`; reads are sync from the
/// in-memory copy, writes are async into sqlite.
pub struct Vault {
    pool: SqlitePool,
    path: PathBuf,
    /// This engine's key (the DEK, design 225): seals the mesh keys at rest. Kept in an
    /// mlock'd, zeroizing buffer; on disk only wrapped per unlock method (`vault-keys.json`).
    key: crate::envelope::LockedKey,
    /// 225: set by [`Vault::seal`]: reads fail with the sealed text until an unlock method
    /// opens again ([`Vault::unseal_with`]).
    sealed: std::sync::atomic::AtomicBool,
    /// The text a read gets while sealed.
    sealed_msg: RwLock<String>,
    /// 183 §6.9: the mesh-wide data keys: the current one seals every new row, the retained
    /// ones still open rows not yet swept (W-31).
    ring: RwLock<rotation::Ring>,
    /// Key ids rows name that this engine does not hold (W-38): the mesh asks peers for them.
    missing: RwLock<std::collections::BTreeSet<String>>,
    /// Open [`RetireHold`]s.
    holds: Arc<AtomicUsize>,
    /// 183 R1: no sweep before this time (ms; 0 = none), set by `rotate`.
    sweep_until: std::sync::atomic::AtomicU64,
    /// 183 R1: when `retire` last trial-decrypted the `''` rows, and the retained key ids they opened.
    legacy_cache: std::sync::Mutex<Option<(u64, std::collections::BTreeSet<String>)>>,
    /// P2-F1: the last device-key reset failure `maintain` logged (logged once per change).
    reset_warned: std::sync::Mutex<Option<String>>,
    /// `meta["rotation"]`, watched by the plugin (`SecretsEvent::Rotation`).
    rotation: tokio::sync::watch::Sender<Option<RotationState>>,
    /// This engine's mesh id ([`Vault::set_engine`]); the initiator sweeps at once.
    me: RwLock<String>,
    /// Serializes keyring changes.
    keylock: tokio::sync::Mutex<()>,
    key_store: &'static str,
    inner: RwLock<Inner>,
    /// Bumped by every [`Vault::refresh`]: the expiry sweeper re-arms on it.
    changed: tokio::sync::watch::Sender<u64>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("path", &self.path)
            .field("key_store", &self.key_store)
            .finish_non_exhaustive()
    }
}

impl Vault {
    /// Open or create `<data_dir>/secrets.sqlite`. Moves a pre-67
    /// `secrets.vault` into rows (renaming it `.migrated`), then imports and
    /// unlinks `<data_dir>/credentials.yaml` (flat `name: value` YAML) if
    /// present, source `import`. Err only when the key store or the file fails.
    pub async fn open(data_dir: &Path, key_store: KeyStore) -> anyhow::Result<Vault> {
        std::fs::create_dir_all(data_dir).with_context(|| data_dir.display().to_string())?;
        match crate::envelope::boot(data_dir, key_store, &crate::envelope::OsKeychain)? {
            crate::envelope::Boot::Unsealed { dek, by } => {
                Self::open_with_dek(data_dir, dek, by).await
            }
            crate::envelope::Boot::Sealed { reason } => Err(anyhow::anyhow!("{reason}")),
        }
    }

    /// [`Vault::open`] with the DEK already unwrapped (225: the seal gate, after an unlock
    /// method opened it). `key_store` labels how: `keychain`, `file`, `password`, `device`, `memory`.
    pub async fn open_with_dek(
        data_dir: &Path,
        key: crate::envelope::LockedKey,
        key_store: &'static str,
    ) -> anyhow::Result<Vault> {
        std::fs::create_dir_all(data_dir).with_context(|| data_dir.display().to_string())?;
        let path = data_dir.join(store::DB);
        let pool = store::open(&path).await?;
        let mesh_key = match store::meta_get(&pool, MESH_KEY).await? {
            Some(sealed) => open_bytes(&key, MESH_KEY_AAD, &sealed)
                .and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok())
                .map(Zeroizing::new)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "{}: the mesh key does not open with this engine's key",
                        path.display()
                    )
                })?,
            None => {
                let k = Zeroizing::new(rand::random::<[u8; 32]>());
                store::meta_put(&pool, MESH_KEY, &seal(&key, MESH_KEY_AAD, &*k)).await?;
                k
            }
        };
        let (ring, rotation) = rotation::load(&pool, &key, mesh_key).await?;
        let vault = Vault {
            pool,
            path,
            key,
            sealed: false.into(),
            sealed_msg: RwLock::new(String::new()),
            ring: RwLock::new(ring),
            missing: RwLock::default(),
            holds: Arc::default(),
            // 183 R4: a release (an ack) is not persisted; after a restart the hold runs out.
            sweep_until: rotation
                .as_ref()
                .map_or(0, |r| r.sweep_hold_until_ms)
                .into(),
            legacy_cache: Default::default(),
            reset_warned: Default::default(),
            rotation: tokio::sync::watch::Sender::new(rotation),
            me: RwLock::default(),
            keylock: tokio::sync::Mutex::new(()),
            key_store,
            inner: RwLock::new(Inner {
                entries: BTreeMap::new(),
                external: Vec::new(),
                scrubber: None,
                learned: HashMap::new(),
            }),
            changed: tokio::sync::watch::Sender::new(0),
        };
        vault.refresh().await?;
        vault.migrate_legacy(&data_dir.join(LEGACY_FILE)).await?;
        vault.import(&data_dir.join("credentials.yaml")).await;
        Ok(vault)
    }

    /// `"keychain"` or `"file"`.
    pub fn key_store(&self) -> &'static str {
        self.key_store
    }

    /// 225: the DEK, for rewrapping it under another unlock method. Crate-private.
    pub(crate) fn dek(&self) -> &[u8; 32] {
        &self.key
    }

    /// 225: sealed by [`Vault::seal`] (a running engine locked by `t vault seal`).
    pub fn is_sealed(&self) -> bool {
        self.sealed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 225 `vault_seal`: refuse every read with `msg` and drop the plaintext copy. The DEK and
    /// the mesh keys stay in this process (other plugins hold the vault) until a restart.
    pub fn seal(&self, msg: String) {
        *self
            .sealed_msg
            .write()
            .unwrap_or_else(PoisonError::into_inner) = msg;
        self.sealed.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut g = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        g.entries.clear();
        g.external.clear();
        g.learned.clear();
        g.scrubber = None;
    }

    /// Undo [`Vault::seal`] when `dek` is this vault's key (an unlock method opened it again).
    pub(crate) async fn unseal_with(&self, dek: &[u8; 32]) -> anyhow::Result<bool> {
        if !crate::envelope::ct_eq(dek, &self.key) {
            return Ok(false);
        }
        self.sealed
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.refresh().await?;
        Ok(true)
    }

    fn sealed_err(&self) -> Option<String> {
        self.is_sealed().then(|| {
            self.sealed_msg
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    }

    /// The pool, for `replica::attach`.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// The current mesh data key (travels inside the pairing string, 67 §5.4).
    pub fn mesh_key(&self) -> Zeroizing<[u8; 32]> {
        self.ring().current.key.clone()
    }

    /// Vault name of the mesh's Noise static key (69 decision 1).
    pub const MESH_DEVICE_KEY: &'static str = "mesh/device_key";

    /// Vault name of the mesh's independent ML-KEM-768 64-byte FIPS 203 seed (241 §3.5).
    pub const MESH_DEVICE_MLKEM_KEY: &'static str = "mesh/device_mlkem_key";

    /// Vault name of the mesh's independent ML-DSA-65 32-byte FIPS 204 seed (241 link-3 §3).
    pub const MESH_DEVICE_MLDSA_KEY: &'static str = "mesh/device_mldsa_key";

    /// The `mesh/device_key` row when it exists — no minting (69 decision 1: a hub *loads* the
    /// mesh identity; only a pairing creates it, so two engines that ran alone before pairing do
    /// not each mint one and collide). `Ok(None)` = no row yet.
    pub fn mesh_device_key_if_set(&self) -> anyhow::Result<Option<Zeroizing<[u8; 32]>>> {
        self.get(Self::MESH_DEVICE_KEY, 0)
            .map(|v| Self::decode_mesh_key(&v))
            .transpose()
    }

    fn decode_mesh_key(v: &str) -> anyhow::Result<Zeroizing<[u8; 32]>> {
        decode_key32(Self::MESH_DEVICE_KEY, v)
    }

    /// The `mesh/device_mlkem_key` row when it exists — no minting (241 §3.5).
    /// `Ok(None)` = no row yet.
    pub fn mesh_device_mlkem_key_if_set(&self) -> anyhow::Result<Option<Zeroizing<[u8; 64]>>> {
        self.get(Self::MESH_DEVICE_MLKEM_KEY, 0)
            .map(|v| Self::decode_mesh_mlkem_key(&v))
            .transpose()
    }

    fn decode_mesh_mlkem_key(v: &str) -> anyhow::Result<Zeroizing<[u8; 64]>> {
        decode_key::<64>(Self::MESH_DEVICE_MLKEM_KEY, v)
    }

    /// The `mesh/device_mldsa_key` row when it exists — no minting (241 link-3 §3).
    /// `Ok(None)` = no row yet.
    pub fn mesh_device_mldsa_key_if_set(&self) -> anyhow::Result<Option<Zeroizing<[u8; 32]>>> {
        self.get(Self::MESH_DEVICE_MLDSA_KEY, 0)
            .map(|v| Self::decode_mesh_mldsa_key(&v))
            .transpose()
    }

    fn decode_mesh_mldsa_key(v: &str) -> anyhow::Result<Zeroizing<[u8; 32]>> {
        decode_key32(Self::MESH_DEVICE_MLDSA_KEY, v)
    }

    /// 210 §5.7: vault name of the mesh share key, the Ed25519 secret (32 bytes, base64url, no
    /// padding) whose public half is the mesh id at every share edge.
    pub const MESH_SHARE_KEY: &'static str = "mesh/share_key";

    /// The `mesh/share_key` row's current version and its 32 bytes — no minting. `Ok(None)` = no
    /// row yet.
    pub fn mesh_share_key_if_set(&self) -> anyhow::Result<Option<(u32, Zeroizing<[u8; 32]>)>> {
        self.get_versioned(Self::MESH_SHARE_KEY)
            .map(|(v, s)| Ok((v, decode_key32(Self::MESH_SHARE_KEY, &s)?)))
            .transpose()
    }

    /// 210 §5.7: the mesh share key, minted when missing only when `holder` — the caller's
    /// synced lease-holder predicate. The lease, not the compare-and-set, keeps two engines from
    /// minting: `set_if_version` is a local check. Without a row a non-holder gets an error and
    /// writes nothing. The holder writes with `set_if_version(…, None)` and returns the row as
    /// read back, so a row that replicated in meanwhile wins.
    // TODO(210-M2): the settle rule's wait (`synced()`, then `rekey_settle_secs`) before the
    // re-read that a dual-holder window needs; M1 is one engine as its own holder.
    pub async fn mesh_share_key(&self, holder: bool) -> anyhow::Result<(u32, Zeroizing<[u8; 32]>)> {
        if let Some(k) = self.mesh_share_key_if_set()? {
            return Ok(k);
        }
        if !holder {
            anyhow::bail!("mesh/share_key: only the mesh's lease holder creates it");
        }
        let mut fresh = Zeroizing::new([0u8; 32]);
        rand::fill(&mut *fresh);
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(fresh.as_slice()));
        let wrote = self
            .set_if_version(Self::MESH_SHARE_KEY, &encoded, "share", None)
            .await
            .map_err(|e| anyhow::anyhow!("mesh/share_key: {e}"))?;
        if wrote.is_none() {
            // Another writer (a replicated row, a concurrent task) was first: load its row.
            self.refresh().await?;
        }
        self.mesh_share_key_if_set()?
            .ok_or_else(|| anyhow::anyhow!("mesh/share_key: written but no row"))
    }

    /// 210 §5.7 `writing`: put `fresh` as the next version of `mesh/share_key` only while the
    /// current version is `expected`. `Ok(Some(v))` = the new version; `Ok(None)` = another
    /// writer moved the row (the rekey drops `fresh` from its stash and settles on the winner).
    // TODO(210-M2): the share plugin's rekey state machine is the caller.
    pub async fn replace_mesh_share_key(
        &self,
        fresh: &[u8; 32],
        expected: u32,
    ) -> anyhow::Result<Option<u32>> {
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(fresh));
        Ok(self
            .set_if_version(Self::MESH_SHARE_KEY, &encoded, "share", Some(expected))
            .await
            .map_err(|e| anyhow::anyhow!("mesh/share_key: {e}"))?
            .map(|i| i.current))
    }

    /// 241 §3.2: vault name of the mesh share ML-DSA-65 sibling key (32-byte seed, base64url, no
    /// padding), created and rotated alongside `mesh/share_key`.
    pub const MESH_SHARE_KEY_PQ: &'static str = "mesh/share_key_mldsa";

    /// The `mesh/share_key_mldsa` row's current version and 32-byte seed — no minting.
    pub fn mesh_share_key_pq_if_set(&self) -> anyhow::Result<Option<(u32, Zeroizing<[u8; 32]>)>> {
        self.get_versioned(Self::MESH_SHARE_KEY_PQ)
            .map(|(v, s)| Ok((v, decode_key32(Self::MESH_SHARE_KEY_PQ, &s)?)))
            .transpose()
    }

    /// 241 §3.2: the mesh share ML-DSA-65 seed, minted when missing only when `holder` (synced
    /// lease holder), matching [`Self::mesh_share_key`].
    pub async fn mesh_share_key_pq(
        &self,
        holder: bool,
    ) -> anyhow::Result<(u32, Zeroizing<[u8; 32]>)> {
        if let Some(k) = self.mesh_share_key_pq_if_set()? {
            return Ok(k);
        }
        if !holder {
            anyhow::bail!("mesh/share_key_mldsa: only the mesh's lease holder creates it");
        }
        let fresh: Zeroizing<[u8; 32]> = Zeroizing::new(rand::random());
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(*fresh));
        let wrote = self
            .set_if_version(Self::MESH_SHARE_KEY_PQ, &encoded, "share", None)
            .await
            .map_err(|e| anyhow::anyhow!("mesh/share_key_mldsa: {e}"))?;
        if wrote.is_none() {
            self.refresh().await?;
        }
        self.mesh_share_key_pq_if_set()?
            .ok_or_else(|| anyhow::anyhow!("mesh/share_key_mldsa: written but no row"))
    }

    /// 241 §3.2: compare-and-set `mesh/share_key_mldsa` during a rekey (`expected = None` creates
    /// version 1 when upgrading a pre-PQ mesh; `Some(v)` replaces version `v`).
    pub async fn replace_mesh_share_key_pq(
        &self,
        fresh: &[u8; 32],
        expected: Option<u32>,
    ) -> anyhow::Result<Option<u32>> {
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(fresh));
        Ok(self
            .set_if_version(Self::MESH_SHARE_KEY_PQ, &encoded, "share", expected)
            .await
            .map_err(|e| anyhow::anyhow!("mesh/share_key_mldsa: {e}"))?
            .map(|i| i.current))
    }

    /// The mesh's own X25519 static private key (69 decision 1), 32 bytes:
    /// the row `mesh/device_key` (value = base64url, no padding), created by
    /// the first caller with `set_if_version(expected = None)`. A race loser
    /// (`Ok(None)`) re-reads and uses the winner's key, so every engine of the
    /// mesh derives the same device id.
    pub async fn mesh_device_key(&self) -> anyhow::Result<Zeroizing<[u8; 32]>> {
        let decode = Self::decode_mesh_key;
        if let Some(k) = self.mesh_device_key_if_set()? {
            return Ok(k);
        }
        let mut fresh = Zeroizing::new([0u8; 32]);
        rand::fill(&mut *fresh);
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(fresh.as_slice()));
        match self
            .set_if_version(Self::MESH_DEVICE_KEY, &encoded, "link", None)
            .await
        {
            Ok(Some(_)) => Ok(fresh),
            Ok(None) => {
                // Lost the race: another engine (or task) wrote first; its
                // replicated row is what `refresh` just loaded.
                self.refresh().await?;
                let v = self
                    .get(Self::MESH_DEVICE_KEY, 0)
                    .ok_or_else(|| anyhow::anyhow!("mesh/device_key: lost the race but no row"))?;
                decode(&v)
            }
            Err(e) => Err(anyhow::anyhow!("mesh/device_key: {e}")),
        }
    }

    /// The mesh's independent ML-KEM-768 seed (241 §3.5), 64 bytes (`d ‖ z`):
    /// the row `mesh/device_mlkem_key` (value = base64url, no padding, 86 chars),
    /// created by the first caller with `set_if_version(expected = None)`. A race
    /// loser (`Ok(None)`) re-reads and uses the winner's seed.
    pub async fn mesh_device_mlkem_key(&self) -> anyhow::Result<Zeroizing<[u8; 64]>> {
        if let Some(k) = self.mesh_device_mlkem_key_if_set()? {
            return Ok(k);
        }
        let mut fresh = Zeroizing::new([0u8; 64]);
        rand::fill(&mut *fresh);
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(fresh.as_slice()));
        match self
            .set_if_version(Self::MESH_DEVICE_MLKEM_KEY, &encoded, "link", None)
            .await
        {
            Ok(Some(_)) => Ok(fresh),
            Ok(None) => {
                self.refresh().await?;
                let v = self.get(Self::MESH_DEVICE_MLKEM_KEY, 0).ok_or_else(|| {
                    anyhow::anyhow!("mesh/device_mlkem_key: lost the race but no row")
                })?;
                Self::decode_mesh_mlkem_key(&v)
            }
            Err(e) => Err(anyhow::anyhow!("mesh/device_mlkem_key: {e}")),
        }
    }

    /// The mesh's independent ML-DSA-65 seed (241 link-3 §3), 32 bytes:
    /// the row `mesh/device_mldsa_key` (value = base64url, no padding, 43 chars),
    /// created by the first caller with `set_if_version(expected = None)`. A race
    /// loser (`Ok(None)`) re-reads and uses the winner's seed.
    pub async fn mesh_device_mldsa_key(&self) -> anyhow::Result<Zeroizing<[u8; 32]>> {
        if let Some(k) = self.mesh_device_mldsa_key_if_set()? {
            return Ok(k);
        }
        let mut fresh = Zeroizing::new([0u8; 32]);
        rand::fill(&mut *fresh);
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(fresh.as_slice()));
        match self
            .set_if_version(Self::MESH_DEVICE_MLDSA_KEY, &encoded, "link", None)
            .await
        {
            Ok(Some(_)) => Ok(fresh),
            Ok(None) => {
                self.refresh().await?;
                let v = self.get(Self::MESH_DEVICE_MLDSA_KEY, 0).ok_or_else(|| {
                    anyhow::anyhow!("mesh/device_mldsa_key: lost the race but no row")
                })?;
                Self::decode_mesh_mldsa_key(&v)
            }
            Err(e) => Err(anyhow::anyhow!("mesh/device_mldsa_key: {e}")),
        }
    }

    /// 216 D9: the 32-byte key that MACs `plugins/grants.yaml`, created on first use. Kept in the
    /// local-only `meta` table under [`PLUGINS_GRANTS_KEY`], sealed with this engine's key: it
    /// never replicates, so an approval made here verifies on no other engine of the mesh.
    pub async fn plugins_grants_key(&self) -> anyhow::Result<Zeroizing<[u8; 32]>> {
        let _creating = self.keylock.lock().await;
        if let Some(sealed) = store::meta_get(&self.pool, PLUGINS_GRANTS_KEY).await? {
            return open_bytes(&self.key, PLUGINS_GRANTS_AAD, &sealed)
                .and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok())
                .map(Zeroizing::new)
                .ok_or_else(|| {
                    anyhow::anyhow!("{PLUGINS_GRANTS_KEY}: does not open with this engine's key")
                });
        }
        let fresh = Zeroizing::new(rand::random::<[u8; 32]>());
        let sealed = seal(&self.key, PLUGINS_GRANTS_AAD, &*fresh);
        store::meta_put(&self.pool, PLUGINS_GRANTS_KEY, &sealed).await?;
        Ok(fresh)
    }

    /// 221 D11: the engine-local `meta` row `name` (`ext/<backend>/<conn>/<key>`), opened with this
    /// engine's key. `Err` when it does not open (another engine's database, tampering).
    pub async fn local_secret(&self, name: &str) -> anyhow::Result<Option<Zeroizing<Vec<u8>>>> {
        match store::meta_get(&self.pool, name).await? {
            None => Ok(None),
            Some(sealed) => open_bytes(&self.key, name.as_bytes(), &sealed)
                .map(Some)
                .ok_or_else(|| anyhow::anyhow!("{name}: does not open with this engine's key")),
        }
    }

    /// Write [`Vault::local_secret`] `name`, sealed with this engine's key; it never replicates.
    pub async fn set_local_secret(&self, name: &str, plain: &[u8]) -> anyhow::Result<()> {
        store::meta_put(&self.pool, name, &seal(&self.key, name.as_bytes(), plain)).await
    }

    /// Delete every engine-local `meta` row under `prefix` (a removed connection's `ext/…/`).
    pub async fn delete_local_prefix(&self, prefix: &str) -> anyhow::Result<()> {
        store::meta_delete_prefix(&self.pool, prefix).await
    }

    /// `nonce ‖ XChaCha20-Poly1305(mesh key, aad)` — for callers that keep a
    /// value in their own replicated table but want it sealed like a vault
    /// row (69: link's `pending.psk_sealed`).
    pub fn seal_with_mesh_key(&self, aad: &[u8], plain: &[u8]) -> Vec<u8> {
        seal(&self.mesh_key(), aad, plain)
    }

    /// Inverse of [`Vault::seal_with_mesh_key`]: the current key, then the retained ones
    /// (183 §6.9.11); `None` = no held key, wrong aad or damaged bytes.
    pub fn open_with_mesh_key(&self, aad: &[u8], bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        self.ring().open("", aad, bytes)
    }

    /// 183 §6.9.11: `bytes` re-sealed under the current key when they open only under a
    /// retained one; `None` when they already open under the current key, or under none.
    pub fn reseal_with_mesh_key(&self, aad: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
        let ring = self.ring();
        if open_bytes(&ring.current.key, aad, bytes).is_some() {
            return None;
        }
        let plain = ring.open("", aad, bytes)?;
        Some(seal(&ring.current.key, aad, &plain))
    }

    /// Newest mtime of the sqlite file or its WAL: moves on every write by
    /// anyone (a peer's rows applied here, another process). The plugin polls
    /// it to know when to [`Vault::refresh`].
    pub fn disk_stamp(&self) -> Option<SystemTime> {
        let mut wal = self.path.as_os_str().to_owned();
        wal.push("-wal");
        mtime(&self.path)
            .into_iter()
            .chain(mtime(Path::new(&wal)))
            .max()
    }

    /// Rebuild the in-memory copy from the tables: per name the current
    /// version and the [`KEEP`] − 1 below it. Each row opens with the key its `key_id`
    /// names (`''`: by trial, 183 §6.9.4). A row under a key this engine does not hold keeps
    /// its previous in-memory value (W-38) and its key id goes to [`Vault::missing_keys`];
    /// any other row that does not open is skipped with a warning.
    pub async fn refresh(&self) -> anyhow::Result<()> {
        if self.is_sealed() {
            return Ok(());
        }
        let (rows, current) = store::rows(&self.pool).await?;
        let ring = self.ring();
        let mut missing = std::collections::BTreeSet::new();
        let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
        let prev = self.read();
        for r in rows {
            let Some(&cur) = current.get(&r.name) else {
                continue;
            };
            if r.version > cur {
                continue;
            }
            let entry = entries.entry(r.name.clone()).or_insert_with(|| Entry {
                note: r.note.clone(),
                versions: Vec::new(),
            });
            if entry.versions.len() >= KEEP {
                continue;
            }
            let id = store::id(&r.name, r.version);
            let value = match ring.open(&r.key_id, id.as_bytes(), &r.ciphertext) {
                Some(plain) => match String::from_utf8(plain.to_vec()).map(Zeroizing::new) {
                    Ok(v) => v,
                    Err(_) => {
                        tracing::warn!("secrets: {id} is not UTF-8; skipped");
                        continue;
                    }
                },
                None if !r.key_id.is_empty() && ring.get(&r.key_id).is_none() => {
                    missing.insert(r.key_id.clone());
                    let kept = prev
                        .entries
                        .get(&r.name)
                        .and_then(|e| e.versions.iter().find(|v| v.v == r.version));
                    match kept {
                        Some(v) => v.value.clone(),
                        None => {
                            tracing::warn!(
                                "secrets: {id}: key {} not held; waiting for the vault key from the mesh",
                                r.key_id
                            );
                            continue;
                        }
                    }
                }
                None => {
                    tracing::warn!("secrets: {id} does not open under any held mesh key; skipped");
                    continue;
                }
            };
            if r.version == cur {
                entry.note = r.note;
            }
            entry.versions.push(Version {
                v: r.version,
                value,
                created: rfc3339(r.updated_ms),
                source: r.source,
                ms: r.updated_ms,
                expires_ms: r.expires_ms,
            });
        }
        drop(prev);
        drop(ring);
        *self.missing.write().unwrap_or_else(PoisonError::into_inner) = missing;
        entries.retain(|_, e| !e.versions.is_empty());
        let mut g = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        g.scrubber = scrubber(&entries, &g.external);
        g.entries = entries;
        drop(g);
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        Ok(())
    }

    /// `back` = 0 current, 1 previous, …; `None` when the name or version
    /// does not exist.
    pub fn get(&self, name: &str, back: u8) -> Option<Zeroizing<String>> {
        self.read()
            .entries
            .get(name)?
            .versions
            .get(usize::from(back))
            .map(|v| v.value.clone())
    }

    /// Whether `name` has a version `back` steps back (`0` = current), without
    /// reading or copying its value.
    pub fn contains(&self, name: &str, back: u8) -> bool {
        self.read()
            .entries
            .get(name)
            .is_some_and(|e| e.versions.get(usize::from(back)).is_some())
    }

    /// The current version number and value of `name`, for a
    /// [`Vault::set_if_version`] precondition.
    pub fn get_versioned(&self, name: &str) -> Option<(u32, Zeroizing<String>)> {
        let g = self.read();
        let cur = g.entries.get(name)?.versions.first()?;
        Some((cur.v, cur.value.clone()))
    }

    /// Every user-facing secret, sorted by name. Never a value; never a
    /// backend row (`oauth/*`, `mesh/*` — anything with a `/`).
    pub fn list(&self) -> Vec<SecretInfo> {
        self.read()
            .entries
            .iter()
            .filter(|(name, _)| !name.contains('/'))
            .map(|(name, e)| info(name, e))
            .collect()
    }

    /// One name's info, backend rows included.
    fn info_of(&self, name: &str) -> Option<SecretInfo> {
        self.read().entries.get(name).map(|e| info(name, e))
    }

    /// Push a new version (`v` monotonic per name, ≤ [`KEEP`] kept). The same
    /// value as the current version returns the current info and writes
    /// nothing. `note: None` keeps the old note (`""` for a new name). The new
    /// version never expires: a plain replace clears an expiry an earlier write set.
    pub async fn set(
        &self,
        name: &str,
        value: &str,
        note: Option<&str>,
        source: &str,
    ) -> Result<SecretInfo, String> {
        self.set_expiring(name, value, note, source, None).await
    }

    /// [`Vault::set`] whose new version expires at `expires_ms` (absolute Unix ms;
    /// `None` = never): the sweeper then deletes the name, and a placeholder for it
    /// fails from that moment. The same value with a different expiry is a new version.
    pub async fn set_expiring(
        &self,
        name: &str,
        value: &str,
        note: Option<&str>,
        source: &str,
        expires_ms: Option<u64>,
    ) -> Result<SecretInfo, String> {
        if !valid_name(name) {
            return Err(format!(
                "invalid secret name {name:?}; names are [A-Za-z0-9_.-]{{1,64}}"
            ));
        }
        self.write(name, value, note, source, None, expires_ms)
            .await?
            .ok_or_else(|| format!("{name}: concurrent write; retry"))
    }

    /// The current version's expiry (absolute Unix ms), backend rows included.
    pub fn expires_ms(&self, name: &str) -> Option<u64> {
        self.read().entries.get(name)?.versions.first()?.expires_ms
    }

    /// The soonest expiry of any secret; `None` when nothing expires.
    pub fn next_expiry(&self) -> Option<u64> {
        self.read()
            .entries
            .values()
            .filter_map(|e| e.versions.first()?.expires_ms)
            .min()
    }

    /// Names whose current version expired at or before `now_ms`.
    pub fn expired(&self, now_ms: u64) -> Vec<String> {
        self.read()
            .entries
            .iter()
            .filter(|(_, e)| {
                e.versions
                    .first()
                    .and_then(|v| v.expires_ms)
                    .is_some_and(|t| t <= now_ms)
            })
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// A receiver that sees every [`Vault::refresh`] (own writes, a peer's rows): the
    /// expiry sweeper re-arms its timer on it.
    pub fn watch_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// [`Vault::set`] only if the current version is `expected` (`None` = the
    /// name does not exist yet): `Ok(None)` when it is not — the caller
    /// re-reads (67 §4.4, the OAuth refresher). Accepts `oauth/<ns>` names.
    pub async fn set_if_version(
        &self,
        name: &str,
        value: &str,
        source: &str,
        expected: Option<u32>,
    ) -> Result<Option<SecretInfo>, String> {
        if !writable_name(name) {
            return Err(format!("invalid secret name {name:?}"));
        }
        self.write(name, value, None, source, Some(expected), None)
            .await
    }

    /// Copy version `back` (1..=4) to the top as a new version, source `restore vN`.
    pub async fn restore(&self, name: &str, back: u8) -> Result<SecretInfo, String> {
        if !(1..=4).contains(&back) {
            return Err(format!("back: {back} is not in 1..=4"));
        }
        let (value, source) = {
            let g = self.read();
            let entry = g.entries.get(name).ok_or_else(|| unknown(name))?;
            let old = entry.versions.get(usize::from(back)).ok_or_else(|| {
                format!(
                    "{name} has {} versions; back: {back} does not exist",
                    entry.versions.len()
                )
            })?;
            (old.value.clone(), format!("restore v{}", old.v))
        };
        // A restore always writes: the same-value short cut is skipped by design.
        self.write_row(name, &value, None, &source, None, None, true)
            .await?
            .ok_or_else(|| format!("{name}: concurrent write; retry"))
    }

    /// Remove the name and every version.
    pub async fn delete(&self, name: &str) -> Result<(), String> {
        self.delete_where(name, Guard::None).await.map(|_| ())
    }

    /// 221 D24: [`Vault::delete`], but only while `confirm` is still the current version (read
    /// inside the transaction). Returns how many versions went.
    pub async fn delete_confirmed(&self, name: &str, confirm: u32) -> Result<u64, String> {
        self.delete_where(name, Guard::Version(confirm))
            .await
            .map(Option::unwrap_or_default)
    }

    /// [`Vault::delete`] — the same rows, so the deletion replicates the same way —
    /// but only while the current version (read inside the transaction) still
    /// expires at or before `now_ms`: a replace that landed meanwhile keeps the
    /// secret. `Ok(false)` when it no longer expires or is already gone.
    pub async fn delete_expired(&self, name: &str, now_ms: u64) -> Result<bool, String> {
        match self.delete_where(name, Guard::ExpiredBy(now_ms)).await {
            Err(e) if e == unknown(name) => Ok(false),
            r => r.map(|n| n.is_some()),
        }
    }

    /// One transaction: the pointer and every `vault` row of `name`, when `guard` holds
    /// (`Ok(None)` when an expiry guard does not; `Err` when a version guard does not).
    /// `Ok(Some(n))`: `n` version rows went.
    async fn delete_where(&self, name: &str, guard: Guard) -> Result<Option<u64>, String> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| e.to_string())?;
        match guard {
            Guard::None => {}
            Guard::ExpiredBy(now) => {
                let expires: Option<Option<i64>> = sqlx::query_scalar(
                    "SELECT v.expires_ms FROM vault_current c JOIN vault v \
                     ON v.name = c.name AND v.version = c.version WHERE c.name = ?",
                )
                .bind(name)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
                if !expires.flatten().is_some_and(|t| t as u64 <= now) {
                    return Ok(None);
                }
            }
            Guard::Version(confirm) => {
                let current: Option<i64> =
                    sqlx::query_scalar("SELECT version FROM vault_current WHERE name = ?")
                        .bind(name)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(|e| e.to_string())?;
                match current {
                    None => return Err(unknown(name)),
                    Some(v) if v != i64::from(confirm) => {
                        return Err(format!(
                            "{name} is at v{v}, not v{confirm}; secret_list shows the current version"
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        let gone = sqlx::query("DELETE FROM vault_current WHERE name = ?")
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?
            .rows_affected();
        if gone == 0 {
            return Err(unknown(name));
        }
        let versions = sqlx::query("DELETE FROM vault WHERE name = ?")
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?
            .rows_affected();
        tx.commit().await.map_err(|e| e.to_string())?;
        self.refresh().await.map_err(|e| format!("{e:#}"))?;
        Ok(Some(versions))
    }

    /// Replace every unescaped `{{secret:NAME}}` / `{{secret:NAME:-N}}` in every
    /// string leaf of `args` (keys untouched); returns the count of expanded
    /// placeholders. A single backslash immediately before a placeholder
    /// (`\{{secret:NAME}}`) escapes it: the backslash is stripped and the
    /// literal placeholder text is kept without resolution (double-backslash
    /// escaping is not supported). Err on the first unknown name or version —
    /// `args` may then be partially expanded, so the caller must not dispatch
    /// it. An external reference is an error here ([`Vault::expand_with`] takes
    /// the fetched values).
    pub fn expand(&self, args: &mut serde_json::Value) -> Result<usize, String> {
        self.expand_with(args, &Fetched::default())
    }

    /// [`Vault::expand`], with external placeholders (221 §3.3) replaced from `fetched`. One
    /// missing from it is an error: `resolve_external` fills every reference first, so that is
    /// a caller without external support (`mcp::expand`, jobs) or a bug.
    pub fn expand_with(
        &self,
        args: &mut serde_json::Value,
        fetched: &Fetched,
    ) -> Result<usize, String> {
        let sealed = self.sealed_err();
        let g = self.read();
        let now = now_ms();
        let mut n = 0;
        strings(args, &mut |s| {
            if !s.contains("{{secret:") {
                return Ok(());
            }
            let mut out = String::new();
            let mut last = 0;
            let mut changed = false;
            for c in placeholder_re().captures_iter(s) {
                let m = c.get(0).expect("group 0 always exists");
                if is_escaped(s, m.start()) {
                    out.push_str(&s[last..m.start() - 1]);
                    out.push_str(m.as_str());
                    last = m.end();
                    changed = true;
                    continue;
                }
                if let Some(msg) = &sealed {
                    return Err(msg.clone());
                }
                let found = match c.get(4) {
                    Some(name) => {
                        let back = c.get(5).map_or(0, |m| m.as_str().parse().unwrap_or(0));
                        lookup(&g.entries, name.as_str(), back, now)
                    }
                    None => fetched.get(m.as_str()).ok_or_else(|| {
                        format!(
                            "{} was not resolved: external secrets expand only in a tool call",
                            m.as_str()
                        )
                    }),
                };
                let value = found?;
                out.push_str(&s[last..m.start()]);
                out.push_str(value);
                last = m.end();
                n += 1;
                changed = true;
            }
            if changed {
                out.push_str(&s[last..]);
                *s = out;
            }
            Ok(())
        })?;
        Ok(n)
    }

    /// Whether `name` may be displayed to the owner on a `secret_show` card. Refuses internal
    /// backend rows (any name with `/`: `mesh/*`, `oauth/*`, `share/*`, …), while allowing Send
    /// link and password secrets so the owner can reveal and copy them on their own card without
    /// the value ever entering the model's context.
    pub fn show_source_allowed(&self, name: &str) -> Result<(), String> {
        if name.contains('/') {
            return Err(format!("{name} is not a user secret"));
        }
        Ok(())
    }

    /// 221 R1: whether the agent may copy `name`'s value elsewhere (an external manager, a Send
    /// source or password). Refuses backend rows (any name with `/`: `mesh/*`, `oauth/*`,
    /// `share/*`, …) and Send link/password secrets (current version source
    /// [`crate::tools_send::SEND_SOURCE`]). An unknown name passes; the caller reports it.
    pub fn copy_source_allowed(&self, name: &str) -> Result<(), String> {
        self.show_source_allowed(name)?;
        if self.is_send_link(name) {
            return Err(format!(
                "{name} is a Send link or password; it is never copied"
            ));
        }
        Ok(())
    }

    /// Whether `name` is a Send link or password secret: its current version was written by
    /// `secret_send_create` ([`crate::tools_send::SEND_SOURCE`]).
    pub(crate) fn is_send_link(&self, name: &str) -> bool {
        self.read()
            .entries
            .get(name)
            .and_then(|e| e.versions.first())
            .is_some_and(|v| crate::tools_send::is_send_secret(&v.source))
    }

    /// 221 §3.4: scrub `value` back to `placeholder` in tool output from now on, for the life of
    /// the process (an external value fetched for a call). Never written anywhere. A value
    /// shorter than [`MIN_REDACT`] chars is never scrubbed, so it is not kept. At most
    /// [`MAX_EXTERNAL`] values are kept; past that the oldest goes first (R10).
    pub fn remember_external(&self, placeholder: &str, value: &str) {
        if value.chars().count() < MIN_REDACT {
            return;
        }
        let mut g = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = g
            .external
            .iter()
            .position(|(p, v)| p == placeholder && v.as_str() == value)
        {
            // Most recently used last: a value still in use is evicted last.
            if i + 1 < g.external.len() {
                let hit = g.external.remove(i);
                g.external.push(hit);
                g.scrubber = scrubber(&g.entries, &g.external);
            }
            return;
        }
        if g.external.len() >= MAX_EXTERNAL {
            g.external.remove(0);
        }
        g.external
            .push((placeholder.to_owned(), Zeroizing::new(value.to_owned())));
        g.scrubber = scrubber(&g.entries, &g.external);
    }

    /// Every kept version of every value ≥ [`MIN_REDACT`] chars, and its
    /// standard base64, → `{{secret:NAME}}` (current) or `{{secret:NAME:-N}}`.
    /// One leftmost-longest pass; borrowed when nothing matches.
    ///
    /// Also learns surfaced secrets dynamically per design doc 232 §17.4 L7 / M9
    /// (`KEY=VALUE` secret-named lines whose values look secret, Kubernetes `Secret`
    /// base64 `data:`, and AWS STS `SecretAccessKey`/`SessionToken` fields), scoped to
    /// the active redaction session (if any).
    pub fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let session = ::tools::secrets::current_session()
            .unwrap_or_else(|| runtime::SessionId(uuid::Uuid::nil()));
        self.redact_for_session(session, text)
    }

    /// Session-scoped variant of [`Vault::redact`] (232 M9): any surfaced secrets learned
    /// from `text` are stored and scrubbed only within `session`.
    pub fn redact_for_session<'a>(
        &self,
        session: runtime::SessionId,
        text: &'a str,
    ) -> Cow<'a, str> {
        self.learn_surfaced_secrets_for_session(session, text);
        let g = self.read();
        let after_global = scrub(g.scrubber.as_ref(), text);
        let session_sc = g.learned.get(&session).and_then(|s| s.scrubber.as_ref());
        match (after_global, session_sc) {
            (Cow::Borrowed(s), Some(sc)) => scrub(Some(sc), s),
            (Cow::Owned(s), Some(sc)) => match scrub(Some(sc), &s) {
                Cow::Borrowed(_) => Cow::Owned(s),
                Cow::Owned(o) => Cow::Owned(o),
            },
            (other, None) => other,
        }
    }

    /// [`Vault::redact`] over every string in a JSON value.
    pub fn redact_value(&self, v: &mut serde_json::Value) {
        let session = ::tools::secrets::current_session()
            .unwrap_or_else(|| runtime::SessionId(uuid::Uuid::nil()));
        self.redact_value_for_session(session, v);
    }

    /// Session-scoped variant of [`Vault::redact_value`] (232 M9).
    pub fn redact_value_for_session(&self, session: runtime::SessionId, v: &mut serde_json::Value) {
        let mut to_learn = Vec::new();
        let _ = strings(v, &mut |s| {
            to_learn.extend(extract_surfaced_secrets(s));
            Ok(())
        });
        if !to_learn.is_empty() {
            self.learn_batch_for_session(session, to_learn);
        }
        let g = self.read();
        let global_sc = g.scrubber.as_ref();
        let session_sc = g.learned.get(&session).and_then(|s| s.scrubber.as_ref());
        if global_sc.is_none() && session_sc.is_none() {
            return;
        }
        let _ = strings(v, &mut |s| {
            if let Cow::Owned(o) = scrub(global_sc, s) {
                *s = o;
            }
            if let Cow::Owned(o) = scrub(session_sc, s) {
                *s = o;
            }
            Ok(())
        });
    }

    /// 232 §17.4 L7 / M9: scan tool output for newly surfaced secrets (`KEY=VALUE`
    /// secret-named lines with secret-looking values, Kubernetes Secret base64 `data:`,
    /// AWS STS `SecretAccessKey`/`SessionToken`) and remember them for the active session.
    pub fn learn_surfaced_secrets(&self, text: &str) {
        let session = ::tools::secrets::current_session()
            .unwrap_or_else(|| runtime::SessionId(uuid::Uuid::nil()));
        self.learn_surfaced_secrets_for_session(session, text);
    }

    /// Session-scoped variant of [`Vault::learn_surfaced_secrets`]. Only takes the write lock
    /// and rebuilds the session's automaton when at least one genuinely new value is added.
    /// Returns the number of newly learned values.
    pub fn learn_surfaced_secrets_for_session(
        &self,
        session: runtime::SessionId,
        text: &str,
    ) -> usize {
        let candidates = extract_surfaced_secrets(text);
        if candidates.is_empty() {
            return 0;
        }
        self.learn_batch_for_session(session, candidates)
    }

    /// Drop dynamically learned L7 secrets for `session` (e.g. on session end).
    pub fn clear_learned_session(&self, session: runtime::SessionId) {
        let has_session = self.read().learned.contains_key(&session);
        if !has_session {
            return;
        }
        let mut g = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        g.learned.remove(&session);
    }

    fn learn_batch_for_session(
        &self,
        session: runtime::SessionId,
        candidates: Vec<(String, String)>,
    ) -> usize {
        // Fast path under read lock: check if any candidate is genuinely new for this session.
        let needs_write = {
            let g = self.read();
            match g.learned.get(&session) {
                Some(sl) => candidates
                    .iter()
                    .any(|(_, val)| val.chars().count() >= MIN_REDACT && !sl.values.contains(val)),
                None => candidates
                    .iter()
                    .any(|(_, val)| val.chars().count() >= MIN_REDACT),
            }
        };
        if !needs_write {
            return 0;
        }

        let mut g = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        if !g.learned.contains_key(&session) && g.learned.len() >= MAX_LEARNED_SESSIONS {
            // Evict one arbitrary other session when over the session table cap (prefer non-nil).
            if let Some(evict) = g
                .learned
                .keys()
                .copied()
                .find(|k| *k != runtime::SessionId(uuid::Uuid::nil()))
                .or_else(|| g.learned.keys().copied().next())
            {
                g.learned.remove(&evict);
            }
        }
        let sl = g.learned.entry(session).or_default();
        let mut added = 0usize;
        for (ph, val) in candidates {
            if val.chars().count() < MIN_REDACT || sl.values.contains(&val) {
                continue;
            }
            if sl.entries.len() >= MAX_LEARNED_PER_SESSION && !sl.entries.is_empty() {
                let (_, evicted) = sl.entries.remove(0);
                sl.values.remove(evicted.as_str());
            }
            sl.values.insert(val.clone());
            sl.entries.push((ph, Zeroizing::new(val)));
            added += 1;
        }
        if added > 0 {
            sl.scrubber = scrubber_from_pairs(&sl.entries);
            sl.rebuilds += 1;
        }
        added
    }

    #[cfg(test)]
    fn learned_stats(&self, session: runtime::SessionId) -> (usize, usize) {
        let g = self.read();
        g.learned
            .get(&session)
            .map_or((0, 0), |sl| (sl.entries.len(), sl.rebuilds))
    }

    /// Byte ranges [`Vault::redact`] would replace, ascending and
    /// non-overlapping (51 §7.2).
    pub fn redact_spans(&self, text: &str) -> Vec<std::ops::Range<usize>> {
        self.read().scrubber.as_ref().map_or_else(Vec::new, |sc| {
            hits(sc, text).into_iter().map(|(r, _)| r).collect()
        })
    }

    /// Longest value [`Vault::redact_spans`] can match, in bytes; `0` = none.
    pub fn max_literal_len(&self) -> usize {
        self.read().scrubber.as_ref().map_or(0, |sc| sc.max_len)
    }

    /// 251 §4: the longest suffix of `text` that is a proper prefix of a value (or its
    /// base64) [`Vault::redact`] replaces, in bytes — the vault's own values and the ones the
    /// current redaction session learned. `0` when none could start there.
    pub fn partial_tail(&self, text: &str) -> usize {
        let session = ::tools::secrets::current_session()
            .unwrap_or_else(|| runtime::SessionId(uuid::Uuid::nil()));
        let g = self.read();
        let global = g.scrubber.as_ref().map_or(0, |sc| tail_in(sc, text));
        let learned = g
            .learned
            .get(&session)
            .and_then(|s| s.scrubber.as_ref())
            .map_or(0, |sc| tail_in(sc, text));
        global.max(learned)
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`Vault::write_row`] with the same-value short cut.
    async fn write(
        &self,
        name: &str,
        value: &str,
        note: Option<&str>,
        source: &str,
        expected: Option<Option<u32>>,
        expires_ms: Option<u64>,
    ) -> Result<Option<SecretInfo>, String> {
        self.write_row(name, value, note, source, expected, expires_ms, false)
            .await
    }

    /// One transaction: read the pointer, check `expected` (`Some(x)` = the
    /// current version must be `x`, `None` = any), insert the row, move the
    /// pointer with the old version as the `WHERE`, prune below [`KEEP`].
    /// `Ok(None)` = precondition failed or the pointer moved underneath.
    ///
    /// ponytail: two engines writing the same name in one sync gap mint the
    /// same `(name, version)` id; per-column LWW then picks one ciphertext and
    /// the `vault_current` pointer picks one winner. Rare, and a re-set fixes it.
    #[allow(clippy::too_many_arguments)]
    async fn write_row(
        &self,
        name: &str,
        value: &str,
        note: Option<&str>,
        source: &str,
        expected: Option<Option<u32>>,
        expires_ms: Option<u64>,
        force: bool,
    ) -> Result<Option<SecretInfo>, String> {
        let e = |e: sqlx::Error| e.to_string();
        let cached = {
            let g = self.read();
            g.entries.get(name).map(|e| {
                (
                    e.versions.first().map(|v| v.v),
                    e.versions.first().is_some_and(|cur| {
                        cur.value.as_str() == value && cur.expires_ms == expires_ms
                    }),
                    e.note.clone(),
                )
            })
        };
        if !force
            && let Some((cur, true, _)) = &cached
            && expected.is_none_or(|x| x == *cur)
        {
            return Ok(self.info_of(name));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(e)?;
        let cur: Option<u32> =
            sqlx::query_scalar::<_, i64>("SELECT version FROM vault_current WHERE name = ?")
                .bind(name)
                .fetch_optional(&mut *tx)
                .await
                .map_err(e)?
                .map(|v| v as u32);
        if let Some(exp) = expected
            && exp != cur
        {
            return Ok(None);
        }
        let note = match note {
            Some(n) => n.to_owned(),
            None => cached.map(|c| c.2).unwrap_or_default(),
        };
        let version = cur.map_or(1, |c| c + 1);
        let id = store::id(name, version);
        let now = now_ms();
        let (key, key_id) = self.current();
        sqlx::query(
            "INSERT INTO vault (id, name, version, ciphertext, note, source, updated_ms, key_id, expires_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(name)
        .bind(i64::from(version))
        .bind(seal(&key, id.as_bytes(), value.as_bytes()))
        .bind(&note)
        .bind(source)
        .bind(now as i64)
        .bind(&key_id)
        .bind(expires_ms.map(|t| t as i64))
        .execute(&mut *tx)
        .await
        .map_err(e)?;
        let moved = match cur {
            Some(c) => {
                sqlx::query("UPDATE vault_current SET version = ? WHERE name = ? AND version = ?")
                    .bind(i64::from(version))
                    .bind(name)
                    .bind(i64::from(c))
                    .execute(&mut *tx)
                    .await
                    .map_err(e)?
                    .rows_affected()
            }
            None => {
                sqlx::query("INSERT OR IGNORE INTO vault_current (name, version) VALUES (?, ?)")
                    .bind(name)
                    .bind(i64::from(version))
                    .execute(&mut *tx)
                    .await
                    .map_err(e)?
                    .rows_affected()
            }
        };
        if moved != 1 {
            return Ok(None);
        }
        sqlx::query("DELETE FROM vault WHERE name = ? AND version <= ?")
            .bind(name)
            .bind(i64::from(version) - KEEP as i64)
            .execute(&mut *tx)
            .await
            .map_err(e)?;
        tx.commit().await.map_err(e)?;
        self.refresh().await.map_err(|e| format!("{e:#}"))?;
        Ok(self.info_of(name))
    }

    /// First start after 67: the single-file vault becomes rows (names the
    /// table already has are left alone), then the file is renamed
    /// `secrets.vault.migrated`.
    async fn migrate_legacy(&self, path: &Path) -> anyhow::Result<()> {
        let Some(entries) = load_legacy(path, &self.key)? else {
            return Ok(());
        };
        let (mesh_key, key_id) = self.current();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut n = 0;
        for (name, e) in &entries {
            if self.read().entries.contains_key(name) {
                continue;
            }
            let Some(cur) = e.versions.first() else {
                continue;
            };
            for v in &e.versions {
                let id = store::id(name, v.v);
                let ms = chrono::DateTime::parse_from_rfc3339(&v.created)
                    .map_or_else(|_| now_ms(), |t| t.timestamp_millis() as u64);
                sqlx::query(
                    "INSERT OR IGNORE INTO vault (id, name, version, ciphertext, note, source, updated_ms, key_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&id)
                .bind(name)
                .bind(i64::from(v.v))
                .bind(seal(&mesh_key, id.as_bytes(), v.value.as_bytes()))
                .bind(&e.note)
                .bind(&v.source)
                .bind(ms as i64)
                .bind(&key_id)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query("INSERT OR IGNORE INTO vault_current (name, version) VALUES (?, ?)")
                .bind(name)
                .bind(i64::from(cur.v))
                .execute(&mut *tx)
                .await?;
            n += 1;
        }
        tx.commit().await?;
        let mut moved = path.as_os_str().to_owned();
        moved.push(".migrated");
        std::fs::rename(path, &moved).with_context(|| format!("rename {}", path.display()))?;
        tracing::info!(
            "migrated {n} secrets from {} into secrets.sqlite",
            path.display()
        );
        self.refresh().await
    }

    /// 37 §3.6: move `credentials.yaml` into the vault and unlink it. A parse
    /// or write failure leaves the file where it is.
    async fn import(&self, path: &Path) {
        let Ok(text) = std::fs::read_to_string(path).map(Zeroizing::new) else {
            return;
        };
        let rows = match serde_yaml::from_str::<Option<HashMap<String, String>>>(&text) {
            Ok(rows) => rows.unwrap_or_default(),
            Err(e) => {
                tracing::warn!("{}: {e}; not imported", path.display());
                return;
            }
        };
        let (mut n, mut failed) = (0, false);
        for (name, value) in rows.iter().filter(|(_, v)| !v.trim().is_empty()) {
            match self
                .set(
                    name,
                    value.trim(),
                    Some("imported from credentials.yaml"),
                    "import",
                )
                .await
            {
                Ok(_) => n += 1,
                Err(e) => {
                    failed = true;
                    tracing::warn!("credentials.yaml: {name}: {e}");
                }
            }
        }
        if failed {
            tracing::warn!(
                "{}: some keys were not imported; the file was kept",
                path.display()
            );
            return;
        }
        match std::fs::remove_file(path) {
            Ok(()) => tracing::info!(
                "imported {n} keys from credentials.yaml into the vault; the file was removed"
            ),
            Err(e) => tracing::warn!(
                "imported {n} keys from credentials.yaml but could not remove it: {e}"
            ),
        }
    }
}

fn unknown(name: &str) -> String {
    format!("unknown secret {name}; secret_list shows the names")
}

fn rfc3339(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `nonce ‖ XChaCha20-Poly1305(key, aad)`.
fn seal(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE] = rand::random();
    let sealed = XChaCha20Poly1305::new(key.into())
        .encrypt(&nonce.into(), Payload { msg: plain, aad })
        .expect("XChaCha20-Poly1305 encrypt cannot fail on in-memory data");
    let mut out = Vec::with_capacity(NONCE + sealed.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    out
}

/// Inverse of [`seal`]; `None` = wrong key, wrong aad or damaged bytes.
fn open_bytes(key: &[u8; 32], aad: &[u8], bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    if bytes.len() <= NONCE {
        return None;
    }
    let (nonce, sealed) = bytes.split_at(NONCE);
    let nonce: [u8; NONCE] = nonce.try_into().ok()?;
    XChaCha20Poly1305::new(key.into())
        .decrypt(&nonce.into(), Payload { msg: sealed, aad })
        .ok()
        .map(Zeroizing::new)
}

/// The value `back` versions behind the current, with the placeholder-style error texts.
/// A secret whose current version expired at or before `now` resolves to nothing, at any
/// `back`, even before the sweeper deleted it.
fn lookup<'a>(
    entries: &'a BTreeMap<String, Entry>,
    name: &str,
    back: usize,
    now: u64,
) -> Result<&'a str, String> {
    let e = entries.get(name).ok_or_else(|| unknown(name))?;
    if let Some(t) = e.versions.first().and_then(|v| v.expires_ms)
        && t <= now
    {
        return Err(format!(
            "secret {name} expired at {}",
            crate::expiry::local_time(t)
        ));
    }
    e.versions
        .get(back)
        .map(|v| v.value.as_str())
        .ok_or_else(|| {
            format!(
                "{name} has {} versions; :-{back} does not exist",
                e.versions.len()
            )
        })
}

fn info(name: &str, e: &Entry) -> SecretInfo {
    let cur = e.versions.first();
    SecretInfo {
        name: name.to_owned(),
        note: e.note.clone(),
        source: "local".to_owned(),
        current: cur.map_or(0, |c| c.v),
        versions: e
            .versions
            .iter()
            .map(|v| VersionInfo {
                v: v.v,
                created: v.created.clone(),
                source: v.source.clone(),
            })
            .collect(),
        updated: cur.map(|c| c.created.clone()).unwrap_or_default(),
        expires: cur.and_then(|c| c.expires_ms).map(crate::expiry::rfc3339),
    }
}

/// Visit every string leaf (object keys excluded); stops at the first Err.
fn strings(
    v: &mut serde_json::Value,
    f: &mut impl FnMut(&mut String) -> Result<(), String>,
) -> Result<(), String> {
    match v {
        serde_json::Value::String(s) => f(s),
        serde_json::Value::Array(a) => a.iter_mut().try_for_each(|v| strings(v, f)),
        serde_json::Value::Object(o) => o.values_mut().try_for_each(|v| strings(v, f)),
        _ => Ok(()),
    }
}

/// The longest suffix of `text` that is a proper prefix of one of `sc`'s patterns, in bytes.
fn tail_in(sc: &Scrubber, text: &str) -> usize {
    let b = text.as_bytes();
    let from = b.len().saturating_sub(sc.max_len.saturating_sub(1));
    (from..b.len())
        .find(|&i| {
            let t = &b[i..];
            sc.patterns
                .iter()
                .any(|p| p.len() > t.len() && p.as_bytes().starts_with(t))
        })
        .map_or(0, |i| b.len() - i)
}

/// Matches with their placeholder index, outside every placeholder this
/// scrubber itself emits that is already in `text`: masking is idempotent, so
/// a secret whose value is part of a placeholder (its own name, say) never
/// rewrites it. Only an exact emitted placeholder is skipped; any other
/// `{{secret:` text (a fake one around a value, an unknown name, `env`
/// output before a JSON close) is scanned like the rest.
fn hits(sc: &Scrubber, text: &str) -> Vec<(std::ops::Range<usize>, usize)> {
    let mut held: Vec<std::ops::Range<usize>> = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("{{secret:") {
        let start = from + i;
        let window = &text.as_bytes()[start..text.len().min(start + sc.held_max)];
        match window.windows(2).position(|w| w == b"}}") {
            Some(j) if sc.held.contains(&text[start..start + j + 2]) => {
                held.push(start..start + j + 2);
                from = start + j + 2;
            }
            // `{` is one byte: still a char boundary.
            _ => from = start + 1,
        }
    }
    let mut out = Vec::new();
    let mut base = 0;
    let ends = held.iter().map(|h| (h.start, h.end));
    for (stop, resume) in ends.chain([(text.len(), text.len())]) {
        out.extend(
            sc.ac
                .find_iter(&text[base..stop])
                .map(|m| (base + m.start()..base + m.end(), m.pattern().as_usize())),
        );
        base = resume;
    }
    out
}

fn scrub<'a>(sc: Option<&Scrubber>, text: &'a str) -> Cow<'a, str> {
    let Some(sc) = sc else {
        return Cow::Borrowed(text);
    };
    let mut out = String::new();
    let mut last = 0;
    for (r, p) in hits(sc, text) {
        out.push_str(&text[last..r.start]);
        out.push_str(&sc.placeholders[p]);
        last = r.end;
    }
    if last == 0 && out.is_empty() {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[last..]);
    Cow::Owned(out)
}

/// Newest version first per name and each text once, so a value two
/// versions share (a restore) reports the current placeholder. Then the
/// external values fetched in this process, newest first (221 §3.4).
fn scrubber(
    entries: &BTreeMap<String, Entry>,
    external: &[(String, Zeroizing<String>)],
) -> Option<Scrubber> {
    let mut patterns: Vec<Zeroizing<String>> = Vec::new();
    let mut placeholders = Vec::new();
    let long = |v: &Zeroizing<String>| v.chars().count() >= MIN_REDACT;
    let local = entries.iter().flat_map(|(name, e)| {
        e.versions
            .iter()
            .enumerate()
            .filter(|(_, ver)| long(&ver.value))
            .map(move |(i, ver)| {
                let ph = if i == 0 {
                    format!("{{{{secret:{name}}}}}")
                } else {
                    format!("{{{{secret:{name}:-{i}}}}}")
                };
                (ph, &ver.value)
            })
    });
    let fetched = external
        .iter()
        .rev()
        .filter(|(_, v)| long(v))
        .map(|(ph, v)| (ph.clone(), v));
    for (ph, value) in local.chain(fetched) {
        for text in [value.clone(), Zeroizing::new(B64.encode(value.as_bytes()))] {
            if !patterns.contains(&text) {
                patterns.push(text);
                placeholders.push(ph.clone());
            }
        }
    }
    if patterns.is_empty() {
        return None;
    }
    let max_len = patterns.iter().map(|p| p.len()).max().unwrap_or(0);
    let held: HashSet<String> = placeholders.iter().cloned().collect();
    let held_max = held.iter().map(String::len).max().unwrap_or(0);
    let ac = AhoCorasickBuilder::new()
        .match_kind(MatchKind::LeftmostLongest)
        .build(&patterns);
    match ac {
        Ok(ac) => Some(Scrubber {
            ac,
            placeholders,
            max_len,
            held,
            held_max,
            patterns,
        }),
        Err(e) => {
            tracing::warn!("secrets: building the redaction automaton failed: {e}");
            None
        }
    }
}

/// Compile a standalone [`Scrubber`] for one session's dynamically learned L7 secrets (M9).
fn scrubber_from_pairs(pairs: &[(String, Zeroizing<String>)]) -> Option<Scrubber> {
    let mut patterns: Vec<Zeroizing<String>> = Vec::new();
    let mut placeholders = Vec::new();
    for (ph, value) in pairs.iter().rev() {
        if value.chars().count() < MIN_REDACT {
            continue;
        }
        for text in [value.clone(), Zeroizing::new(B64.encode(value.as_bytes()))] {
            if !patterns.contains(&text) {
                patterns.push(text);
                placeholders.push(ph.clone());
            }
        }
    }
    if patterns.is_empty() {
        return None;
    }
    let max_len = patterns.iter().map(|p| p.len()).max().unwrap_or(0);
    let held: HashSet<String> = placeholders.iter().cloned().collect();
    let held_max = held.iter().map(String::len).max().unwrap_or(0);
    let ac = AhoCorasickBuilder::new()
        .match_kind(MatchKind::LeftmostLongest)
        .build(&patterns);
    match ac {
        Ok(ac) => Some(Scrubber {
            ac,
            placeholders,
            max_len,
            held,
            held_max,
            patterns,
        }),
        Err(e) => {
            tracing::warn!("secrets: building session redaction automaton failed: {e}");
            None
        }
    }
}

/// 232 §17.4 L7: detect secrets surfacing dynamically in tool output so the scrubber
/// redacts them immediately and remembers them for future output:
/// 1. `KEY=VALUE` lines where `KEY` is a secret-named env var.
/// 2. Kubernetes `Secret` manifests (`kind: Secret` in YAML or JSON): base64-decoded
///    (and raw base64) values under `data:` / `stringData:`.
/// 3. AWS STS JSON fields `SecretAccessKey` and `SessionToken`.
fn extract_surfaced_secrets(text: &str) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |ph: String, val: &str| {
        let v = val.trim();
        if v.chars().count() < MIN_REDACT {
            return;
        }
        if v.contains("{{secret:") {
            return;
        }
        if seen.insert(v.to_owned()) {
            found.push((ph, v.to_owned()));
        }
    };

    // 1. KEY=VALUE lines with secret-named env keys.
    if text.contains('=') {
        for raw_line in text.lines() {
            let line = raw_line.trim();
            let line = line
                .strip_prefix("export ")
                .map(str::trim_start)
                .unwrap_or(line);
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim();
            if !is_secret_env_name(key) {
                continue;
            }
            let val = strip_matching_quotes(raw_val.trim());
            if is_non_secret_placeholder(val) || !looks_like_secret_value(val) {
                continue;
            }
            push(
                format!("{{{{secret:surfaced.{}}}}}", sanitize_label(key)),
                val,
            );
        }
    }

    // 2. AWS STS JSON fields (`SecretAccessKey`, `SessionToken`).
    if text.contains("SecretAccessKey") || text.contains("SessionToken") {
        static STS_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#""(SecretAccessKey|SessionToken)"\s*:\s*"([^"\\]{8,})""#)
                .expect("sts secret regex")
        });
        for cap in STS_RE.captures_iter(text) {
            let field = &cap[1];
            let val = &cap[2];
            push(format!("{{{{secret:sts.{field}}}}}"), val);
        }
    }

    // 3. Kubernetes Secret manifests (JSON or YAML).
    if text.contains("Secret")
        && (text.contains("data:")
            || text.contains("\"data\"")
            || text.contains("stringData:")
            || text.contains("\"stringData\""))
    {
        extract_k8s_secrets_json(text, &mut push);
        extract_k8s_secrets_yaml(text, &mut push);
    }

    found
}

fn is_secret_env_name(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.len() < 4 || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    // Avoid false positives on public keys or generic identifiers.
    if upper.ends_with("_PUBLIC_KEY")
        || upper.ends_with("_PUBKEY")
        || upper.ends_with("_KEY_ID")
        || upper.ends_with("_KEY_NAME")
        || upper.ends_with("_KEY_PATH")
        || upper.ends_with("_TOKEN_PATH")
        || upper.ends_with("_TOKEN_FILE")
    {
        return false;
    }
    const EXACT: &[&str] = &[
        "PASSWORD",
        "PASSWD",
        "SECRET",
        "TOKEN",
        "PGPASSWORD",
        "MYSQL_PWD",
        "DATABASE_URL",
        "REDIS_URL",
        "AMQP_URL",
        "BEARER_TOKEN",
        "AUTH_TOKEN",
        "ACCESS_TOKEN",
        "REFRESH_TOKEN",
        "ID_TOKEN",
        "API_KEY",
        "API_SECRET",
        "CLIENT_SECRET",
        "PRIVATE_KEY",
        "SIGNING_KEY",
        "ENCRYPTION_KEY",
        "MASTER_KEY",
    ];
    if EXACT.contains(&upper.as_str()) {
        return true;
    }
    const SUFFIXES: &[&str] = &[
        "_SECRET",
        "_SECRET_KEY",
        "_SECRET_ACCESS_KEY",
        "_API_KEY",
        "_API_SECRET",
        "_ACCESS_KEY",
        "_PRIVATE_KEY",
        "_SIGNING_KEY",
        "_ENCRYPTION_KEY",
        "_MASTER_KEY",
        "_AUTH_KEY",
        "_TOKEN",
        "_PASSWORD",
        "_PASSWD",
        "_PASS",
        "_PAT",
        "_CREDENTIAL",
        "_CREDENTIALS",
        "_AUTH",
        "_DSN",
    ];
    SUFFIXES.iter().any(|s| upper.ends_with(s))
}

fn strip_matching_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn is_non_secret_placeholder(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "true" | "false" | "null" | "none" | "undefined" | "redacted" | "[redacted]"
    ) || (val.starts_with('<') && val.ends_with('>'))
        || val.starts_with('/') // file path, e.g. AWS_WEB_IDENTITY_TOKEN_FILE=/var/run/...
}

/// 232 M9: decide whether a `KEY=VALUE` value looks like a real secret rather than an ordinary
/// config word/constant: matches a known secret prefix OR has length ≥ [`MIN_ENTROPY_LEN`] (16)
/// and Shannon entropy ≥ [`MIN_ENTROPY_BITS`] (3.5 bits/char).
fn looks_like_secret_value(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.chars().count() < MIN_REDACT || trimmed.contains("{{secret:") {
        return false;
    }
    if has_known_secret_prefix(trimmed) {
        return true;
    }
    if trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    trimmed.chars().count() >= MIN_ENTROPY_LEN && shannon_entropy(trimmed) >= MIN_ENTROPY_BITS
}

fn has_known_secret_prefix(val: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "AKIA",
        "ASIA",
        "AIDA",
        "AROA",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "glrt-",
        "sk-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "pk_live_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xapp-",
        "AIza",
        "ya29.",
        "eyJ",
        "npm_",
        "pypi-",
        "hvs.",
        "hvb.",
        "dd_live_",
        "dd_",
        "SG.",
        "hf_",
        "dop_v1_",
        "doo_v1_",
        "-----BEGIN ",
    ];
    if PREFIXES.iter().any(|p| val.starts_with(p)) {
        return true;
    }
    // Connection-string URLs carrying embedded credentials (`scheme://user:pass@host`).
    const CRED_URL_SCHEMES: &[&str] = &[
        "postgres://",
        "postgresql://",
        "mysql://",
        "redis://",
        "rediss://",
        "amqp://",
        "amqps://",
        "mongodb://",
        "mongodb+srv://",
    ];
    CRED_URL_SCHEMES
        .iter()
        .any(|scheme| val.starts_with(scheme) && val.contains('@'))
}

fn shannon_entropy(s: &str) -> f64 {
    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut total = 0usize;
    for ch in s.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        total += 1;
    }
    if total == 0 {
        return 0.0;
    }
    let n = total as f64;
    counts.values().fold(0.0, |acc, &c| {
        let p = (c as f64) / n;
        acc - p * p.log2()
    })
}

fn sanitize_label(raw: &str) -> String {
    let out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if out.is_empty() {
        "value".to_owned()
    } else {
        out
    }
}

fn extract_k8s_secrets_json(text: &str, push: &mut impl FnMut(String, &str)) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text.trim()) else {
        return;
    };
    visit_k8s_json_obj(&val, push);
}

fn visit_k8s_json_obj(val: &serde_json::Value, push: &mut impl FnMut(String, &str)) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if obj.get("kind").and_then(|v| v.as_str()) == Some("Secret") {
        if let Some(data) = obj.get("data").and_then(|v| v.as_object()) {
            for (k, v) in data {
                if let Some(b64) = v.as_str() {
                    record_k8s_b64_entry(k, b64, push);
                }
            }
        }
        if let Some(data) = obj.get("stringData").and_then(|v| v.as_object()) {
            for (k, v) in data {
                if let Some(s) = v.as_str() {
                    push(format!("{{{{secret:k8s.{}}}}}", sanitize_label(k)), s);
                }
            }
        }
    }
    if let Some(items) = obj.get("items").and_then(|v| v.as_array()) {
        for item in items {
            visit_k8s_json_obj(item, push);
        }
    }
}

fn extract_k8s_secrets_yaml(text: &str, push: &mut impl FnMut(String, &str)) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        None,
        Data(usize),
        StringData(usize),
    }

    let mut in_secret = false;
    let mut section = Section::None;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "---" {
            in_secret = false;
            section = Section::None;
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();
        let effective_trimmed = trimmed
            .strip_prefix("- ")
            .map(str::trim_start)
            .unwrap_or(trimmed);
        if let Some(kind_val) = effective_trimmed.strip_prefix("kind:") {
            let k = strip_matching_quotes(kind_val.trim());
            in_secret = k == "Secret";
            section = Section::None;
            continue;
        }
        if !in_secret {
            continue;
        }
        match section {
            Section::Data(base_indent) | Section::StringData(base_indent) => {
                if indent <= base_indent {
                    section = Section::None;
                } else if let Some((k, v)) = trimmed.split_once(':') {
                    let key = strip_matching_quotes(k.trim());
                    let val = strip_matching_quotes(v.trim());
                    if !key.is_empty() && !val.is_empty() {
                        if matches!(section, Section::Data(_)) {
                            record_k8s_b64_entry(key, val, push);
                        } else {
                            push(format!("{{{{secret:k8s.{}}}}}", sanitize_label(key)), val);
                        }
                    }
                    continue;
                }
            }
            Section::None => {}
        }
        if effective_trimmed == "data:" {
            section = Section::Data(indent);
        } else if effective_trimmed == "stringData:" {
            section = Section::StringData(indent);
        }
    }
}

fn record_k8s_b64_entry(key: &str, raw_b64: &str, push: &mut impl FnMut(String, &str)) {
    let trimmed = raw_b64.trim();
    if trimmed.is_empty() {
        return;
    }
    let ph = format!("{{{{secret:k8s.{}}}}}", sanitize_label(key));
    if let Ok(decoded_bytes) = B64.decode(trimmed.as_bytes())
        && let Ok(decoded_str) = std::str::from_utf8(&decoded_bytes)
    {
        let decoded_trimmed = decoded_str.trim();
        if decoded_trimmed.chars().count() >= MIN_REDACT {
            // Remembering the decoded string causes `scrubber` to scrub BOTH the plaintext and
            // its base64 encoding; also push the exact raw b64 token (e.g. if trailing newline
            // differed from trimmed).
            push(ph.clone(), decoded_trimmed);
        }
    }
    push(ph, trimmed);
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The pre-67 `secrets.vault` file. `None` = no file.
fn load_legacy(path: &Path, key: &[u8; 32]) -> anyhow::Result<Option<BTreeMap<String, Entry>>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let Some(rest) = bytes.strip_prefix(MAGIC).filter(|r| r.len() > NONCE) else {
        anyhow::bail!("{} is not a theuth secrets vault", path.display());
    };
    let plain = open_bytes(key, MAGIC, rest).ok_or_else(|| {
        anyhow::anyhow!(
            "cannot decrypt {}: wrong key or corrupt file",
            path.display()
        )
    })?;
    let plain: Plain = serde_json::from_slice(&plain)
        .with_context(|| format!("{}: bad vault contents", path.display()))?;
    Ok(Some(plain.secrets))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn open(dir: &Path) -> Vault {
        Vault::open(dir, KeyStore::File).await.expect("open")
    }

    #[tokio::test]
    async fn round_trip_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("gh", "ghp_0123456789", Some("GitHub PAT"), "user")
            .await
            .unwrap();
        drop(v);
        let v = open(dir.path()).await;
        assert_eq!(v.get("gh", 0).unwrap().as_str(), "ghp_0123456789");
        assert_eq!(v.list()[0].note, "GitHub PAT");
        assert_eq!(v.key_store(), "file");

        // Rows are sealed under the mesh key: another key opens nothing.
        let (rows, _) = store::rows(v.pool()).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(open_bytes(&[7; 32], b"gh#1", &rows[0].ciphertext).is_none());
        assert!(open_bytes(&v.mesh_key(), b"gh#2", &rows[0].ciphertext).is_none());
        assert_eq!(
            open_bytes(&v.mesh_key(), b"gh#1", &rows[0].ciphertext)
                .unwrap()
                .as_slice(),
            b"ghp_0123456789"
        );
    }

    #[tokio::test]
    async fn versions_keep_five_and_v_is_monotonic() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        for i in 1..=10 {
            let info = v
                .set("k", &format!("value-number-{i}"), None, "shell")
                .await
                .unwrap();
            assert_eq!(info.current, i);
        }
        let info = &v.list()[0];
        assert_eq!(info.versions.len(), KEEP);
        assert_eq!(
            info.versions.iter().map(|x| x.v).collect::<Vec<_>>(),
            [10, 9, 8, 7, 6]
        );
        assert_eq!(v.get("k", 4).unwrap().as_str(), "value-number-6");
        assert!(v.get("k", 5).is_none());
        assert!(v.get("nope", 0).is_none());
        // Pruned rows are gone from the table too.
        let (rows, _) = store::rows(v.pool()).await.unwrap();
        assert_eq!(rows.len(), KEEP);

        // Same value: no new version.
        let same = v.set("k", "value-number-10", None, "shell").await.unwrap();
        assert_eq!(same.current, 10);
        assert_eq!(v.list()[0].versions.len(), KEEP);

        // Restore copies, keeps history, never reuses a number.
        let r = v.restore("k", 2).await.unwrap();
        assert_eq!(r.current, 11);
        assert_eq!(r.versions[0].source, "restore v8");
        assert_eq!(v.get("k", 0).unwrap().as_str(), "value-number-8");
        assert_eq!(v.get("k", 1).unwrap().as_str(), "value-number-10");
        assert_eq!(
            v.restore("k", 5).await.unwrap_err(),
            "back: 5 is not in 1..=4"
        );
        v.delete("k").await.unwrap();
        assert_eq!(
            v.restore("k", 1).await.unwrap_err(),
            "unknown secret k; secret_list shows the names"
        );
        v.set("two", "a", None, "u").await.unwrap();
        v.set("two", "b", None, "u").await.unwrap();
        assert_eq!(
            v.restore("two", 3).await.unwrap_err(),
            "two has 2 versions; back: 3 does not exist"
        );
        assert!(v.delete("two").await.is_ok());
        assert!(v.delete("two").await.is_err());
        assert!(v.list().is_empty());
    }

    #[tokio::test]
    async fn set_if_version_is_a_precondition() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert!(
            v.set_if_version("oauth/gh", "{\"a\":1}", "login", Some(3))
                .await
                .unwrap()
                .is_none()
        );
        let i = v
            .set_if_version("oauth/gh", "{\"a\":1}", "login", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(i.current, 1);
        assert!(
            v.set_if_version("oauth/gh", "{\"a\":2}", "refresh", None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            v.set_if_version("oauth/gh", "{\"a\":2}", "refresh", Some(2))
                .await
                .unwrap()
                .is_none()
        );
        let i = v
            .set_if_version("oauth/gh", "{\"a\":2}", "refresh", Some(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(i.current, 2);
        assert_eq!(v.get_versioned("oauth/gh").unwrap().0, 2);
        assert!(
            v.set("oauth/gh", "x", None, "u").await.is_err(),
            "`/` names only via set_if_version"
        );
        assert!(v.set_if_version("a/b", "x", "u", None).await.is_err());
    }

    #[tokio::test]
    async fn expand_placeholders() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "old-token-value", None, "user").await.unwrap();
        v.set("tok", "new-token-value", None, "user").await.unwrap();
        let mut args = serde_json::json!({
            "command": "curl -H 'Authorization: Bearer {{secret:tok}}' -H 'X-Old: {{secret:tok:-1}}'",
            "nested": {"list": ["{{secret:tok}}", 7, null], "{{secret:tok}}": "key untouched"},
            "plain": "nothing here"
        });
        assert_eq!(v.expand(&mut args).unwrap(), 3);
        assert_eq!(
            args["command"],
            "curl -H 'Authorization: Bearer new-token-value' -H 'X-Old: old-token-value'"
        );
        assert_eq!(args["nested"]["list"][0], "new-token-value");
        assert!(args["nested"].get("{{secret:tok}}").is_some());

        let mut bad = serde_json::json!({"a": "{{secret:nope}}"});
        assert_eq!(
            v.expand(&mut bad).unwrap_err(),
            "unknown secret nope; secret_list shows the names"
        );
        let mut bad = serde_json::json!({"a": "{{secret:tok:-3}}"});
        assert_eq!(
            v.expand(&mut bad).unwrap_err(),
            "tok has 2 versions; :-3 does not exist"
        );
        let mut none = serde_json::json!({"a": "{{secret:}}", "b": 1});
        assert_eq!(v.expand(&mut none).unwrap(), 0);
    }

    #[tokio::test]
    async fn expand_backslash_escape_unknown_and_known() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "super-secret-token-value", None, "user")
            .await
            .unwrap();

        // Escaped unknown placeholder passes through literally (backslash removed, no error).
        let mut unknown_esc = serde_json::json!({
            "doc": r"quote \{{secret:MISSING}} literally"
        });
        assert_eq!(v.expand(&mut unknown_esc).unwrap(), 0);
        assert_eq!(unknown_esc["doc"], "quote {{secret:MISSING}} literally");

        // Escaped known placeholder passes through literally and never leaks the value.
        let mut known_esc = serde_json::json!({
            "cur": r"example: \{{secret:tok}}",
            "prev": r"older: \{{secret:tok:-1}}",
            "ext": r"ext: \{{secret:aws/prod/db#pw}}"
        });
        assert_eq!(v.expand(&mut known_esc).unwrap(), 0);
        assert_eq!(known_esc["cur"], "example: {{secret:tok}}");
        assert_eq!(known_esc["prev"], "older: {{secret:tok:-1}}");
        assert_eq!(known_esc["ext"], "ext: {{secret:aws/prod/db#pw}}");
        assert!(!known_esc.to_string().contains("super-secret-token-value"));

        // Mixed escaped + unescaped and adjacent placeholders in one string.
        let mut mixed = serde_json::json!({
            "a": r"doc \{{secret:tok}} live {{secret:tok}} end",
            "b": r"{{secret:tok}}\{{secret:MISSING}}\{{secret:tok}}"
        });
        assert_eq!(v.expand(&mut mixed).unwrap(), 2);
        assert_eq!(
            mixed["a"],
            "doc {{secret:tok}} live super-secret-token-value end"
        );
        assert_eq!(
            mixed["b"],
            "super-secret-token-value{{secret:MISSING}}{{secret:tok}}"
        );

        // Unescaped behaviour and output scrubbing are unchanged.
        let mut unescaped_err = serde_json::json!({"a": "{{secret:MISSING}}"});
        assert_eq!(
            v.expand(&mut unescaped_err).unwrap_err(),
            "unknown secret MISSING; secret_list shows the names"
        );
        assert_eq!(
            v.redact("leaked super-secret-token-value here"),
            "leaked {{secret:tok}} here"
        );
    }

    #[tokio::test]
    async fn expand_utf8_boundaries_and_edge_cases() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("X", "val-of-x-1234", None, "user").await.unwrap();

        let mut args = serde_json::json!({
            "mb_unescaped": "é{{secret:X}}→",
            "mb_escaped_known": r"é\{{secret:X}}→",
            "mb_escaped_unknown": r"é\{{secret:NOPE}}→",
            "emoji_escaped": r"🦀\{{secret:X}}🎉",
            "start_escaped": r"\{{secret:NOPE}}",
            "end_escaped": r"é\{{secret:NOPE}}",
            "end_unescaped": "é{{secret:X}}",
            "lone_backslash_end": r"abc\",
            "mb_backslash_end": r"é\",
            "only_backslash": r"\",
            "backslash_non_placeholder": r"é\{{notsecret}}"
        });
        assert_eq!(v.expand(&mut args).unwrap(), 2);
        assert_eq!(args["mb_unescaped"], "éval-of-x-1234→");
        assert_eq!(args["mb_escaped_known"], "é{{secret:X}}→");
        assert_eq!(args["mb_escaped_unknown"], "é{{secret:NOPE}}→");
        assert_eq!(args["emoji_escaped"], "🦀{{secret:X}}🎉");
        assert_eq!(args["start_escaped"], "{{secret:NOPE}}");
        assert_eq!(args["end_escaped"], "é{{secret:NOPE}}");
        assert_eq!(args["end_unescaped"], "éval-of-x-1234");
        assert_eq!(args["lone_backslash_end"], r"abc\");
        assert_eq!(args["mb_backslash_end"], r"é\");
        assert_eq!(args["only_backslash"], r"\");
        assert_eq!(args["backslash_non_placeholder"], r"é\{{notsecret}}");
    }

    #[tokio::test]
    async fn redact_all_versions_and_base64() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "first-secret-value", None, "user")
            .await
            .unwrap();
        v.set("tok", "second-secret-value", None, "user")
            .await
            .unwrap();
        v.set("pin", "1234", None, "user").await.unwrap();
        let text = format!(
            "cur=second-secret-value old=first-secret-value b64={} pin=1234",
            B64.encode("second-secret-value")
        );
        assert_eq!(
            v.redact(&text),
            "cur={{secret:tok}} old={{secret:tok:-1}} b64={{secret:tok}} pin=1234"
        );
        assert!(matches!(v.redact("nothing to see"), Cow::Borrowed(_)));

        let mut val = serde_json::json!({"out": ["second-secret-value"], "n": 1});
        v.redact_value(&mut val);
        assert_eq!(val["out"][0], "{{secret:tok}}");

        // A restored value lives in two versions; the current placeholder wins.
        v.restore("tok", 1).await.unwrap();
        assert_eq!(v.redact("first-secret-value"), "{{secret:tok}}");
    }

    /// R10: external values are capped (the oldest unused goes first); short ones are not kept.
    #[tokio::test]
    async fn remember_external_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.remember_external("{{secret:aws/p/first}}", "first-external-value");
        v.remember_external("{{secret:aws/p/short}}", "1234");
        for i in 0..MAX_EXTERNAL {
            v.remember_external(
                &format!("{{{{secret:aws/p/n{i}}}}}"),
                &format!("filler-value-{i:05}"),
            );
        }
        assert_eq!(v.read().external.len(), MAX_EXTERNAL);
        assert_eq!(
            v.redact("first-external-value"),
            "first-external-value",
            "evicted"
        );
        assert_eq!(v.redact("filler-value-00255"), "{{secret:aws/p/n255}}");
        assert!(!v.read().external.iter().any(|(_, x)| x.as_str() == "1234"));
    }

    /// The xeus log: `mikrotik.password` = `mikrotik` masked inside its own
    /// placeholder on a second pass. A placeholder is never rewritten.
    #[tokio::test]
    async fn redact_is_idempotent_for_a_value_inside_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("mikrotik.password", "mikrotik", None, "user")
            .await
            .unwrap();
        let once = v.redact("server=mikrotik user=mikrotik").into_owned();
        assert_eq!(
            once,
            "server={{secret:mikrotik.password}} user={{secret:mikrotik.password}}"
        );
        assert!(matches!(v.redact(&once), Cow::Borrowed(_)));
        assert!(v.redact_spans(&once).is_empty());
        // Text around and between placeholders is still masked.
        assert_eq!(
            v.redact("mikrotik {{secret:mikrotik.password}}mikrotik"),
            "{{secret:mikrotik.password}} {{secret:mikrotik.password}}{{secret:mikrotik.password}}"
        );
    }

    /// Only a placeholder the scrubber itself emits is left alone: text that
    /// merely opens like one never hides a value.
    #[tokio::test]
    async fn redact_masks_values_inside_anything_but_a_real_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "first-secret-value", None, "user")
            .await
            .unwrap();
        v.set("tok", "second-secret-value", None, "user")
            .await
            .unwrap();
        let masked = |text: &str| v.redact(text).into_owned();
        // A value wrapped in the placeholder form is not a placeholder.
        assert_eq!(
            masked("{{secret:second-secret-value}}"),
            "{{secret:{{secret:tok}}}}"
        );
        // An unknown name, and a version the vault does not keep.
        assert_eq!(
            masked("{{secret:nope second-secret-value}} {{secret:tok:-3 first-secret-value}}"),
            "{{secret:nope {{secret:tok}}}} {{secret:tok:-3 {{secret:tok:-1}}}}"
        );
        // A span over several lines.
        assert_eq!(
            masked("{{secret:\nsecond-secret-value\n}}"),
            "{{secret:\n{{secret:tok}}\n}}"
        );
        // `env` output, then any JSON's closing braces.
        assert_eq!(
            masked("{{secret: HOME=/u TOKEN=second-secret-value\n{\"a\": {\"b\": 1}}"),
            "{{secret: HOME=/u TOKEN={{secret:tok}}\n{\"a\": {\"b\": 1}}"
        );
        // Real placeholders, current and older, stay as they are, and so does the text after them.
        let both = "{{secret:tok}} {{secret:tok:-1}} second-secret-value";
        assert_eq!(
            masked(both),
            "{{secret:tok}} {{secret:tok:-1}} {{secret:tok}}"
        );
        assert_eq!(v.redact_spans(both).len(), 1);
    }

    /// 251 §4: a stream holds back exactly the tail that could still become a value (or its
    /// base64) and nothing else.
    #[tokio::test]
    async fn partial_tail_is_the_longest_value_prefix_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert_eq!(v.partial_tail("key: sk-"), 0, "no values, nothing held");
        v.set("tok", "token-secret-value", None, "user")
            .await
            .unwrap();
        assert_eq!(v.partial_tail("key: token-sec"), "token-sec".len());
        assert_eq!(v.partial_tail("key: t"), 1);
        assert_eq!(v.partial_tail("key: token-secret-value done"), 0);
        assert_eq!(v.partial_tail("key: tokens"), 0);
        assert_eq!(v.partial_tail(""), 0);
        let b64 = B64.encode("token-secret-value");
        assert_eq!(
            v.partial_tail(&format!("x {}", &b64[..6])),
            6,
            "the base64 form too"
        );
    }

    /// Adjacent placeholders, a name that is a prefix of another, and case:
    /// only the exact emitted text is a placeholder.
    #[tokio::test]
    async fn redact_placeholder_edges_adjacent_prefix_and_case() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "token-secret-value", None, "user")
            .await
            .unwrap();
        v.set("token", "other-secret-value", None, "user")
            .await
            .unwrap();
        let masked = |text: &str| v.redact(text).into_owned();
        // Adjacent, with nothing and with a value between them.
        let adjacent = "{{secret:tok}}{{secret:token}}{{secret:tok}}";
        assert_eq!(masked(adjacent), adjacent);
        assert_eq!(
            masked("{{secret:tok}}token-secret-value{{secret:token}}"),
            "{{secret:tok}}{{secret:tok}}{{secret:token}}"
        );
        // A prefix of a real name, or a real name with more after it, is not one.
        assert_eq!(
            masked("{{secret:toke other-secret-value}} {{secret:tokens}}"),
            "{{secret:toke {{secret:token}}}} {{secret:tokens}}"
        );
        assert_eq!(
            masked("{{secret:tok token-secret-value}}"),
            "{{secret:tok {{secret:tok}}}}"
        );
        // Case variants are not placeholders: a value inside them is masked.
        assert_eq!(
            masked("{{SECRET:tok other-secret-value}} {{secret:TOK token-secret-value}}"),
            "{{SECRET:tok {{secret:token}}}} {{secret:TOK {{secret:tok}}}}"
        );
        assert_eq!(masked("{{Secret:tok}}"), "{{Secret:tok}}");
    }

    #[tokio::test]
    async fn imports_credentials_yaml_once() {
        let dir = tempfile::tempdir().unwrap();
        let yaml = dir.path().join("credentials.yaml");
        std::fs::write(
            &yaml,
            "# keys\nanthropic: sk-ant-abc\nopenai: \"\"\nbrave: brv-1\n",
        )
        .unwrap();
        let v = open(dir.path()).await;
        assert!(!yaml.exists());
        let list = v.list();
        assert_eq!(
            list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["anthropic", "brave"]
        );
        assert_eq!(list[0].versions[0].source, "import");
        assert_eq!(list[0].note, "imported from credentials.yaml");
        assert_eq!(v.get("anthropic", 0).unwrap().as_str(), "sk-ant-abc");
        drop(v);
        let v = open(dir.path()).await;
        assert_eq!(v.list()[0].versions.len(), 1);

        // Unparsable: left alone, nothing imported.
        std::fs::write(&yaml, "not: [valid\n").unwrap();
        let v2 = open(dir.path()).await;
        assert!(yaml.exists());
        assert_eq!(v2.list().len(), 2);
    }

    #[tokio::test]
    async fn legacy_file_becomes_rows_once() {
        let dir = tempfile::tempdir().unwrap();
        let key = crate::key::file_create(dir.path()).unwrap();
        let plain = serde_json::json!({"secrets": {"gh": {"note": "old", "versions": [
            {"v": 3, "value": "third-value-long", "created": "2025-01-03T00:00:00Z", "source": "user"},
            {"v": 2, "value": "second-value-long", "created": "2025-01-02T00:00:00Z", "source": "cli"}
        ]}}});
        let mut bytes = MAGIC.to_vec();
        bytes.extend(seal(&key, MAGIC, &serde_json::to_vec(&plain).unwrap()));
        let legacy = dir.path().join(LEGACY_FILE);
        std::fs::write(&legacy, bytes).unwrap();

        let v = open(dir.path()).await;
        assert!(!legacy.exists());
        assert!(dir.path().join("secrets.vault.migrated").exists());
        let info = &v.list()[0];
        assert_eq!((info.current, info.note.as_str()), (3, "old"));
        assert_eq!(
            info.versions.iter().map(|x| x.v).collect::<Vec<_>>(),
            [3, 2]
        );
        assert_eq!(info.versions[0].created, "2025-01-03T00:00:00Z");
        assert_eq!(v.get("gh", 1).unwrap().as_str(), "second-value-long");
        assert_eq!(v.redact("x third-value-long y"), "x {{secret:gh}} y");
        let next = v
            .set("gh", "fourth-value-long", None, "user")
            .await
            .unwrap();
        assert_eq!(next.current, 4);
    }

    #[test]
    fn names() {
        assert!(valid_name("GITHUB_TOKEN"));
        assert!(valid_name("a.b-c"));
        assert!(!valid_name(""));
        assert!(!valid_name("bitwarden/github"));
        assert!(!valid_name(&"x".repeat(65)));
        assert!(valid_name(&"x".repeat(64)));
        assert!(writable_name("oauth/github"));
        assert!(!writable_name("oauth/"));
        assert!(!writable_name("oauth/a/b"));
        assert!(writable_name("mesh/device_key"));
        assert!(!writable_name("mesh/"));
        assert!(!writable_name("mesh/a/b"));
        assert!(writable_name("sandbox/lab/vnc"));
        assert!(!writable_name("sandbox/lab/"));
        assert!(writable_name("cloud/digitalocean"));
        assert!(!writable_name("cloud/"));
        assert!(!writable_name("cloud/a/b"));
    }

    /// 210 §8.3: `share/<domain>/<name>/<key>` rows follow `sandbox/`'s rules: every segment a
    /// `valid_name`, written only through `set_if_version` (versioned), never listed, and no
    /// placeholder names them.
    #[tokio::test]
    async fn share_rows_are_versioned_hidden_and_unexpandable() {
        assert!(writable_name("share/tun.zip/sky/tls"));
        assert!(!writable_name("share/"));
        assert!(!writable_name("share/tun.zip//tls"));
        assert!(!writable_name("share/tun zip/sky/tls"));
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "user-token-value", None, "user")
            .await
            .unwrap();
        let row = "share/tun.zip/sky/tls";
        assert!(
            v.set(row, "x", None, "u").await.is_err(),
            "`/` names only via set_if_version"
        );
        let first = r#"{"gen":1,"key_pem":"k1","csr_der":"c1"}"#;
        let i = v
            .set_if_version(row, first, "share", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(i.current, 1);
        assert!(
            v.set_if_version(row, "other", "share", None)
                .await
                .unwrap()
                .is_none(),
            "a second first write loses"
        );
        let second = r#"{"gen":2,"key_pem":"k2","csr_der":"c2"}"#;
        assert_eq!(
            v.set_if_version(row, second, "share", Some(1))
                .await
                .unwrap()
                .unwrap()
                .current,
            2
        );
        assert_eq!(v.get_versioned(row).unwrap().0, 2);
        assert_eq!(
            v.list().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["tok"],
            "never listed"
        );
        let mut args = serde_json::json!({"a": "{{secret:share/tun.zip/sky/tls}}"});
        // 221 §3.2: a `/` placeholder is external; unresolved, it fails rather than expand.
        assert!(v.expand(&mut args).is_err(), "never expanded");
        assert_eq!(args["a"], "{{secret:share/tun.zip/sky/tls}}");
        let (names, _) = v.names_written_by(None);
        assert_eq!(names, ["tok"], "not in the unpair preview");
    }

    /// 216: `plugins/` rows follow `share/`'s rules; the grants key is stable across reopen,
    /// distinct per engine, and never a (replicated) `vault` row.
    #[tokio::test]
    async fn plugins_rows_are_versioned_hidden_and_unexpandable() {
        assert!(writable_name("plugins/turns/token"));
        assert!(!writable_name("plugins/"));
        assert!(!writable_name("plugins/turns//token"));
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "user-token-value", None, "user")
            .await
            .unwrap();
        let row = "plugins/turns/token";
        assert!(
            v.set(row, "x", None, "u").await.is_err(),
            "`/` names only via set_if_version"
        );
        let first = v
            .set_if_version(row, "a", "plugins", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.current, 1);
        let second = v
            .set_if_version(row, "b", "plugins", Some(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.current, 2);
        assert_eq!(
            v.list().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["tok"]
        );
        let placeholder = ["{{", "secret:", row, "}}"].concat();
        let mut args = serde_json::json!({ "a": placeholder });
        assert!(v.expand(&mut args).is_err(), "never expanded");
        assert_eq!(args["a"], placeholder);

        let key = v.plugins_grants_key().await.unwrap();
        assert_eq!(*key, *v.plugins_grants_key().await.unwrap());
        assert!(
            v.get(PLUGINS_GRANTS_KEY, 0).is_none(),
            "not a vault row: it would replicate"
        );
        let (rows, _) = store::rows(&v.pool).await.unwrap();
        assert!(rows.iter().all(|r| r.name != PLUGINS_GRANTS_KEY));
        drop(v);
        let reopened = open(dir.path()).await;
        assert_eq!(*key, *reopened.plugins_grants_key().await.unwrap());
        let other = tempfile::tempdir().unwrap();
        assert_ne!(
            *key,
            *open(other.path()).await.plugins_grants_key().await.unwrap()
        );
    }

    /// 210 §5.7: only the lease holder mints `mesh/share_key`; anyone reads the row once it
    /// exists; a rekey write is a compare-and-set on its version.
    #[tokio::test]
    async fn share_key_is_minted_only_by_the_holder() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert!(
            v.mesh_share_key(false).await.is_err(),
            "a non-holder never mints"
        );
        assert!(
            v.mesh_share_key_if_set().unwrap().is_none(),
            "nothing written"
        );
        let (ver, key) = v.mesh_share_key(true).await.unwrap();
        assert_eq!(ver, 1);
        let (ver2, key2) = v.mesh_share_key(false).await.unwrap();
        assert_eq!((ver2, *key2), (1, *key), "a non-holder reads the row");
        let (ver3, key3) = v.mesh_share_key(true).await.unwrap();
        assert_eq!((ver3, *key3), (1, *key), "the holder mints once");
        assert!(v.list().is_empty(), "never listed");

        let fresh = [9u8; 32];
        assert_eq!(v.replace_mesh_share_key(&fresh, 1).await.unwrap(), Some(2));
        assert_eq!(
            v.replace_mesh_share_key(&[8u8; 32], 1).await.unwrap(),
            None,
            "a stale version loses"
        );
        let (ver, key) = v.mesh_share_key_if_set().unwrap().unwrap();
        assert_eq!((ver, *key), (2, fresh));

        // 241 §3.2: ML-DSA-65 sibling row `mesh/share_key_mldsa`.
        assert!(v.mesh_share_key_pq(false).await.is_err());
        assert!(v.mesh_share_key_pq_if_set().unwrap().is_none());
        let (pq_ver, pq_seed) = v.mesh_share_key_pq(true).await.unwrap();
        assert_eq!(pq_ver, 1);
        assert_eq!(
            v.mesh_share_key_pq(false).await.unwrap(),
            (1, pq_seed.clone())
        );
        assert!(v.list().is_empty(), "PQ share key is never listed");
        let fresh_pq = [7u8; 32];
        assert_eq!(
            v.replace_mesh_share_key_pq(&fresh_pq, Some(1))
                .await
                .unwrap(),
            Some(2)
        );
        assert_eq!(
            v.replace_mesh_share_key_pq(&[6u8; 32], Some(1))
                .await
                .unwrap(),
            None
        );
        let (pq_ver, pq_seed) = v.mesh_share_key_pq_if_set().unwrap().unwrap();
        assert_eq!((pq_ver, *pq_seed), (2, fresh_pq));
    }

    /// 69 decision 1: `mesh/*` rows are written only through `set_if_version`,
    /// hidden from every list (as `oauth/*` now is too) and no placeholder can
    /// name them.
    #[tokio::test]
    async fn backend_rows_are_hidden_and_unexpandable() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("tok", "user-token-value", None, "user")
            .await
            .unwrap();
        assert!(
            v.set("mesh/device_key", "x", None, "u").await.is_err(),
            "`/` names only via set_if_version"
        );
        let i = v
            .set_if_version("mesh/device_key", "device-key-bytes-b64", "link", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((i.name.as_str(), i.current), ("mesh/device_key", 1));
        v.set_if_version("oauth/gh", "{}", "oauth", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            v.get("mesh/device_key", 0).unwrap().as_str(),
            "device-key-bytes-b64"
        );
        assert_eq!(
            v.list().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["tok"]
        );

        // 221 §3.2: a `/` placeholder is external; unresolved, it fails rather than expand.
        let mut args =
            serde_json::json!({"a": "{{secret:mesh/device_key}}", "b": "{{secret:oauth/gh}}"});
        assert!(v.expand(&mut args).is_err(), "never expanded");
        assert_eq!(args["a"], "{{secret:mesh/device_key}}");
        assert_eq!(args["b"], "{{secret:oauth/gh}}");
        // 221 §3.2: the backend namespaces are never vault rows.
        for name in ["bw/x", "bw/personal/x", "aws/prod/app/db"] {
            assert!(!writable_name(name), "{name}");
        }
    }

    /// 69 decision 1: two callers racing for the first `mesh/device_key`
    /// end with the same key; a reopen reads the row back; the sealing
    /// helpers round-trip under the mesh key and refuse a wrong aad.
    #[tokio::test]
    async fn mesh_device_key_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert!(
            v.mesh_device_key_if_set().unwrap().is_none(),
            "a hub loads, never mints"
        );
        assert!(v.info_of(Vault::MESH_DEVICE_KEY).is_none());
        let (a, b) = tokio::join!(v.mesh_device_key(), v.mesh_device_key());
        assert_eq!(
            *v.mesh_device_key_if_set().unwrap().unwrap(),
            **a.as_ref().unwrap()
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(*a, *b, "the race loser adopts the winner's key");
        assert_eq!(
            v.info_of(Vault::MESH_DEVICE_KEY).unwrap().current,
            1,
            "exactly one version written"
        );
        assert!(v.list().is_empty(), "never listed");
        drop(v);
        let v = open(dir.path()).await;
        assert_eq!(*v.mesh_device_key().await.unwrap(), *a);

        let sealed = v.seal_with_mesh_key(b"pending#1", b"psk-bytes");
        assert_eq!(
            v.open_with_mesh_key(b"pending#1", &sealed)
                .unwrap()
                .as_slice(),
            b"psk-bytes"
        );
        assert!(v.open_with_mesh_key(b"pending#2", &sealed).is_none());
    }

    /// 241 §3.5: two callers racing for the first `mesh/device_mlkem_key` end with the same
    /// 64-byte seed; it is never listed and persists across reopen.
    #[tokio::test]
    async fn mesh_device_mlkem_key_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert!(v.mesh_device_mlkem_key_if_set().unwrap().is_none());
        assert!(v.info_of(Vault::MESH_DEVICE_MLKEM_KEY).is_none());
        let (a, b) = tokio::join!(v.mesh_device_mlkem_key(), v.mesh_device_mlkem_key());
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(*a, *b, "race loser adopts the winner's seed");
        assert_eq!(*v.mesh_device_mlkem_key_if_set().unwrap().unwrap(), *a);
        assert_eq!(v.info_of(Vault::MESH_DEVICE_MLKEM_KEY).unwrap().current, 1);
        assert!(v.list().is_empty(), "never listed");
        drop(v);
        let v = open(dir.path()).await;
        assert_eq!(*v.mesh_device_mlkem_key().await.unwrap(), *a);
    }

    /// 241 link-3 §3: two callers racing for the first `mesh/device_mldsa_key` end with the same
    /// 32-byte seed; it is never listed and persists across reopen.
    #[tokio::test]
    async fn mesh_device_mldsa_key_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert!(v.mesh_device_mldsa_key_if_set().unwrap().is_none());
        assert!(v.info_of(Vault::MESH_DEVICE_MLDSA_KEY).is_none());
        let (a, b) = tokio::join!(v.mesh_device_mldsa_key(), v.mesh_device_mldsa_key());
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(*a, *b, "race loser adopts the winner's seed");
        assert_eq!(*v.mesh_device_mldsa_key_if_set().unwrap().unwrap(), *a);
        assert_eq!(v.info_of(Vault::MESH_DEVICE_MLDSA_KEY).unwrap().current, 1);
        assert!(v.list().is_empty(), "never listed");
        drop(v);
        let v = open(dir.path()).await;
        assert_eq!(*v.mesh_device_mldsa_key().await.unwrap(), *a);
    }

    #[tokio::test]
    async fn second_instance_sees_writes_after_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path()).await;
        a.set("seed", "seed-value", None, "u").await.unwrap();
        let b = open(dir.path()).await;
        assert!(b.get("fresh", 0).is_none());
        let before = b.disk_stamp();
        a.set("fresh", "fresh-value-123", None, "u").await.unwrap();
        assert!(b.disk_stamp() >= before);
        assert!(b.get("fresh", 0).is_none(), "reads are from the copy");
        b.refresh().await.unwrap();
        assert_eq!(b.get("fresh", 0).unwrap().as_str(), "fresh-value-123");
        assert_eq!(b.redact("x fresh-value-123 y"), "x {{secret:fresh}} y");
    }

    struct TestReplica {
        engine: Arc<replica::engine::Engine>,
        handle: replica::engine::ReplicaHandle,
        feed: tokio::sync::broadcast::Receiver<replica::ChangeBatch>,
    }

    /// Open a replica and subscribe to its change feed before `attach` starts the
    /// background capture poll task, so no batch can be drained unseen.
    async fn replica(dir: &Path, v: &Vault) -> TestReplica {
        let engine = replica::engine::Engine::open(&dir.join("replica.sqlite"))
            .await
            .unwrap();
        let feed = engine.subscribe();
        let handle = engine.attach(v.pool(), store::TABLES).await.unwrap();
        TestReplica {
            engine,
            handle,
            feed,
        }
    }

    /// Ship everything pending on `from` to `to`: flush `_replica_log` and drain
    /// `from.feed` so batches already captured by `Engine::attach`'s background
    /// 200ms poll task are not missed.
    async fn pump(from: &mut TestReplica, to: &TestReplica) {
        while from.handle.flush().await.unwrap().is_some() {}
        loop {
            match from.feed.try_recv() {
                Ok(batch) if batch.origin == *from.engine.origin() => {
                    to.engine.apply(&batch).await.unwrap();
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                Err(e) => panic!("replica test feed: {e}"),
            }
        }
    }

    fn list_names(v: &Vault) -> Vec<String> {
        v.list().into_iter().map(|s| s.name).collect()
    }

    #[tokio::test]
    async fn two_replicas_converge() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = open(da.path()).await;
        let b = open(db.path()).await;
        b.adopt_keyring(a.keyring()).await.unwrap();
        let (mut ra, mut rb) = (replica(da.path(), &a).await, replica(db.path(), &b).await);

        // Set on A, resolve on B.
        a.set("gh", "first-value-long", Some("GitHub"), "user")
            .await
            .unwrap();
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        assert_eq!(b.get("gh", 0).unwrap().as_str(), "first-value-long");
        assert_eq!(b.list()[0].note, "GitHub");
        let mut args = serde_json::json!({"h": "Bearer {{secret:gh}}"});
        b.expand(&mut args).unwrap();
        assert_eq!(args["h"], "Bearer first-value-long");

        // A restore replicates as a new version with its source.
        a.set("gh", "second-value-long", None, "user")
            .await
            .unwrap();
        a.restore("gh", 1).await.unwrap();
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        let info = &b.list()[0];
        assert_eq!(info.current, 3);
        assert_eq!(info.versions[0].source, "restore v1");
        assert_eq!(b.get("gh", 0).unwrap().as_str(), "first-value-long");
        assert_eq!(b.get("gh", 1).unwrap().as_str(), "second-value-long");

        // Both directions; `secret_list` shows the same names on both.
        b.set("slack", "xoxb-long-token-value", None, "cli")
            .await
            .unwrap();
        pump(&mut rb, &ra).await;
        a.refresh().await.unwrap();
        assert_eq!(list_names(&a), ["gh", "slack"]);
        assert_eq!(list_names(&a), list_names(&b));
        assert_eq!(a.get("slack", 0).unwrap().as_str(), "xoxb-long-token-value");

        // A delete replicates too.
        a.delete("gh").await.unwrap();
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        assert_eq!(list_names(&b), ["slack"]);
    }

    /// The expiry rides its `vault` row: a peer sees it, refuses the placeholder once it
    /// passes, a plain replace on either side clears it everywhere, and the sweeper's delete
    /// replicates like `/secrets rm`'s.
    #[tokio::test]
    async fn expiry_replicates_with_the_row() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = open(da.path()).await;
        let b = open(db.path()).await;
        b.adopt_keyring(a.keyring()).await.unwrap();
        let (mut ra, mut rb) = (replica(da.path(), &a).await, replica(db.path(), &b).await);

        let at = now_ms() + 60_000;
        a.set_expiring("tok", "first-value-long", None, "user", Some(at))
            .await
            .unwrap();
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        assert_eq!(b.expires_ms("tok"), Some(at));
        assert_eq!(b.list()[0].expires.as_deref(), Some(rfc3339(at).as_str()));

        b.set("tok", "second-value-long", None, "user")
            .await
            .unwrap();
        pump(&mut rb, &ra).await;
        a.refresh().await.unwrap();
        assert_eq!(
            a.expires_ms("tok"),
            None,
            "a plain replace on the peer clears it"
        );

        a.set_expiring("tok", "third-value-long", None, "user", Some(now_ms() - 1))
            .await
            .unwrap();
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        let mut args = serde_json::json!({"h": "{{secret:tok:-1}}"});
        assert!(
            b.expand(&mut args)
                .unwrap_err()
                .starts_with("secret tok expired at ")
        );
        assert!(a.delete_expired("tok", now_ms()).await.unwrap());
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        assert!(list_names(&b).is_empty(), "the sweep's delete replicates");
    }

    #[tokio::test]
    async fn adopting_a_mesh_key_reseals_rows() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("gh", "ghp_0123456789", None, "user").await.unwrap();
        let other = tempfile::tempdir().unwrap();
        let o = open(other.path()).await;
        assert_ne!(*v.mesh_key(), *o.mesh_key());
        v.adopt_keyring(o.keyring()).await.unwrap();
        assert_eq!(*v.mesh_key(), *o.mesh_key());
        assert_eq!(v.get("gh", 0).unwrap().as_str(), "ghp_0123456789");
        let (rows, _) = store::rows(v.pool()).await.unwrap();
        assert!(
            rows.iter().all(|r| r.key_id == key_id(&o.mesh_key())),
            "pairing sweeps at once"
        );
        drop(v);
        let v = open(dir.path()).await;
        assert_eq!(
            *v.mesh_key(),
            *o.mesh_key(),
            "the adopted key is what reopens"
        );
        assert_eq!(v.get("gh", 0).unwrap().as_str(), "ghp_0123456789");
    }

    /// `fixtures/vault-pre-dep-w2b`: a data dir written by the pre-bump code
    /// (chacha20poly1305 0.10, rand 0.9, base64 0.22) under a dummy file key:
    /// `secrets.sqlite` rows plus an unmigrated pre-67 `secrets.vault`. The
    /// current crypto stack must open every byte of it.
    #[tokio::test]
    async fn vault_written_by_old_crypto_stack_still_opens() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/vault-pre-dep-w2b");
        let dir = tempfile::tempdir().unwrap();
        for f in ["secrets.key", "secrets.sqlite", LEGACY_FILE] {
            std::fs::copy(fixture.join(f), dir.path().join(f)).unwrap();
        }
        let v = open(dir.path()).await;
        assert_eq!(v.get("gh", 0).unwrap().as_str(), "dummy-old-value-2");
        assert_eq!(v.get("gh", 1).unwrap().as_str(), "dummy-old-value-1");
        assert_eq!(
            v.get("legacy_tok", 0).unwrap().as_str(),
            "legacy-dummy-value-1"
        );
    }

    // --- 183 §6.9: the keyring ------------------------------------------------

    async fn key_ids(v: &Vault) -> BTreeMap<String, usize> {
        let (rows, _) = store::rows(v.pool()).await.unwrap();
        let mut by = BTreeMap::new();
        for r in rows {
            *by.entry(r.key_id).or_insert(0) += 1;
        }
        by
    }

    async fn meta_keys(v: &Vault) -> Vec<serde_json::Value> {
        store::meta_get(v.pool(), "mesh_keys")
            .await
            .unwrap()
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap_or_default()
    }

    /// §6.9.6, W-33, §16: the sweep re-seals every row (all kept versions, `oauth/*`, `mesh/*`)
    /// in place; reads, `:-N` and restore keep working; the old key goes only after the grace,
    /// with no hold open, and once nothing names it.
    #[tokio::test]
    async fn rotation_reseals_every_row_and_retires_after_the_grace() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        for n in ["gh", "slack", "aws"] {
            v.set(n, &format!("{n}-first-value"), None, "user")
                .await
                .unwrap();
            v.set(n, &format!("{n}-second-value"), None, "user")
                .await
                .unwrap();
        }
        v.set_if_version("oauth/github", "{\"t\":1}", "oauth", None)
            .await
            .unwrap();
        let old = v.current_key();
        let sealed = v.seal_with_mesh_key(b"blob", b"psk-bytes");
        assert!(v.rotation().is_none());

        let k1 = v
            .rotate(
                "a",
                vec!["a".into(), "b".into()],
                vec!["c".into()],
                0,
                false,
            )
            .await
            .unwrap();
        assert_eq!((k1.epoch, k1.initiator.as_str()), (1, "a"));
        assert_eq!(k1.id, key_id(&v.mesh_key()));
        assert_eq!(v.held_keys(), [k1.id.clone(), old.id.clone()]);
        // Both keys valid before the sweep: old rows read, new rows seal under K1.
        assert_eq!(v.get("gh", 1).unwrap().as_str(), "gh-first-value");
        v.set("new", "written-after-mint", None, "user")
            .await
            .unwrap();
        assert_eq!(key_ids(&v).await.get(&k1.id), Some(&1));

        let t = now_ms();
        v.release_sweep();
        v.maintain(t).await.unwrap();
        assert_eq!(
            key_ids(&v).await.into_iter().collect::<Vec<_>>(),
            [(k1.id.clone(), 8)],
            "every row and kept version, oauth/* included"
        );
        let r = v.rotation().unwrap();
        assert_eq!(
            (r.phase, r.rows_total, r.rows_done),
            (RotationPhase::Waiting, 8, 8)
        );
        assert_eq!(r.removed, ["c"]);
        assert_eq!(v.get("gh", 0).unwrap().as_str(), "gh-second-value");
        let mut args = serde_json::json!({"h": "{{secret:gh:-1}}"});
        v.expand(&mut args).unwrap();
        assert_eq!(args["h"], "gh-first-value");
        // secret_restore across the rotation: v1 re-sealed in place, v3 under K1.
        let info = v.restore("gh", 1).await.unwrap();
        assert_eq!(
            (info.current, v.get("gh", 0).unwrap().as_str()),
            (3, "gh-first-value")
        );
        assert!(key_ids(&v).await.keys().all(|k| *k == k1.id));
        // A blob sealed before the rotation (the link PSK) opens by trial, and re-seals.
        assert_eq!(
            v.open_with_mesh_key(b"blob", &sealed).unwrap().as_slice(),
            b"psk-bytes"
        );
        let resealed = v.reseal_with_mesh_key(b"blob", &sealed).unwrap();
        assert!(open_bytes(&v.mesh_key(), b"blob", &resealed).is_some());
        assert!(v.reseal_with_mesh_key(b"blob", &resealed).is_none());

        // Not before 10 min; not while a hold is open; then destroyed.
        v.maintain(t + RETIRE_GRACE_MS - 1_000).await.unwrap();
        assert_eq!(v.held_keys().len(), 2);
        let hold = v.retire_hold("test");
        v.maintain(t + RETIRE_GRACE_MS + 1_000).await.unwrap();
        assert_eq!(v.held_keys().len(), 2, "a RetireHold keeps the old key");
        drop(hold);
        v.maintain(t + RETIRE_GRACE_MS + 1_000).await.unwrap();
        assert_eq!(v.held_keys(), vec![k1.id.clone()]);
        assert!(meta_keys(&v).await.is_empty(), "no mesh_keys entry is left");
        let r = v.rotation().unwrap();
        assert!(r.old_destroyed);
        assert_eq!(r.phase, RotationPhase::Done);
        assert!(v.open_with_mesh_key(b"blob", &sealed).is_none());

        // A restart reopens the new key and the record.
        drop(v);
        let v = open(dir.path()).await;
        assert_eq!(v.current_key(), k1);
        assert_eq!(v.get("gh", 1).unwrap().as_str(), "gh-second-value");
        assert_eq!(v.rotation().unwrap().phase, RotationPhase::Done);
    }

    /// 183 Z2 (found live): with two older keys held, retiring the oldest does not report the
    /// rotation's own old key destroyed; that waits until the newest retained key goes too.
    #[tokio::test]
    async fn old_destroyed_waits_for_the_rotations_own_old_key() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("gh", "x", None, "user").await.unwrap();
        v.rotate("a", vec!["a".into()], vec!["b".into()], 0, false)
            .await
            .unwrap();
        v.release_sweep();
        v.maintain(now_ms()).await.unwrap();
        let t1 = now_ms();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        v.rotate("a", vec!["a".into()], vec!["c".into()], 0, false)
            .await
            .unwrap();
        let t2 = now_ms();
        v.release_sweep();
        v.maintain(t2).await.unwrap();
        v.maintain(t1 + RETIRE_GRACE_MS + 100).await.unwrap();
        assert_eq!(v.held_keys().len(), 2, "K0 retired, K1 still held");
        let r = v.rotation().unwrap();
        assert_eq!((r.old_destroyed, r.phase), (false, RotationPhase::Waiting));
        v.maintain(t2 + RETIRE_GRACE_MS + 100).await.unwrap();
        let r = v.rotation().unwrap();
        assert_eq!((r.old_destroyed, r.phase), (true, RotationPhase::Done));
    }

    /// W-32, §13 row 33: a crash after one batch of 64 leaves both keys valid and resumes on
    /// the next start; a holder that did not mint sweeps only after the 60 s grace.
    #[tokio::test]
    async fn a_crash_mid_sweep_resumes_and_another_holder_takes_over_after_60_s() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = open(da.path()).await;
        let b = open(db.path()).await;
        b.adopt_keyring(a.keyring()).await.unwrap();
        // Both hold the same 70 rows under K0 (five versions of fourteen names).
        for v in [&a, &b] {
            for n in 0..14 {
                for i in 0..KEEP {
                    v.set(&format!("k{n:02}"), &format!("value-{n}-{i}"), None, "user")
                        .await
                        .unwrap();
                }
            }
        }
        assert_eq!(key_ids(&b).await.values().sum::<usize>(), 70);

        let k1 = a
            .rotate("a", vec!["a".into(), "b".into()], vec![], 0, false)
            .await
            .unwrap();
        let mut stuck = std::collections::BTreeSet::new();
        assert!(a.sweep_batch("", &mut stuck).await.unwrap().is_some());
        assert_eq!(key_ids(&a).await.get(&k1.id), Some(&(SWEEP_BATCH as usize)));
        drop(a); // crash: the open batch is all that is lost
        let a = open(da.path()).await;
        a.set_engine("a");
        assert_eq!(
            a.get("k13", 4).unwrap().as_str(),
            "value-13-0",
            "both keys valid"
        );
        // 183 R4: the sweep hold survives the crash; past it, the sweep resumes.
        a.maintain(now_ms() + SWEEP_HOLD_MS + 1).await.unwrap();
        assert_eq!(
            key_ids(&a).await.into_iter().collect::<Vec<_>>(),
            [(k1.id.clone(), 70)]
        );

        // B holds K1 but did not mint it: no sweep for 60 s, then it takes over.
        b.set_engine("b");
        assert!(b.adopt_key(a.keyring().remove(0)).await.unwrap());
        let t = b.rotation().unwrap().started_ms;
        b.maintain(t + 30_000).await.unwrap();
        assert!(!key_ids(&b).await.contains_key(&k1.id));
        assert_eq!(
            key_ids(&b).await.values().sum::<usize>(),
            70,
            "still every row"
        );
        b.maintain(t + SWEEP_GRACE_MS + 1_000).await.unwrap();
        assert_eq!(
            key_ids(&b).await.into_iter().collect::<Vec<_>>(),
            [(k1.id, 70)]
        );
        assert_eq!(b.get("k00", 4).unwrap().as_str(), "value-0-0");
    }

    /// W-34: two rotations at epoch 1; `(epoch, initiator)` makes the same key current on both,
    /// and the other is retained until no row names it.
    #[tokio::test]
    async fn two_rotations_at_once_the_higher_key_wins_on_both() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = open(da.path()).await;
        let b = open(db.path()).await;
        b.adopt_keyring(a.keyring()).await.unwrap();
        let ka = a
            .rotate("aaa", vec![], vec!["c".into()], 0, false)
            .await
            .unwrap();
        let wa = a.keyring().remove(0);
        let kb = b
            .rotate("bbb", vec![], vec!["d".into()], 0, false)
            .await
            .unwrap();
        assert_eq!((ka.epoch, kb.epoch), (1, 1));
        assert!(
            a.adopt_key(b.keyring().remove(0)).await.unwrap(),
            "bbb orders above aaa"
        );
        assert!(!b.adopt_key(wa).await.unwrap(), "aaa is retained");
        assert_eq!(a.current_key().id, kb.id);
        assert_eq!(b.current_key().id, kb.id);
        assert!(a.held_keys().contains(&ka.id) && b.held_keys().contains(&ka.id));
        // A grant of a held key only adds members.
        let mut again = b.keyring().remove(0);
        again.info.members.push("e".into());
        assert!(!a.adopt_key(again).await.unwrap());
        assert!(a.current_key().members.contains(&"e".to_owned()));
        // A key whose id does not match its bytes is refused.
        let mut forged = b.keyring().remove(0);
        forged.info.id = "0000000000000000".into();
        assert!(a.adopt_key(forged).await.is_err());
    }

    /// W-38, §13 row 32: rows re-sealed under a key this engine does not hold yet keep their
    /// in-memory values, and the key is named for a `KeyRequest`; after a restart in that
    /// window they wait; the grant opens them. A removed engine never opens them.
    #[tokio::test]
    async fn rows_under_a_key_not_held_keep_their_last_value_until_the_key_comes() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = open(da.path()).await;
        let b = open(db.path()).await;
        b.adopt_keyring(a.keyring()).await.unwrap();
        let (mut ra, rb) = (replica(da.path(), &a).await, replica(db.path(), &b).await);
        a.set("gh", "ghp-value-0123", None, "user").await.unwrap();
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        let k1 = a.rotate("a", vec![], vec![], 0, false).await.unwrap();
        a.set_engine("a");
        a.release_sweep();
        a.maintain(now_ms()).await.unwrap();
        a.set("after", "written-after-rotation", None, "user")
            .await
            .unwrap();
        pump(&mut ra, &rb).await;
        b.refresh().await.unwrap();
        assert_eq!(
            b.get("gh", 0).unwrap().as_str(),
            "ghp-value-0123",
            "never blank"
        );
        assert!(b.get("after", 0).is_none());
        assert_eq!(b.missing_keys(), vec![k1.id.clone()]);
        let fresh = open(db.path()).await;
        assert!(
            fresh.get("gh", 0).is_none(),
            "after a restart: waiting for the key"
        );
        b.adopt_key(a.keyring().remove(0)).await.unwrap();
        assert!(b.missing_keys().is_empty());
        assert_eq!(
            b.get("after", 0).unwrap().as_str(),
            "written-after-rotation"
        );
    }

    /// §6.9.9, W-35: a joiner during a sweep gets the retained keys too, so rows not yet swept
    /// open on it; its own rows move under the owner's current key at once.
    #[tokio::test]
    async fn pairing_during_a_rotation_carries_the_retained_keys() {
        let (da, dd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = open(da.path()).await;
        let d = open(dd.path()).await;
        let (mut ra, rd) = (replica(da.path(), &a).await, replica(dd.path(), &d).await);
        a.set("gh", "ghp-old-key-row", None, "user").await.unwrap();
        let k1 = a.rotate("a", vec![], vec![], 0, false).await.unwrap(); // not swept yet
        d.set("mine", "joiner-own-row", None, "user").await.unwrap();
        let mut ring = a.keyring();
        assert_eq!(ring.len(), 2);
        ring.iter_mut()
            .for_each(|k| k.info.members.push("d".into()));
        d.adopt_keyring(ring).await.unwrap();
        assert_eq!(d.current_key().id, k1.id);
        assert_eq!(
            d.held_keys().len(),
            3,
            "K1, the retained K0, its own old key"
        );
        pump(&mut ra, &rd).await;
        d.refresh().await.unwrap();
        assert_eq!(d.get("gh", 0).unwrap().as_str(), "ghp-old-key-row");
        assert_eq!(d.get("mine", 0).unwrap().as_str(), "joiner-own-row");
        assert_eq!(key_ids(&d).await.get(&k1.id), Some(&1), "its own row swept");
    }

    /// §6.9.10, §13 row 40: a pre-183 peer's `''` row (sealed under the legacy key) opens by
    /// trial, is swept while the legacy key is held, and keeps that key until it is swept.
    #[tokio::test]
    async fn a_legacy_row_opens_by_trial_and_holds_the_legacy_key() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        let legacy = v.mesh_key();
        v.rotate("a", vec![], vec![], 0, false).await.unwrap();
        sqlx::query(
            "INSERT INTO vault (id, name, version, ciphertext, note, source, updated_ms) VALUES ('old#1', 'old', 1, ?, '', 'cli', 1)",
        )
        .bind(seal(&legacy, b"old#1", b"from-a-pre-183-peer"))
        .execute(v.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO vault_current (name, version) VALUES ('old', 1)")
            .execute(v.pool())
            .await
            .unwrap();
        v.refresh().await.unwrap();
        assert_eq!(v.get("old", 0).unwrap().as_str(), "from-a-pre-183-peer");
        let t = now_ms() + RETIRE_GRACE_MS + 1_000;
        v.retire(t).await.unwrap();
        assert_eq!(
            v.held_keys().len(),
            2,
            "a '' row still opens with the legacy key"
        );
        v.set_engine("a");
        v.maintain(t).await.unwrap();
        assert_eq!(v.held_keys().len(), 1);
        assert_eq!(v.get("old", 0).unwrap().as_str(), "from-a-pre-183-peer");
    }

    /// W-36: names with a kept version written no later than the cutoff (all when `None`);
    /// OAuth grants apart; `mesh/*` and `sandbox/*` never.
    #[tokio::test]
    async fn unpair_preview_names_respect_the_window_and_the_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        for (n, val) in [
            ("early", "early-value-1"),
            ("late", "late-value-12"),
            ("oauth/github", "{}"),
            ("oauth/google", "{}"),
            ("mesh/device_key", "AAAA"),
            ("sandbox/vm1/vnc", "secret-vnc"),
        ] {
            v.set_if_version(n, val, "user", None).await.unwrap();
        }
        sqlx::query(
            "UPDATE vault SET updated_ms = 1000 WHERE name IN ('early', 'oauth/github', 'mesh/device_key', 'sandbox/vm1/vnc')",
        )
        .execute(v.pool())
        .await
        .unwrap();
        v.refresh().await.unwrap();
        let (names, grants) = v.names_written_by(Some(5_000));
        assert_eq!(
            (names, grants),
            (vec!["early".to_owned()], vec!["github".to_owned()])
        );
        let (names, grants) = v.names_written_by(None);
        assert_eq!(names, ["early", "late"]);
        assert_eq!(grants, ["github", "google"]);
    }

    /// D11: the device key gets a new value, sealed under the current key; none = nothing.
    #[tokio::test]
    async fn rotate_device_key_writes_a_new_value() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert!(!v.rotate_device_key().await.unwrap(), "no device key yet");
        let before = v.mesh_device_key().await.unwrap();
        assert!(v.rotate_device_key().await.unwrap());
        let after = v.mesh_device_key_if_set().unwrap().unwrap();
        assert_ne!(*before, *after);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_KEY).unwrap().0, 2);
    }

    /// 241 §3.5: `rotate_device_key` rotates both `mesh/device_key` and `mesh/device_mlkem_key`
    /// together when both exist, in one atomic transaction with one change notification.
    #[tokio::test]
    async fn rotate_device_key_rotates_mlkem_together() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        let x_before = v.mesh_device_key().await.unwrap();
        let m_before = v.mesh_device_mlkem_key().await.unwrap();
        let changes = v.watch_changes();
        let before_gen = *changes.borrow();
        assert!(v.rotate_device_key().await.unwrap());
        assert_eq!(
            *changes.borrow(),
            before_gen + 1,
            "both keys must rotate in one transaction with a single cache refresh / change signal"
        );
        let x_after = v.mesh_device_key_if_set().unwrap().unwrap();
        let m_after = v.mesh_device_mlkem_key_if_set().unwrap().unwrap();
        assert_ne!(*x_before, *x_after);
        assert_ne!(*m_before, *m_after);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_KEY).unwrap().0, 2);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_MLKEM_KEY).unwrap().0, 2);
    }

    /// 241 link-3 §3: `rotate_device_key` rotates `mesh/device_key`, `mesh/device_mlkem_key`,
    /// and `mesh/device_mldsa_key` together in one atomic transaction with one change event,
    /// and a version mismatch on `mesh/device_mldsa_key` rolls back all three.
    #[tokio::test]
    async fn rotate_device_key_rotates_all_three_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        let x_before = v.mesh_device_key().await.unwrap();
        let k_before = v.mesh_device_mlkem_key().await.unwrap();
        let d_before = v.mesh_device_mldsa_key().await.unwrap();
        let changes = v.watch_changes();
        let before_gen = *changes.borrow();
        assert!(v.rotate_device_key().await.unwrap());
        assert_eq!(
            *changes.borrow(),
            before_gen + 1,
            "all three keys must rotate in one transaction with a single refresh / change signal"
        );
        let x_after = v.mesh_device_key_if_set().unwrap().unwrap();
        let k_after = v.mesh_device_mlkem_key_if_set().unwrap().unwrap();
        let d_after = v.mesh_device_mldsa_key_if_set().unwrap().unwrap();
        assert_ne!(*x_before, *x_after);
        assert_ne!(*k_before, *k_after);
        assert_ne!(*d_before, *d_after);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_KEY).unwrap().0, 2);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_MLKEM_KEY).unwrap().0, 2);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_MLDSA_KEY).unwrap().0, 2);

        // Concurrent write on `mesh/device_mldsa_key` (v2 -> v3) rolls back the entire tx.
        let (mesh_key, key_id) = v.current();
        let alt = Zeroizing::new([0x33u8; 32]);
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(alt.as_slice()));
        let id = store::id(Vault::MESH_DEVICE_MLDSA_KEY, 3);
        sqlx::query(
            "INSERT INTO vault (id, name, version, ciphertext, note, source, updated_ms, key_id, expires_ms) \
             VALUES (?, ?, 3, ?, '', 'peer', ?, ?, NULL)",
        )
        .bind(&id)
        .bind(Vault::MESH_DEVICE_MLDSA_KEY)
        .bind(seal(&mesh_key, id.as_bytes(), encoded.as_bytes()))
        .bind(now_ms() as i64)
        .bind(&key_id)
        .execute(v.pool())
        .await
        .unwrap();
        sqlx::query("UPDATE vault_current SET version = 3 WHERE name = ?")
            .bind(Vault::MESH_DEVICE_MLDSA_KEY)
            .execute(v.pool())
            .await
            .unwrap();

        let gen_before_fail = *changes.borrow();
        let err = v.rotate_device_key().await.unwrap_err();
        assert!(format!("{err:#}").contains("concurrent write"), "{err:#}");
        assert_eq!(*changes.borrow(), gen_before_fail);
        let (dev_ver,): (i64,) = sqlx::query_as("SELECT version FROM vault_current WHERE name = ?")
            .bind(Vault::MESH_DEVICE_KEY)
            .fetch_one(v.pool())
            .await
            .unwrap();
        let (kem_ver,): (i64,) = sqlx::query_as("SELECT version FROM vault_current WHERE name = ?")
            .bind(Vault::MESH_DEVICE_MLKEM_KEY)
            .fetch_one(v.pool())
            .await
            .unwrap();
        assert_eq!(dev_ver, 2, "mesh/device_key rolled back");
        assert_eq!(kem_ver, 2, "mesh/device_mlkem_key rolled back");
    }

    /// 241 review fix 1: a version mismatch on `mesh/device_mlkem_key` rolls back the entire
    /// rotation so `mesh/device_key` is untouched, and retrying `finish_device_reset` after
    /// refresh rotates `mesh/device_key` exactly once and persists `device_reset_pending = false`
    /// atomically with the key writes.
    #[tokio::test]
    async fn finish_device_reset_is_atomic_and_retry_safe() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        let x_v1 = v.mesh_device_key().await.unwrap();
        v.mesh_device_mlkem_key().await.unwrap();
        v.rotate("a", vec![], vec![], 0, true).await.unwrap();

        // Simulate a concurrent write to `mesh/device_mlkem_key` (v1 -> v2) in SQLite that the
        // in-memory cache has not observed yet.
        let (mesh_key, key_id) = v.current();
        let mut alt = Zeroizing::new([0x55u8; 64]);
        alt[0] = 0xAA;
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(alt.as_slice()));
        let id = store::id(Vault::MESH_DEVICE_MLKEM_KEY, 2);
        sqlx::query(
            "INSERT INTO vault (id, name, version, ciphertext, note, source, updated_ms, key_id, expires_ms) \
             VALUES (?, ?, 2, ?, '', 'peer', ?, ?, NULL)",
        )
        .bind(&id)
        .bind(Vault::MESH_DEVICE_MLKEM_KEY)
        .bind(seal(&mesh_key, id.as_bytes(), encoded.as_bytes()))
        .bind(now_ms() as i64)
        .bind(&key_id)
        .execute(v.pool())
        .await
        .unwrap();
        sqlx::query("UPDATE vault_current SET version = 2 WHERE name = ?")
            .bind(Vault::MESH_DEVICE_MLKEM_KEY)
            .execute(v.pool())
            .await
            .unwrap();

        let changes = v.watch_changes();
        let gen_before_fail = *changes.borrow();
        let err = v.finish_device_reset().await.unwrap_err();
        assert!(format!("{err:#}").contains("concurrent write"), "{err:#}");
        // Neither key rotated in SQLite or memory, and no change event fired.
        let (db_dev_ver,): (i64,) =
            sqlx::query_as("SELECT version FROM vault_current WHERE name = ?")
                .bind(Vault::MESH_DEVICE_KEY)
                .fetch_one(v.pool())
                .await
                .unwrap();
        assert_eq!(
            db_dev_ver, 1,
            "mesh/device_key must not advance on rollback"
        );
        assert_eq!(v.mesh_device_key_if_set().unwrap().unwrap(), x_v1);
        assert!(v.rotation().unwrap().device_reset_pending);
        assert_eq!(*changes.borrow(), gen_before_fail);

        // After refresh catches up to v2, retrying finish_device_reset succeeds atomically once.
        v.refresh().await.unwrap();
        let gen_before_ok = *changes.borrow();
        assert!(v.finish_device_reset().await.unwrap());
        assert_eq!(*changes.borrow(), gen_before_ok + 1);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_KEY).unwrap().0, 2);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_MLKEM_KEY).unwrap().0, 3);
        assert!(!v.rotation().unwrap().device_reset_pending);

        // Reopen from disk: cleared flag was committed in the same transaction; never rotates twice.
        let x_v2 = v.mesh_device_key_if_set().unwrap().unwrap();
        drop(v);
        let v = open(dir.path()).await;
        assert!(!v.rotation().unwrap().device_reset_pending);
        assert!(!v.finish_device_reset().await.unwrap());
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_KEY).unwrap().0, 2);
        assert_eq!(v.mesh_device_key_if_set().unwrap().unwrap(), x_v2);
    }

    /// 183 R1: an epoch of `u32::MAX` adopted by a pairing does not brick later rotations.
    #[tokio::test]
    async fn rotate_after_an_exhausted_epoch_is_an_error_not_a_panic() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a, b) = (open(da.path()).await, open(db.path()).await);
        a.rotate("a", vec![], vec![], 0, false).await.unwrap();
        let mut ring = a.keyring();
        ring[0].info.epoch = u32::MAX;
        b.adopt_keyring(ring).await.unwrap();
        let e = b.rotate("b", vec![], vec![], 0, false).await.unwrap_err();
        assert!(format!("{e:#}").contains("epoch exhausted"));
    }

    /// 183 R1 (S4): a granted key far above ours is refused; a near one is taken.
    #[tokio::test]
    async fn adopt_key_refuses_an_implausible_epoch() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a, b) = (open(da.path()).await, open(db.path()).await);
        b.adopt_keyring(a.keyring()).await.unwrap();
        a.rotate("a", vec![], vec![], 0, false).await.unwrap();
        let mut far = a.keyring().remove(0);
        far.info.epoch = b.current_key().epoch + MAX_EPOCH_JUMP + 1;
        assert!(b.adopt_key(far).await.is_err());
        assert!(b.adopt_key(a.keyring().remove(0)).await.unwrap());
    }

    /// 183 R1: `floor` (a peer's epoch) lifts the new epoch.
    #[tokio::test]
    async fn rotate_honours_the_epoch_floor() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        assert_eq!(
            v.rotate("a", vec![], vec![], 7, false).await.unwrap().epoch,
            8
        );
    }

    /// 183 R1, R4: rows stay under the old key until a peer acks (`release_sweep`) or the hold
    /// ends, a restart included.
    #[tokio::test]
    async fn rotation_holds_the_first_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.set("gh", "ghp-value-0123", None, "user").await.unwrap();
        let k1 = v.rotate("a", vec![], vec![], 0, false).await.unwrap();
        let t = now_ms();
        v.maintain(t).await.unwrap();
        assert!(!key_ids(&v).await.contains_key(&k1.id), "held");
        drop(v);
        let v = open(dir.path()).await;
        v.set_engine("a");
        v.maintain(t).await.unwrap();
        assert!(
            !key_ids(&v).await.contains_key(&k1.id),
            "held after a restart"
        );
        v.release_sweep();
        v.maintain(t).await.unwrap();
        assert!(key_ids(&v).await.contains_key(&k1.id), "released");

        let dw = tempfile::tempdir().unwrap();
        let w = open(dw.path()).await;
        w.set("gh", "ghp-value-0123", None, "user").await.unwrap();
        let k = w.rotate("a", vec![], vec![], 0, false).await.unwrap();
        w.maintain(now_ms() + SWEEP_HOLD_MS + 1).await.unwrap();
        assert!(key_ids(&w).await.contains_key(&k.id), "hold expired");
    }

    /// 183 R1 (D11): the pending reset survives a restart; finishing it writes a new device
    /// key version once and clears the flag.
    #[tokio::test]
    async fn device_reset_pending_survives_a_restart_and_finishes_once() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        v.mesh_device_key().await.unwrap();
        v.rotate("a", vec![], vec![], 0, true).await.unwrap();
        drop(v);
        let v = open(dir.path()).await;
        assert!(v.rotation().unwrap().device_reset_pending);
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_KEY).unwrap().0, 1);
        assert!(v.finish_device_reset().await.unwrap());
        assert_eq!(v.get_versioned(Vault::MESH_DEVICE_KEY).unwrap().0, 2);
        assert!(!v.rotation().unwrap().device_reset_pending);
        assert!(!v.finish_device_reset().await.unwrap());
        // No device key: the flag clears without a write.
        let dw = tempfile::tempdir().unwrap();
        let w = open(dw.path()).await;
        w.rotate("a", vec![], vec![], 0, true).await.unwrap();
        assert!(!w.finish_device_reset().await.unwrap());
        assert!(!w.rotation().unwrap().device_reset_pending);
    }

    /// 183 R1 (S3): the `''` trial decrypt is reused for `LEGACY_CHECK_MS`.
    #[tokio::test]
    async fn the_legacy_trial_is_throttled() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        let legacy = v.mesh_key();
        v.rotate("a", vec![], vec![], 0, false).await.unwrap();
        sqlx::query(
            "INSERT INTO vault (id, name, version, ciphertext, note, source, updated_ms) VALUES ('old#1', 'old', 1, ?, '', 'cli', 1)",
        )
        .bind(seal(&legacy, b"old#1", b"from-a-pre-183-peer"))
        .execute(v.pool())
        .await
        .unwrap();
        let t = now_ms() + RETIRE_GRACE_MS + 1_000;
        v.retire(t).await.unwrap();
        assert_eq!(v.held_keys().len(), 2, "the '' row opens with it");
        sqlx::query("DELETE FROM vault")
            .execute(v.pool())
            .await
            .unwrap();
        v.retire(t + 1_000).await.unwrap();
        assert_eq!(v.held_keys().len(), 2, "answer reused");
        v.retire(t + LEGACY_CHECK_MS + 1).await.unwrap();
        assert_eq!(v.held_keys().len(), 1, "rechecked");
    }

    #[tokio::test]
    async fn l7_scrubber_learns_env_lines_k8s_secret_and_sts_fields() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;

        // 1. KEY=VALUE secret-named line
        let env_out = "HOME=/Users/ops\nDATADOG_API_KEY=dd_live_secret_987654321\n";
        let scrubbed_env = v.redact(env_out).into_owned();
        assert!(scrubbed_env.contains("HOME=/Users/ops"));
        assert!(!scrubbed_env.contains("dd_live_secret_987654321"));
        // Remembered on subsequent plain output too
        assert!(
            !v.redact("echoed dd_live_secret_987654321 later")
                .contains("dd_live_secret_987654321")
        );

        // 2. Kubernetes Secret YAML manifest (base64 data:)
        let raw_pw = "super-secret-db-password-42";
        let b64_pw = B64.encode(raw_pw.as_bytes());
        let k8s_yaml = format!(
            "apiVersion: v1\nkind: Secret\nmetadata:\n  name: app-db\ndata:\n  password: {b64_pw}\n"
        );
        let scrubbed_k8s = v.redact(&k8s_yaml).into_owned();
        assert!(!scrubbed_k8s.contains(&b64_pw));
        // Both base64 AND decoded plaintext are now scrubbed on future outputs
        assert!(!v.redact(raw_pw).contains(raw_pw));

        // 3. AWS STS SecretAccessKey / SessionToken JSON
        let sts_json = r#"{"Credentials":{"AccessKeyId":"ASIAEXAMPLE123456","SecretAccessKey":"wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY","SessionToken":"IQoJb3JpZ2luX2VjEC0aCXVzLWVhc3QtMSJHMEUCIQExampleSessionTokenValue"}}"#;
        let scrubbed_sts = v.redact(sts_json).into_owned();
        assert!(!scrubbed_sts.contains("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"));
        assert!(
            !scrubbed_sts
                .contains("IQoJb3JpZ2luX2VjEC0aCXVzLWVhc3QtMSJHMEUCIQExampleSessionTokenValue")
        );
        assert!(scrubbed_sts.contains("ASIAEXAMPLE123456"));
    }

    #[tokio::test]
    async fn m9_l7_learning_filters_by_prefix_or_entropy_scopes_per_session_caps_and_avoids_rebuilds()
     {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;
        let s1 = runtime::SessionId::new();
        let s2 = runtime::SessionId::new();

        // 1. Low-entropy or short KEY=VALUE lines are NOT learned (and trigger 0 rebuilds).
        let boring = "API_KEY=aaaaaaaaaaaaaaaa\nPASSWORD=short123\nSECRET=development\nTOKEN=abababababababab\n";
        let out = v.redact_for_session(s1, boring);
        assert_eq!(out, boring);
        assert_eq!(v.learned_stats(s1), (0, 0));

        // 2. Known-prefix KEY=VALUE is learned even if < 16 chars; high-entropy >= 16 chars is learned.
        let known_prefix = "ghp_12345678"; // 12 chars, known prefix
        let high_entropy = "9xK4mPq2Z7vR8wL3nB6jT1yC"; // 24 chars, high entropy
        let mixed = format!("GITHUB_TOKEN={known_prefix}\nCUSTOM_SECRET={high_entropy}\n");
        let scrubbed = v.redact_for_session(s1, &mixed).into_owned();
        assert!(!scrubbed.contains(known_prefix), "{scrubbed}");
        assert!(!scrubbed.contains(high_entropy), "{scrubbed}");
        assert_eq!(
            v.learned_stats(s1),
            (2, 1),
            "both added in one batch rebuild"
        );

        // 3. Repeating the exact same surfaced secret does NOT rebuild the automaton again.
        let _ = v.redact_for_session(s1, &mixed);
        let _ = v.redact_for_session(s1, "no secrets here at all");
        assert_eq!(
            v.learned_stats(s1),
            (2, 1),
            "no spurious rebuilds on repeat or plain text"
        );

        // 4. Strict session scoping: s2 must NOT scrub values learned only in s1.
        let in_s2 = v.redact_for_session(s2, high_entropy);
        assert_eq!(in_s2, high_entropy);
        assert_eq!(v.learned_stats(s2), (0, 0));

        // 5. Per-session cap (512): inserting > 512 distinct high-entropy values caps at 512.
        let s3 = runtime::SessionId::new();
        let mut bulk = String::new();
        for i in 0..(MAX_LEARNED_PER_SESSION + 20) {
            bulk.push_str(&format!("APP_TOKEN=sk-tok{i:04}XyZ9qW8eR7tY6uI5\n"));
        }
        let _ = v.redact_for_session(s3, &bulk);
        let (count, rebuilds) = v.learned_stats(s3);
        assert_eq!(count, MAX_LEARNED_PER_SESSION);
        assert_eq!(rebuilds, 1, "whole batch built automaton once");

        // Oldest entry (0) was evicted; newest entry is retained and scrubbed.
        let newest = format!("sk-tok{:04}XyZ9qW8eR7tY6uI5", MAX_LEARNED_PER_SESSION + 19);
        assert!(!v.redact_for_session(s3, &newest).contains(&newest));
    }

    #[tokio::test]
    async fn vault_contains_tracks_versions_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let v = open(dir.path()).await;

        assert!(!v.contains("API_KEY", 0));
        assert!(!v.contains("API_KEY", 1));

        v.set("API_KEY", "secret-val-1", None, "test")
            .await
            .unwrap();
        assert!(v.contains("API_KEY", 0));
        assert!(!v.contains("API_KEY", 1));
        assert!(!v.contains("OTHER_KEY", 0));

        v.set("API_KEY", "secret-val-2", None, "test")
            .await
            .unwrap();
        assert!(v.contains("API_KEY", 0));
        assert!(v.contains("API_KEY", 1));
        assert!(!v.contains("API_KEY", 2));

        v.delete("API_KEY").await.unwrap();
        assert!(!v.contains("API_KEY", 0));
        assert!(!v.contains("API_KEY", 1));
    }
}
