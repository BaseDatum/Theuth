//! Slash commands for WhatsApp.

use runtime::SessionId;

/// What the channel must do after a command; [`Reply::Text`] is just a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Send this text back.
    Text(String),
    /// `/new`: unbind the thread; the next message starts a session.
    NewThread,
    /// `/resume <id>`: bind the thread to this (validated) session.
    Resume(SessionId),
    /// `/whatsapp allow <n>`: add to the allowlist (owner only).
    Allow(String),
    /// `/whatsapp rm <n>`: remove from the allowlist (owner only).
    RemoveAllowed(String),
    /// `/whatsapp unlink`: drop the registration (owner only).
    Unlink,
    /// `/whatsapp link`: the channel replies with the QR payload.
    Link,
}
