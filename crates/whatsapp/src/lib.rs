//! WhatsApp channel transport spike crate.
//!
//! Mirrors the protocol tier of `crates/signal`:
//! - [`transport`]: backend-neutral [`WhatsAppTransport`] trait and JSON-safe
//!   neutral types (`Jid`, `MessageId`, `InboundMessage`, `TransportEvent`,
//!   `LinkState`, `TransportError`).
//! - [`mock`]: in-memory [`MockTransport`](mock::MockTransport) test double and
//!   trait-contract tests.
//! - [`wa_rs`]: pure-Rust implementation over `whatsapp-rust` (feature
//!   `backend-whatsapp-rust`, enabled by default).
//! - [`whatsmeow`]: documented C-ABI stub for Go's `whatsmeow` (feature
//!   `backend-whatsmeow`, disabled by default).

pub mod mock;
pub mod transport;
#[cfg(feature = "backend-whatsapp-rust")]
pub mod wa_rs;
#[cfg(feature = "backend-whatsmeow")]
pub mod whatsmeow;

pub use transport::{
    ChatKind, InboundMessage, InboundReaction, InboundReceipt, Jid, LinkState, MediaAttachment,
    MediaKind, MediaRef, MessageId, MessageTarget, PairCode, QrCode, ReceiptKind, ReplyTo, Result,
    TransportError, TransportEvent, TypingEvent, TypingState, WhatsAppTransport,
};
