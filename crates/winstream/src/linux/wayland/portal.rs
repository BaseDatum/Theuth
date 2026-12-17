//! Wayland `xdg-desktop-portal` combined `RemoteDesktop` + `ScreenCast` session,
//! atomic single-use `restore_token` rotation (`<data_dir>/window-portal-tokens.json`, mode `0600`),
//! and direct `org.gnome.Mutter.ScreenCast.RecordVirtual` headless path (design 240 §2.0, §5).
//!
//! Speaks the exact Freedesktop Desktop Portal D-Bus interfaces directly via `zbus 6`
//! (`org.freedesktop.portal.RemoteDesktop`, `org.freedesktop.portal.ScreenCast`,
//! `org.freedesktop.portal.Request`, `org.freedesktop.portal.Session`) so `crates/winstream`
//! compiles cleanly without requiring extra feature flags on `ashpd`.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zbus::export::futures_core::Stream;
use zbus::proxy::SignalStream;
use zbus::{
    Connection, Message, OwnedFd as ZOwnedFd, OwnedObjectPath, OwnedVariant, Proxy, Variant,
};

use crate::host::{HostError, MouseButton};

/// Default filename for the Wayland portal single-use `restore_token` store inside `data_dir`.
pub const PORTAL_TOKENS_FILE: &str = "window-portal-tokens.json";
/// On-disk schema version for [`PortalTokenStoreData`].
pub const PORTAL_TOKENS_VERSION: u32 = 1;

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE_REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const IFACE_SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
const IFACE_REQUEST: &str = "org.freedesktop.portal.Request";
const IFACE_SESSION: &str = "org.freedesktop.portal.Session";

/// `ScreenCast` source type bitmask: Monitor (`1`).
pub const SOURCE_TYPE_MONITOR: u32 = 1;
/// `ScreenCast` source type bitmask: Window (`2`).
pub const SOURCE_TYPE_WINDOW: u32 = 2;
/// `ScreenCast` source type bitmask: Virtual (`4`).
pub const SOURCE_TYPE_VIRTUAL: u32 = 4;

/// `RemoteDesktop` device type bitmask: Keyboard (`1`) | Pointer (`2`).
const DEVICE_TYPE_KEYBOARD_POINTER: u32 = 1 | 2;
/// `ScreenCast` cursor mode: Embedded in stream (`2`).
const CURSOR_MODE_EMBEDDED: u32 = 2;
/// Portal persistence mode: persist until explicitly revoked (`2`, §2.0 / §5).
pub const PERSIST_MODE_EXPLICITLY_REVOKED: u32 = 2;

/// Single persisted portal `restore_token` entry (single-use; rotated on every `Start()`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPortalToken {
    /// Single-use portal restore token returned by `RemoteDesktop.Start`.
    pub restore_token: String,
    /// Unix epoch milliseconds when this token was persisted.
    pub updated_at_ms: u64,
    /// Optional application ID associated with the stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Optional window title associated with the stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// On-disk JSON structure of `<data_dir>/window-portal-tokens.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalTokenStoreData {
    /// Schema version ([`PORTAL_TOKENS_VERSION`] = `1`).
    pub version: u32,
    /// Map from logical key (e.g. `"wl-pick"` or `"wl-<id>"`) to latest rotated token.
    #[serde(default)]
    pub tokens: HashMap<String, StoredPortalToken>,
}

/// Atomic mode-`0600` persistence manager for Wayland portal single-use `restore_token`s.
#[derive(Clone, Debug)]
pub struct PortalTokenStore {
    path: PathBuf,
}

impl PortalTokenStore {
    /// Open a token store at `override_path` or `<data_dir>/window-portal-tokens.json`.
    #[must_use]
    pub fn new(data_dir: &Path, override_path: Option<PathBuf>) -> Self {
        let path = override_path.unwrap_or_else(|| data_dir.join(PORTAL_TOKENS_FILE));
        Self { path }
    }

    /// Filesystem path of the token store JSON file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load the token store from disk (`Ok(default)` when absent).
    pub fn load(&self) -> Result<PortalTokenStoreData, HostError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| HostError::Protocol(format!("invalid portal token store: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PortalTokenStoreData {
                version: PORTAL_TOKENS_VERSION,
                tokens: HashMap::new(),
            }),
            Err(e) => Err(HostError::Io(e)),
        }
    }

    fn save(&self, data: &PortalTokenStoreData) -> Result<(), HostError> {
        if let Some(parent) = self.path.parent() {
            platform::files::private_dir(parent).map_err(HostError::Io)?;
        }
        let bytes = serde_json::to_vec_pretty(data)
            .map_err(|e| HostError::Protocol(format!("serialize portal tokens: {e}")))?;
        platform::files::write_private(&self.path, &bytes).map_err(HostError::Io)?;
        Ok(())
    }

    /// Peek the current stored `restore_token` for `key`.
    pub fn get(&self, key: &str) -> Result<Option<String>, HostError> {
        let data = self.load()?;
        Ok(data.tokens.get(key).map(|e| e.restore_token.clone()))
    }

    /// Atomically store/rotate the single-use `restore_token` for `key` (mode `0600`).
    pub fn rotate(
        &self,
        key: &str,
        new_token: String,
        app_id: Option<String>,
        title: Option<String>,
    ) -> Result<(), HostError> {
        let mut data = self.load().unwrap_or_else(|_| PortalTokenStoreData {
            version: PORTAL_TOKENS_VERSION,
            tokens: HashMap::new(),
        });
        data.version = PORTAL_TOKENS_VERSION;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        data.tokens.insert(
            key.to_owned(),
            StoredPortalToken {
                restore_token: new_token,
                updated_at_ms: now_ms,
                app_id,
                title,
            },
        );
        self.save(&data)
    }

    /// Remove a stale/rejected `restore_token` so the next open prompts cleanly.
    pub fn invalidate(&self, key: &str) -> Result<(), HostError> {
        let mut data = self.load()?;
        if data.tokens.remove(key).is_some() {
            self.save(&data)?;
        }
        Ok(())
    }
}

/// PipeWire stream metadata returned by `ScreenCast` / `RemoteDesktop.Start`.
#[derive(Clone, Debug)]
pub struct PortalStreamInfo {
    /// PipeWire node ID to connect to.
    pub node_id: u32,
    /// Optional logical stream position `(x, y)` (present for monitor/virtual streams).
    pub position: Option<(i32, i32)>,
    /// Optional logical stream size `(width, height)`.
    pub size: Option<(i32, i32)>,
    /// Portal source type (`1` = monitor, `2` = window, `4` = virtual).
    pub source_type: Option<u32>,
    /// Optional stable stream ID string.
    pub id: Option<String>,
    /// Optional EIS region `mapping_id` linking PipeWire stream coordinates to `libei` regions.
    pub mapping_id: Option<String>,
}

/// Open combined `RemoteDesktop` + `ScreenCast` portal session.
pub struct PortalSession {
    conn: Connection,
    session_path: OwnedObjectPath,
    /// PipeWire streams granted by the portal.
    pub streams: Vec<PortalStreamInfo>,
    /// PipeWire remote file descriptor from `OpenPipeWireRemote`.
    pub pipewire_fd: Option<OwnedFd>,
    /// Optional `libei` Unix socket FD from `RemoteDesktop.ConnectToEIS`.
    pub eis_fd: Option<OwnedFd>,
    /// Whether this session uses a `VIRTUAL` source type.
    pub is_virtual: bool,
}

/// Decide whether a failed portal open attempt should invalidate a stored `restore_token`
/// and retry with an interactive picker.
///
/// Explicit user cancellation (`HostError::PermissionDenied`, portal `response_code == 1`)
/// must NEVER invalidate the stored token or pop up a second unwanted picker dialog.
#[must_use]
fn should_retry_without_restore_token(had_stored_token: bool, err: &HostError) -> bool {
    had_stored_token && !matches!(err, HostError::PermissionDenied(_))
}

impl PortalSession {
    /// Open a combined `RemoteDesktop` + `ScreenCast` session with `persist_mode = 2` and
    /// single-use `restore_token` rotation persisted atomically in `token_store`.
    ///
    /// If a previously stored `restore_token` is rejected or yields zero streams, it is
    /// automatically invalidated and the interactive portal picker is opened once. Explicit
    /// user cancellation (`response_code == 1`) is propagated immediately without invalidating
    /// the stored token or reopening the picker.
    pub async fn open(
        token_store: &PortalTokenStore,
        token_key: &str,
        source_types: u32,
        parent_window: &str,
    ) -> Result<Self, HostError> {
        let stored_token = token_store.get(token_key).ok().flatten();
        match Self::open_once(
            token_store,
            token_key,
            source_types,
            parent_window,
            stored_token.as_deref(),
        )
        .await
        {
            Ok(session) => Ok(session),
            Err(first_err)
                if should_retry_without_restore_token(stored_token.is_some(), &first_err) =>
            {
                tracing::info!(
                    key = token_key,
                    error = %first_err,
                    "Wayland portal restore_token rejected; invalidating and reopening picker"
                );
                let _ = token_store.invalidate(token_key);
                Self::open_once(token_store, token_key, source_types, parent_window, None).await
            }
            Err(err) => Err(err),
        }
    }

    async fn open_once(
        token_store: &PortalTokenStore,
        token_key: &str,
        source_types: u32,
        parent_window: &str,
        restore_token: Option<&str>,
    ) -> Result<Self, HostError> {
        let conn = Connection::session()
            .await
            .map_err(|e| HostError::Unavailable(format!("D-Bus session bus unavailable: {e}")))?;
        let rd = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE_DESKTOP)
            .await
            .map_err(|e| HostError::Unavailable(format!("RemoteDesktop portal proxy: {e}")))?;
        let sc = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_SCREENCAST)
            .await
            .map_err(|e| HostError::Unavailable(format!("ScreenCast portal proxy: {e}")))?;

        // 1. CreateSession on RemoteDesktop (combined session supports ScreenCast.SelectSources).
        let create_token = rand_token("create");
        let sess_token = rand_token("sess");
        let mut create_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        create_opts.insert("handle_token", Variant::from(create_token.as_str()));
        create_opts.insert("session_handle_token", Variant::from(sess_token.as_str()));

        let create_res =
            portal_request(&conn, &rd, "CreateSession", &create_token, &(create_opts,)).await?;
        let session_str = extract_string(&create_res, "session_handle").ok_or_else(|| {
            HostError::Protocol("portal CreateSession reply missing session_handle".to_owned())
        })?;
        let session_path = OwnedObjectPath::try_from(session_str)
            .map_err(|e| HostError::Protocol(format!("invalid session_handle path: {e}")))?;

        // 2. RemoteDesktop.SelectDevices with persist_mode = 2 and optional restore_token (§5).
        let dev_token = rand_token("dev");
        let mut dev_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        dev_opts.insert("handle_token", Variant::from(dev_token.as_str()));
        dev_opts.insert("types", Variant::from(DEVICE_TYPE_KEYBOARD_POINTER));
        dev_opts.insert(
            "persist_mode",
            Variant::from(PERSIST_MODE_EXPLICITLY_REVOKED),
        );
        if let Some(rt) = restore_token {
            dev_opts.insert("restore_token", Variant::from(rt));
        }
        if let Err(e) = portal_request(
            &conn,
            &rd,
            "SelectDevices",
            &dev_token,
            &(&session_path, dev_opts),
        )
        .await
        {
            close_session_path(&conn, &session_path).await;
            return Err(e);
        }

        // 3. ScreenCast.SelectSources on the exact same session.
        // Per xdg-desktop-portal spec, `persist_mode` and `restore_token` are ONLY valid on
        // `RemoteDesktop.SelectDevices` for a combined RemoteDesktop+ScreenCast session; passing
        // them to `ScreenCast.SelectSources` is rejected with InvalidArgs.
        let src_token = rand_token("src");
        let mut src_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        src_opts.insert("handle_token", Variant::from(src_token.as_str()));
        src_opts.insert("types", Variant::from(source_types));
        src_opts.insert("multiple", Variant::from(false));
        src_opts.insert("cursor_mode", Variant::from(CURSOR_MODE_EMBEDDED));
        if let Err(e) = portal_request(
            &conn,
            &sc,
            "SelectSources",
            &src_token,
            &(&session_path, src_opts),
        )
        .await
        {
            close_session_path(&conn, &session_path).await;
            return Err(e);
        }

        // 4. RemoteDesktop.Start — prompts picker once (or restores silently) and rotates token.
        let start_token = rand_token("start");
        let mut start_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        start_opts.insert("handle_token", Variant::from(start_token.as_str()));
        let start_res = match portal_request(
            &conn,
            &rd,
            "Start",
            &start_token,
            &(&session_path, parent_window, start_opts),
        )
        .await
        {
            Ok(res) => res,
            Err(e) => {
                close_session_path(&conn, &session_path).await;
                return Err(e);
            }
        };

        // Immediately persist rotated single-use restore_token (§2.0, §5, §7).
        if let Some(new_token) = extract_string(&start_res, "restore_token")
            && !new_token.is_empty()
            && let Err(e) = token_store.rotate(token_key, new_token, None, None)
        {
            tracing::warn!(error = %e, "failed to persist rotated Wayland portal restore_token");
        }

        let streams = parse_portal_streams(&start_res);
        if streams.is_empty() {
            close_session_path(&conn, &session_path).await;
            return Err(HostError::Unavailable(
                "Wayland portal Start returned no video streams".to_owned(),
            ));
        }

        // 5. OpenPipeWireRemote -> OwnedFd
        let empty_opts: HashMap<&str, Variant<'_>> = HashMap::new();
        let pw_zfd: ZOwnedFd = match sc
            .call("OpenPipeWireRemote", &(&session_path, &empty_opts))
            .await
        {
            Ok(fd) => fd,
            Err(e) => {
                close_session_path(&conn, &session_path).await;
                return Err(HostError::Other(format!(
                    "ScreenCast.OpenPipeWireRemote: {e}"
                )));
            }
        };
        let pipewire_fd = Some(OwnedFd::from(pw_zfd));

        // 6. RemoteDesktop.ConnectToEIS -> Option<OwnedFd> (compositors without EIS fall back to D-Bus notify).
        let eis_fd = match rd
            .call::<_, _, ZOwnedFd>("ConnectToEIS", &(&session_path, &empty_opts))
            .await
        {
            Ok(zfd) => Some(OwnedFd::from(zfd)),
            Err(e) => {
                tracing::debug!(error = %e, "RemoteDesktop.ConnectToEIS unavailable; using D-Bus notify fallback");
                None
            }
        };

        let is_virtual = streams
            .first()
            .and_then(|s| s.source_type)
            .is_some_and(|st| st == SOURCE_TYPE_VIRTUAL);

        Ok(Self {
            conn,
            session_path,
            streams,
            pipewire_fd,
            eis_fd,
            is_virtual,
        })
    }

    /// Close this portal session cleanly on D-Bus.
    pub async fn close(&self) {
        close_session_path(&self.conn, &self.session_path).await;
    }

    /// Fallback D-Bus `RemoteDesktop` pointer motion when `ConnectToEIS` is unsupported.
    pub async fn notify_pointer_motion_absolute(
        &self,
        stream_node_id: u32,
        x: f64,
        y: f64,
    ) -> Result<(), HostError> {
        let rd = Proxy::new(&self.conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE_DESKTOP)
            .await
            .map_err(|e| HostError::Other(format!("RemoteDesktop proxy: {e}")))?;
        let opts: HashMap<&str, Variant<'_>> = HashMap::new();
        rd.call::<_, _, ()>(
            "NotifyPointerMotionAbsolute",
            &(&self.session_path, opts, stream_node_id, x, y),
        )
        .await
        .map_err(|e| HostError::Other(format!("NotifyPointerMotionAbsolute: {e}")))
    }

    /// Fallback D-Bus `RemoteDesktop` pointer button press/release.
    pub async fn notify_pointer_button(
        &self,
        button: MouseButton,
        pressed: bool,
    ) -> Result<(), HostError> {
        let rd = Proxy::new(&self.conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE_DESKTOP)
            .await
            .map_err(|e| HostError::Other(format!("RemoteDesktop proxy: {e}")))?;
        let opts: HashMap<&str, Variant<'_>> = HashMap::new();
        let code = crate::linux::x11::input::mouse_button_to_evdev(button) as i32;
        let state = u32::from(pressed);
        rd.call::<_, _, ()>(
            "NotifyPointerButton",
            &(&self.session_path, opts, code, state),
        )
        .await
        .map_err(|e| HostError::Other(format!("NotifyPointerButton: {e}")))
    }

    /// Fallback D-Bus `RemoteDesktop` scroll axis event.
    pub async fn notify_pointer_axis(&self, dx: f64, dy: f64) -> Result<(), HostError> {
        let rd = Proxy::new(&self.conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE_DESKTOP)
            .await
            .map_err(|e| HostError::Other(format!("RemoteDesktop proxy: {e}")))?;
        let opts: HashMap<&str, Variant<'_>> = HashMap::new();
        rd.call::<_, _, ()>("NotifyPointerAxis", &(&self.session_path, opts, dx, dy))
            .await
            .map_err(|e| HostError::Other(format!("NotifyPointerAxis: {e}")))
    }

    /// Fallback D-Bus `RemoteDesktop` keyboard keycode (Linux evdev keycode).
    pub async fn notify_keyboard_keycode(
        &self,
        evdev_keycode: i32,
        pressed: bool,
    ) -> Result<(), HostError> {
        let rd = Proxy::new(&self.conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE_DESKTOP)
            .await
            .map_err(|e| HostError::Other(format!("RemoteDesktop proxy: {e}")))?;
        let opts: HashMap<&str, Variant<'_>> = HashMap::new();
        let state = u32::from(pressed);
        rd.call::<_, _, ()>(
            "NotifyKeyboardKeycode",
            &(&self.session_path, opts, evdev_keycode, state),
        )
        .await
        .map_err(|e| HostError::Other(format!("NotifyKeyboardKeycode: {e}")))
    }

    /// Fallback D-Bus `RemoteDesktop` keyboard keysym.
    pub async fn notify_keyboard_keysym(
        &self,
        keysym: i32,
        pressed: bool,
    ) -> Result<(), HostError> {
        let rd = Proxy::new(&self.conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE_DESKTOP)
            .await
            .map_err(|e| HostError::Other(format!("RemoteDesktop proxy: {e}")))?;
        let opts: HashMap<&str, Variant<'_>> = HashMap::new();
        let state = u32::from(pressed);
        rd.call::<_, _, ()>(
            "NotifyKeyboardKeysym",
            &(&self.session_path, opts, keysym, state),
        )
        .await
        .map_err(|e| HostError::Other(format!("NotifyKeyboardKeysym: {e}")))
    }
}

/// Unattended headless GNOME virtual monitor capture via `org.gnome.Mutter.ScreenCast.RecordVirtual`
/// (§2.0, §5). Returns `(session_path, stream_path, pipewire_node_id)` on success.
pub async fn open_mutter_record_virtual(
    width: u32,
    height: u32,
    fps: u32,
) -> Result<(Connection, OwnedObjectPath, u32), HostError> {
    let conn = Connection::session()
        .await
        .map_err(|e| HostError::Unavailable(format!("D-Bus session bus: {e}")))?;
    let sc = Proxy::new(
        &conn,
        "org.gnome.Mutter.ScreenCast",
        "/org/gnome/Mutter/ScreenCast",
        "org.gnome.Mutter.ScreenCast",
    )
    .await
    .map_err(|e| HostError::Unavailable(format!("Mutter ScreenCast proxy: {e}")))?;

    let empty: HashMap<&str, Variant<'_>> = HashMap::new();
    let session_path: OwnedObjectPath = sc
        .call("CreateSession", &(empty,))
        .await
        .map_err(|e| HostError::Unavailable(format!("Mutter CreateSession: {e}")))?;

    let sess_proxy = Proxy::new(
        &conn,
        "org.gnome.Mutter.ScreenCast",
        session_path.as_str(),
        "org.gnome.Mutter.ScreenCast.Session",
    )
    .await
    .map_err(|e| HostError::Other(format!("Mutter Session proxy: {e}")))?;

    let mut rec_props: HashMap<&str, Variant<'_>> = HashMap::new();
    rec_props.insert("cursor-mode", Variant::from(1u32));
    rec_props.insert("is-platform", Variant::from(true));
    let _ = (width, height, fps);

    let stream_path: OwnedObjectPath = match sess_proxy.call("RecordVirtual", &(rec_props,)).await {
        Ok(p) => p,
        Err(e) => {
            let _ = sess_proxy.call::<_, _, ()>("Stop", &()).await;
            return Err(HostError::Unavailable(format!("Mutter RecordVirtual: {e}")));
        }
    };

    let stream_proxy = match Proxy::new(
        &conn,
        "org.gnome.Mutter.ScreenCast",
        stream_path.as_str(),
        "org.gnome.Mutter.ScreenCast.Stream",
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            let _ = sess_proxy.call::<_, _, ()>("Stop", &()).await;
            return Err(HostError::Other(format!("Mutter Stream proxy: {e}")));
        }
    };

    let mut sig = match stream_proxy.receive_signal("PipeWireStreamAdded").await {
        Ok(s) => s,
        Err(e) => {
            let _ = sess_proxy.call::<_, _, ()>("Stop", &()).await;
            return Err(HostError::Other(format!(
                "Mutter PipeWireStreamAdded signal: {e}"
            )));
        }
    };

    if let Err(e) = sess_proxy.call::<_, _, ()>("Start", &()).await {
        let _ = sess_proxy.call::<_, _, ()>("Stop", &()).await;
        return Err(HostError::Other(format!("Mutter Session.Start: {e}")));
    }

    let msg = match tokio::time::timeout(std::time::Duration::from_secs(5), next_signal(&mut sig))
        .await
    {
        Ok(Some(m)) => m,
        Ok(None) => {
            let _ = sess_proxy.call::<_, _, ()>("Stop", &()).await;
            return Err(HostError::Unavailable(
                "Mutter PipeWireStreamAdded signal closed".to_owned(),
            ));
        }
        Err(_) => {
            let _ = sess_proxy.call::<_, _, ()>("Stop", &()).await;
            return Err(HostError::Unavailable(
                "timed out waiting for Mutter PipeWireStreamAdded".to_owned(),
            ));
        }
    };
    let node_id: u32 = match msg.body().deserialize() {
        Ok(id) => id,
        Err(e) => {
            let _ = sess_proxy.call::<_, _, ()>("Stop", &()).await;
            return Err(HostError::Protocol(format!(
                "decode Mutter PipeWire node_id: {e}"
            )));
        }
    };

    Ok((conn, session_path, node_id))
}

async fn close_session_path(conn: &Connection, path: &OwnedObjectPath) {
    if let Ok(p) = Proxy::new(conn, PORTAL_DEST, path.as_str(), IFACE_SESSION).await {
        let _ = p.call::<_, _, ()>("Close", &()).await;
    }
}

fn rand_token(prefix: &str) -> String {
    format!("theuth_{prefix}_{}", hex::encode(rand::random::<[u8; 8]>()))
}

fn expected_request_path(conn: &Connection, handle_token: &str) -> Result<String, HostError> {
    let unique = conn
        .unique_name()
        .ok_or_else(|| HostError::Protocol("D-Bus connection has no unique name".to_owned()))?;
    let sender = unique.as_str().trim_start_matches(':').replace('.', "_");
    Ok(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{handle_token}"
    ))
}

async fn next_signal(stream: &mut SignalStream<'_>) -> Option<Message> {
    std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

async fn portal_request<B>(
    conn: &Connection,
    proxy: &Proxy<'_>,
    method: &str,
    handle_token: &str,
    body: &B,
) -> Result<HashMap<String, OwnedVariant>, HostError>
where
    B: serde::ser::Serialize + zbus::DynamicType,
{
    let req_path = expected_request_path(conn, handle_token)?;
    let req_proxy = Proxy::new(conn, PORTAL_DEST, req_path.as_str(), IFACE_REQUEST)
        .await
        .map_err(|e| HostError::Other(format!("portal Request proxy: {e}")))?;
    let mut signals = req_proxy
        .receive_signal("Response")
        .await
        .map_err(|e| HostError::Other(format!("portal Response subscribe: {e}")))?;

    let _returned_path: OwnedObjectPath = proxy
        .call(method, body)
        .await
        .map_err(|e| HostError::Unavailable(format!("portal {method} call failed: {e}")))?;

    let msg = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        next_signal(&mut signals),
    )
    .await
    .map_err(|_| HostError::Unavailable(format!("timed out waiting for portal {method} Response")))?
    .ok_or_else(|| HostError::Unavailable(format!("portal {method} Response stream closed")))?;

    let (response_code, results): (u32, HashMap<String, OwnedVariant>) =
        msg.body()
            .deserialize()
            .map_err(|e| HostError::Protocol(format!("decode portal {method} Response: {e}")))?;

    match response_code {
        0 => Ok(results),
        1 => Err(HostError::PermissionDenied(format!(
            "user cancelled Wayland portal {method}"
        ))),
        other => Err(HostError::Unavailable(format!(
            "Wayland portal {method} failed with response code {other}"
        ))),
    }
}

fn unwrap_value<'a>(mut val: &'a Variant<'a>) -> &'a Variant<'a> {
    while let Variant::Variant(inner) = val {
        val = inner.as_ref();
    }
    val
}

fn value_as_string(val: &Variant<'_>) -> Option<String> {
    match unwrap_value(val) {
        Variant::Str(s) => Some(s.as_str().to_owned()),
        Variant::ObjectPath(p) => Some(p.as_str().to_owned()),
        _ => None,
    }
}

fn value_as_u32(val: &Variant<'_>) -> Option<u32> {
    match unwrap_value(val) {
        Variant::U32(n) => Some(*n),
        Variant::I32(n) => u32::try_from(*n).ok(),
        _ => None,
    }
}

fn value_as_i32_pair(val: &Variant<'_>) -> Option<(i32, i32)> {
    let Variant::Structure(st) = unwrap_value(val) else {
        return None;
    };
    let fields = st.fields();
    if fields.len() < 2 {
        return None;
    }
    let a = match unwrap_value(&fields[0]) {
        Variant::I32(n) => *n,
        Variant::U32(n) => *n as i32,
        _ => return None,
    };
    let b = match unwrap_value(&fields[1]) {
        Variant::I32(n) => *n,
        Variant::U32(n) => *n as i32,
        _ => return None,
    };
    Some((a, b))
}

fn extract_string(map: &HashMap<String, OwnedVariant>, key: &str) -> Option<String> {
    let val: &Variant<'_> = map.get(key)?;
    value_as_string(val)
}

fn parse_portal_streams(map: &HashMap<String, OwnedVariant>) -> Vec<PortalStreamInfo> {
    let Some(raw_val) = map.get("streams") else {
        return Vec::new();
    };
    let Variant::Array(arr) = unwrap_value(raw_val) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(arr.len());
    for elem in arr.inner() {
        let Variant::Structure(st) = unwrap_value(elem) else {
            continue;
        };
        let fields = st.fields();
        if fields.len() < 2 {
            continue;
        }
        let Some(node_id) = value_as_u32(&fields[0]) else {
            continue;
        };

        let mut position = None;
        let mut size = None;
        let mut source_type = None;
        let mut id = None;
        let mut mapping_id = None;

        if let Variant::Dict(dict) = unwrap_value(&fields[1]) {
            for (k, v) in dict.iter() {
                let Some(key_str) = value_as_string(k) else {
                    continue;
                };
                match key_str.as_str() {
                    "position" => position = value_as_i32_pair(v),
                    "size" => size = value_as_i32_pair(v),
                    "source_type" => source_type = value_as_u32(v),
                    "id" => id = value_as_string(v),
                    "mapping_id" => mapping_id = value_as_string(v),
                    _ => {}
                }
            }
        }

        out.push(PortalStreamInfo {
            node_id,
            position,
            size,
            source_type,
            id,
            mapping_id,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_token_store_atomic_rotation_and_0600_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = PortalTokenStore::new(dir.path(), None);
        assert_eq!(store.get("wl-pick").expect("initial get"), None);

        store
            .rotate(
                "wl-pick",
                "tok-v1".to_owned(),
                Some("firefox".to_owned()),
                None,
            )
            .expect("rotate v1");
        assert_eq!(
            store.get("wl-pick").expect("get v1"),
            Some("tok-v1".to_owned())
        );

        let mode = platform::files::file_mode(store.path()).expect("file_mode");
        assert_eq!(mode, Some(0o600));

        // Single-use rotation overwrites cleanly.
        store
            .rotate(
                "wl-pick",
                "tok-v2".to_owned(),
                Some("firefox".to_owned()),
                Some("Docs".to_owned()),
            )
            .expect("rotate v2");
        assert_eq!(
            store.get("wl-pick").expect("get v2"),
            Some("tok-v2".to_owned())
        );

        // Invalidation removes stale token.
        store.invalidate("wl-pick").expect("invalidate");
        assert_eq!(store.get("wl-pick").expect("get after invalidate"), None);
    }

    #[test]
    fn portal_token_store_respects_custom_override_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let custom = dir.path().join("custom/tokens.json");
        let store = PortalTokenStore::new(dir.path(), Some(custom.clone()));
        assert_eq!(store.path(), custom.as_path());
        store
            .rotate("wl-1", "tok-custom".to_owned(), None, None)
            .expect("rotate custom");
        assert!(custom.exists());
        assert_eq!(
            store.get("wl-1").expect("get custom"),
            Some("tok-custom".to_owned())
        );
    }

    #[test]
    fn user_cancel_never_retries_or_invalidates_restore_token() {
        let cancel_err = HostError::PermissionDenied("user cancelled Wayland portal Start".into());
        assert!(!should_retry_without_restore_token(true, &cancel_err));
        assert!(!should_retry_without_restore_token(false, &cancel_err));

        let rejected_err = HostError::Unavailable("Wayland portal Start failed".into());
        assert!(should_retry_without_restore_token(true, &rejected_err));
        assert!(!should_retry_without_restore_token(false, &rejected_err));
    }
}
