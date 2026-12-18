//! Who may talk to the helper (251 C4): on macOS a unix socket peer whose `LOCAL_PEERCRED` uid is the
//! `--allow-uid` recorded at install (or root); on Windows a named-pipe client whose token user SID is the
//! installing user's (re-checked through `GetNamedPipeClientProcessId`); on Linux nobody but the parent (stdio).
//!
//! Every check that is not implemented for this OS refuses with [`AuthError::NotImplemented`]: the helper never
//! serves an unchecked peer.

use std::fmt;

/// Why a peer was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// The peer check for this OS is not implemented in this build.
    NotImplemented(&'static str),
    /// The peer is not the allowed user.
    Denied(String),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotImplemented(what) => {
                write!(f, "peer check not implemented on this OS: {what}")
            }
            Self::Denied(why) => write!(f, "peer refused: {why}"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Checks one accepted connection before it is served.
pub trait PeerCheck {
    /// The accepted connection type.
    type Conn;
    /// `Ok` when `conn`'s peer may use the helper.
    fn check(&self, conn: &Self::Conn) -> Result<(), AuthError>;
}

/// Unix socket peers: the uid given with `--allow-uid`, or root.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
pub struct UidCheck {
    /// The uid recorded at install.
    pub allow_uid: Option<u32>,
}

#[cfg(unix)]
impl PeerCheck for UidCheck {
    type Conn = std::os::unix::net::UnixStream;

    fn check(&self, _conn: &Self::Conn) -> Result<(), AuthError> {
        let _ = self.allow_uid;
        Err(AuthError::NotImplemented(
            "unix socket peer credentials (LOCAL_PEERCRED / SO_PEERCRED)",
        ))
    }
}

/// Named-pipe clients: the installing user's SID.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SidCheck;

#[cfg(windows)]
impl PeerCheck for SidCheck {
    type Conn = std::fs::File;

    fn check(&self, _conn: &Self::Conn) -> Result<(), AuthError> {
        Err(AuthError::NotImplemented(
            "named pipe client SID (GetNamedPipeClientProcessId)",
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn unimplemented_check_refuses() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let e = UidCheck {
            allow_uid: Some(501),
        }
        .check(&a)
        .unwrap_err();
        assert!(matches!(e, AuthError::NotImplemented(_)));
        assert!(
            e.to_string()
                .starts_with("peer check not implemented on this OS")
        );
    }
}
