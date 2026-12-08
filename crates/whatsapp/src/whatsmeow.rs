//! Stub backend for Go's `whatsmeow` (`github.com/tulir/whatsmeow`) compiled as
//! a cgo static archive (`-buildmode=c-archive`) behind a narrow JSON C ABI.
//!
//! This module is gated behind `--features backend-whatsmeow` (off by default)
//! and intentionally `unimplemented!()`s every method: its purpose in the spike
//! is to verify that [`WhatsAppTransport`] and all neutral types in
//! [`crate::transport`] map cleanly across a C boundary without borrowing
//! callbacks or Rust-only types.
//!
//! # Go shim outline (`go/whatsmeow-shim/main.go`)
//!
//! The Go package is compiled with:
//!
//! ```text
//! CGO_ENABLED=1 go build -buildmode=c-archive -o libwhatsmeow_shim.a ./go/whatsmeow-shim
//! ```
//!
//! Each handle maps to a `sync.Map` slot holding a `*whatsmeow.Client`, its
//! `sqlstore.Container`, a bounded `chan string` event queue (JSON-serialized
//! [`TransportEvent`](crate::transport::TransportEvent) payloads), and a
//! `context.CancelFunc`:
//!
//! ```go
//! package main
//!
//! /*
//! #include <stdint.h>
//! #include <stdlib.h>
//! */
//! import "C"
//! import (
//!     "context"
//!     "encoding/json"
//!     "sync"
//!     "unsafe"
//!     "go.mau.fi/whatsmeow"
//!     "go.mau.fi/whatsmeow/store/sqlstore"
//!     "go.mau.fi/whatsmeow/types/events"
//! )
//!
//! //export wa_open
//! func wa_open(storePath *C.char, errOut **C.char) C.uint64_t {
//!     // Open sqlstore.New(ctx, "sqlite3", "file:"+path+"?_foreign_keys=on", log)
//!     // Load FirstDevice (or NewDevice), construct whatsmeow.NewClient(device, log),
//!     // register client.AddEventHandler(func(evt any) { pushJSON(queue, mapEvent(evt)) }),
//!     // return opaque non-zero handle ID.
//! }
//!
//! //export wa_pair
//! func wa_pair(handle C.uint64_t, phoneOrNull *C.char, errOut **C.char) *C.char {
//!     // If phoneOrNull == nil:
//!     //   qrChan, _ := client.GetQRChannel(ctx)
//!     //   client.Connect()
//!     //   go pumpQRs(qrChan, queue) // emits {"type":"qr_code","code":...,"timeout_secs":...}
//!     //   return nil
//!     // Else:
//!     //   code, err := client.PairPhone(ctx, phone, true, whatsmeow.PairClientChrome, "Chrome (Linux)")
//!     //   return C.CString(code)
//! }
//!
//! //export wa_send
//! func wa_send(handle C.uint64_t, reqJSON *C.char, errOut **C.char) *C.char {
//!     // Unmarshal JSON command envelope:
//!     //   {"op":"send_text"|"send_media"|"send_reaction"|"mark_read"|"typing"|"download_media", ...}
//!     // Dispatch to client.SendMessage / Upload / Download / MarkRead / SendChatPresence.
//!     // Return JSON response (e.g. {"message_id":"..."} or {"bytes_b64":"..."}).
//! }
//!
//! //export wa_next_event
//! func wa_next_event(handle C.uint64_t, timeoutMs C.uint32_t) *C.char {
//!     // Blocking select on queue chan vs time.After(timeoutMs) vs ctx.Done().
//!     // Returns malloc'd UTF-8 JSON string matching `TransportEvent`, or NULL on
//!     // timeout / closed stream. Caller frees with `wa_free`.
//! }
//!
//! //export wa_unlink
//! func wa_unlink(handle C.uint64_t, errOut **C.char) C.int32_t {
//!     // Calls client.Logout(ctx), cancels context, returns 0 on success.
//! }
//!
//! //export wa_close
//! func wa_close(handle C.uint64_t) {
//!     // Calls client.Disconnect(), cancels context, closes queue, deletes handle.
//! }
//!
//! //export wa_free
//! func wa_free(ptr *C.char) { C.free(unsafe.Pointer(ptr)) }
//!
//! func main() {}
//! ```
//!
//! # `build.rs` linking outline
//!
//! When `CARGO_FEATURE_BACKEND_WHATSMEOW` is set, `crates/whatsapp/build.rs`:
//! 1. Locates `go` (or a prebuilt `WHATSMEOW_LIB_DIR`), invokes
//!    `go build -buildmode=c-archive -o $OUT_DIR/libwhatsmeow_shim.a` with
//!    `CGO_ENABLED=1` and `GOOS`/`GOARCH` mapped from `CARGO_CFG_TARGET_*`.
//!    (Note: use `modernc.org/sqlite` or `ncruces/go-sqlite3` (wazero) on the
//!    Go side instead of `mattn/go-sqlite3` so Go does NOT link a second C
//!    `libsqlite3` symbol set that would collide with theuth's vendored
//!    SQLCipher `libsqlite3-sys`!)
//! 2. Emits:
//!    - `println!("cargo:rustc-link-search=native={}", out_dir.display());`
//!    - `println!("cargo:rustc-link-lib=static=whatsmeow_shim");`
//!    - Platform system libs required by Go's runtime archive:
//!      - macOS: `cargo:rustc-link-lib=framework=CoreFoundation` and `Security`, plus `resolv`
//!      - Linux: `pthread`, `dl`, `m`
//!      - Windows: `ws2_32`, `ntdll`, `userenv`, `bcrypt`, `crypt32`
//!
//! On the Rust side, [`WhatsmeowTransport`] spawns a single blocking reader
//! thread (`tokio::task::spawn_blocking`) calling `wa_next_event(handle, 500)`,
//! deserializing each JSON string into [`TransportEvent`](crate::transport::TransportEvent)
//! and forwarding it into the `mpsc` channel backing [`WhatsAppTransport::events`],
//! freeing every returned `*mut c_char` via `wa_free`.

use std::ffi::{c_char, c_int};
use std::path::Path;

use async_trait::async_trait;
use futures::stream::BoxStream;
use tokio::sync::watch;

use crate::transport::{
    Jid, LinkState, MediaAttachment, MediaRef, MessageId, MessageTarget, PairCode, QrCode, ReplyTo,
    Result, TransportEvent, TypingState, WhatsAppTransport,
};

/// Opaque handle returned by [`ffi::wa_open`]; `0` indicates an error.
pub type WaHandle = u64;

/// Expected C ABI exported by the Go `whatsmeow` `-buildmode=c-archive` shim.
///
/// Declared as `unsafe extern "C"` without a `#[link]` attribute in this spike
/// stub so `--features backend-whatsmeow` type-checks cleanly without requiring
/// a Go toolchain or compiled `.a` archive.
pub mod ffi {
    use super::{WaHandle, c_char, c_int};

    unsafe extern "C" {
        /// Opens the SQLite store at `store_path` (UTF-8, NUL-terminated) and
        /// creates a `whatsmeow.Client` with companion display name `device_name`
        /// (UTF-8, NUL-terminated; `"theuth"` when NULL/empty) and desktop
        /// platform type. Returns `0` on failure and writes a malloc'd UTF-8
        /// error message to `*err_out` (caller frees with [`wa_free`]).
        pub fn wa_open(
            store_path: *const c_char,
            device_name: *const c_char,
            err_out: *mut *mut c_char,
        ) -> WaHandle;

        /// Connects an already-linked handle, or starts pairing when unlinked.
        ///
        /// - `phone_or_null == NULL`: QR pairing (emits `qr_code` JSON events
        ///   on [`wa_next_event`]) or normal login if already linked; returns
        ///   `NULL` on success.
        /// - `phone_or_null != NULL`: requests an 8-char pair code for that
        ///   phone number and returns a malloc'd UTF-8 JSON `PairCode` string.
        pub fn wa_pair(
            handle: WaHandle,
            phone_or_null: *const c_char,
            err_out: *mut *mut c_char,
        ) -> *mut c_char;

        /// Executes an outbound command encoded as UTF-8 JSON (`send_text`,
        /// `send_media`, `download_media`, `send_reaction`, `mark_read`,
        /// `typing`). Returns a malloc'd UTF-8 JSON reply (caller frees with
        /// [`wa_free`]), or `NULL` with `*err_out` populated on error.
        pub fn wa_send(
            handle: WaHandle,
            req_json: *const c_char,
            err_out: *mut *mut c_char,
        ) -> *mut c_char;

        /// Resolves a JID between phone-number (`@s.whatsapp.net`) and LID
        /// (`@lid`) forms. `target_kind` is `"phone"` or `"lid"`. Returns a
        /// malloc'd UTF-8 JID string when known (caller frees with [`wa_free`]),
        /// or `NULL` when unmapped (with `*err_out` NULL) or on error (with
        /// `*err_out` populated).
        pub fn wa_resolve_jid(
            handle: WaHandle,
            jid: *const c_char,
            target_kind: *const c_char,
            err_out: *mut *mut c_char,
        ) -> *mut c_char;

        /// Polls the handle's event queue for up to `timeout_ms` milliseconds.
        /// Returns a malloc'd UTF-8 JSON string deserializable as
        /// [`crate::transport::TransportEvent`] (caller frees with [`wa_free`]),
        /// or `NULL` on timeout / closed queue.
        pub fn wa_next_event(handle: WaHandle, timeout_ms: u32) -> *mut c_char;

        /// Logs out / unlinks the companion device from the WhatsApp account.
        /// Returns `0` on success, non-zero with `*err_out` on failure.
        pub fn wa_unlink(handle: WaHandle, err_out: *mut *mut c_char) -> c_int;

        /// Disconnects and destroys `handle`, closing its event queue.
        pub fn wa_close(handle: WaHandle);

        /// Frees any `*mut c_char` returned by this ABI.
        pub fn wa_free(ptr: *mut c_char);
    }
}

/// Stub [`WhatsAppTransport`] backed by Go's `whatsmeow` via [`ffi`].
#[derive(Debug)]
pub struct WhatsmeowTransport {
    device_name: String,
    state_rx: watch::Receiver<LinkState>,
    _state_tx: watch::Sender<LinkState>,
}

impl Default for WhatsmeowTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl WhatsmeowTransport {
    /// Creates an uninitialized `whatsmeow` transport handle with default
    /// device name `"theuth"`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_device_name("theuth")
    }

    /// Creates an uninitialized `whatsmeow` transport handle with a custom
    /// companion device name.
    #[must_use]
    pub fn with_device_name(device_name: impl Into<String>) -> Self {
        let (_state_tx, state_rx) = watch::channel(LinkState::Unlinked);
        Self {
            device_name: device_name.into(),
            state_rx,
            _state_tx,
        }
    }

    /// Configured companion device display name.
    #[must_use]
    pub fn device_name(&self) -> &str {
        &self.device_name
    }
}

#[async_trait]
impl WhatsAppTransport for WhatsmeowTransport {
    /// Conservative saved-session check for the `whatsmeow` backend.
    ///
    /// Returns `Ok(true)` whenever `store_path` already exists as a file,
    /// without opening a network connection, creating files, or invoking Go:
    /// `backend-whatsmeow` has no Rust SQLite dependency, and inspecting
    /// `whatsmeow`'s `sqlstore` device table would require a Go-side FFI call
    /// or opening the store through [`ffi::wa_open`]. Returning `Ok(true)` when
    /// the store file exists ensures a linked account reconnects at startup; if
    /// the file has no usable credentials, the channel's startup guard
    /// disconnects on [`LinkState::Pairing`] and returns to idle.
    async fn has_saved_session(&self, store_path: &Path) -> Result<bool> {
        Ok(store_path.is_file())
    }

    async fn connect(&self, _store_path: &Path) -> Result<()> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn disconnect(&self) -> Result<()> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    fn link_state(&self) -> LinkState {
        self.state_rx.borrow().clone()
    }

    fn watch_link_state(&self) -> watch::Receiver<LinkState> {
        self.state_rx.clone()
    }

    fn qr_codes(&self) -> BoxStream<'static, QrCode> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn request_pair_code(&self, _phone_number: &str) -> Result<PairCode> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    fn events(&self) -> BoxStream<'static, TransportEvent> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn send_text(
        &self,
        _to: &Jid,
        _text: &str,
        _reply_to: Option<&ReplyTo>,
    ) -> Result<MessageId> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn send_media(&self, _to: &Jid, _media: MediaAttachment) -> Result<MessageId> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn download_media(&self, _media: &MediaRef) -> Result<Vec<u8>> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn send_reaction(&self, _target: &MessageTarget, _emoji: &str) -> Result<MessageId> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn mark_read(
        &self,
        _chat: &Jid,
        _sender: Option<&Jid>,
        _message_ids: &[MessageId],
    ) -> Result<()> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn typing(&self, _to: &Jid, _state: TypingState) -> Result<()> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn resolve_phone(&self, _jid: &Jid) -> Result<Option<Jid>> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn resolve_lid(&self, _jid: &Jid) -> Result<Option<Jid>> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }

    async fn unlink(&self) -> Result<()> {
        unimplemented!("whatsmeow C ABI backend is a documented stub in this spike")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn has_saved_session_checks_store_file_without_creating_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("whatsapp/wa.db");
        let transport = WhatsmeowTransport::new();

        assert!(!transport.has_saved_session(&db).await.unwrap());
        assert!(
            !db.exists(),
            "has_saved_session must not create a missing store file"
        );

        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"sqlite-placeholder").unwrap();
        assert!(transport.has_saved_session(&db).await.unwrap());
    }
}
