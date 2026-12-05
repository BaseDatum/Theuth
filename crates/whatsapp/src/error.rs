//! Error type for the WhatsApp channel crate.

/// Errors produced by the WhatsApp channel and its transports.
#[derive(Debug, thiserror::Error)]
pub enum WhatsAppError {
    /// The underlying transport failed (network, protocol, store).
    #[error("transport error: {0}")]
    Transport(String),

    /// The WhatsApp account is not linked/registered yet.
    #[error("whatsapp account not registered")]
    NotRegistered,

    /// A referenced entity (conversation, blob, ...) does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// The operation is not supported by this transport build.
    #[error("unsupported: {0}")]
    Unsupported(String),
}

impl From<crate::transport::TransportError> for WhatsAppError {
    fn from(err: crate::transport::TransportError) -> Self {
        match err {
            crate::transport::TransportError::NotLinked => Self::NotRegistered,
            crate::transport::TransportError::Unsupported(op) => Self::Unsupported(op.to_owned()),
            other => Self::Transport(other.to_string()),
        }
    }
}

/// Convenience result alias over [`WhatsAppError`].
pub type Result<T> = std::result::Result<T, WhatsAppError>;
