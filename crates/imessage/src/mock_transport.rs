//! Deterministic [`IMessageTransport`] mock for offline tests and isolated live demos.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;

use crate::contract::{DoctorReport, IMessageTransport, InboundMsg, LoginResult, SendReceipt};
use crate::state::normalize_handle;

/// Recorded outbound transport operation for assertions in tests and demos.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MockOp {
    /// Apple ID SRP login attempt.
    Login {
        /// Apple ID email.
        apple_id: String,
    },
    /// 2FA verification submission.
    SubmitTwoFa {
        /// Apple ID email.
        apple_id: String,
        /// Submitted 6-digit code.
        code: String,
    },
    /// SEP BAA device registration.
    Register {
        /// Normalized handle.
        handle: String,
    },
    /// Courier connection attempt.
    Connect,
    /// Outbound text message.
    SendText {
        /// Normalized recipient handle.
        recipient: String,
        /// Plain text payload.
        text: String,
    },
    /// Outbound file attachment.
    SendFile {
        /// Normalized recipient handle.
        recipient: String,
        /// Attachment filename.
        filename: String,
        /// Attachment MIME type.
        mime: String,
    },
    /// Typing indicator update.
    SendTyping {
        /// Normalized recipient handle.
        recipient: String,
        /// Typing state.
        typing: bool,
    },
    /// Sign out and wipe runtime state.
    SignOut,
}

/// Deterministic in-memory mock transport.
#[derive(Default)]
pub struct MockTransport {
    /// Recorded outbound operations.
    pub ops: Mutex<Vec<MockOp>>,
    /// Queued inbound messages returned by [`Self::poll`].
    pub inbound: Mutex<Vec<InboundMsg>>,
    /// Scripted result for [`Self::login`].
    pub login_result: Mutex<Option<Result<LoginResult, String>>>,
    /// Scripted result for [`Self::submit_2fa`].
    pub twofa_result: Mutex<Option<Result<LoginResult, String>>>,
    /// Report returned by [`Self::doctor`].
    pub doctor_report: Mutex<DoctorReport>,
    /// Optional forced error for `send_text` / `send_file`.
    pub fail_send: Mutex<Option<String>>,
    /// Optional countdown `(remaining_successes, error)` to fail a later send (partial delivery tests).
    pub fail_send_after: Mutex<Option<(usize, String)>>,
    /// Scripted errors popped by [`Self::connect`] before succeeding.
    pub connect_errors: Mutex<VecDeque<String>>,
    /// Scripted errors popped by [`Self::poll`] before draining `inbound`.
    pub poll_errors: Mutex<VecDeque<String>>,
    /// Total number of [`Self::connect`] calls observed.
    pub connect_attempts: AtomicUsize,
    /// Optional JSONL audit file where demo runs record every outbound op.
    ops_log: Mutex<Option<PathBuf>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl MockTransport {
    /// Create a fresh mock transport.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a mock transport pre-configured as healthy/connected for isolated demos/tests.
    #[must_use]
    pub fn ready(default_handle: &str, ops_log: Option<PathBuf>) -> Self {
        let mock = Self::new();
        *lock(&mock.doctor_report) = DoctorReport {
            ok: true,
            adi_provisioned: true,
            signed_in: true,
            ids_auth_cert_days: Some(90),
            push_cert_days: Some(365),
            madrid_cert_days: Some(90),
            default_handle: Some(default_handle.to_owned()),
            summary: "mock transport ready".into(),
        };
        *lock(&mock.ops_log) = ops_log;
        mock
    }

    /// Enqueue an inbound message to be drained by the next [`Self::poll`].
    pub fn push_inbound(&self, msg: InboundMsg) {
        lock(&self.inbound).push(msg);
    }

    /// Snapshot every recorded outbound operation so far.
    #[must_use]
    pub fn recorded_ops(&self) -> Vec<MockOp> {
        lock(&self.ops).clone()
    }

    fn next_send_error(&self) -> Option<String> {
        if let Some(err) = lock(&self.fail_send).clone() {
            return Some(err);
        }
        let mut after = lock(&self.fail_send_after);
        if let Some((ref mut remaining, ref err)) = *after {
            if *remaining == 0 {
                return Some(err.clone());
            }
            *remaining -= 1;
        }
        None
    }

    fn record_op(&self, op: MockOp) -> usize {
        if let Some(path) = lock(&self.ops_log).clone()
            && let Ok(line) = serde_json::to_string(&op)
        {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(f, "{line}");
            }
        }
        let mut ops = lock(&self.ops);
        ops.push(op);
        ops.len()
    }
}

impl IMessageTransport for MockTransport {
    fn doctor(&self) -> DoctorReport {
        lock(&self.doctor_report).clone()
    }

    fn login(&self, apple_id: &str, _password: &str) -> Result<LoginResult, String> {
        self.record_op(MockOp::Login {
            apple_id: apple_id.to_owned(),
        });
        if let Some(res) = lock(&self.login_result).clone() {
            return res;
        }
        let handle = normalize_handle(apple_id)
            .unwrap_or_else(|_| format!("mailto:{}", apple_id.trim().to_ascii_lowercase()));
        Ok(LoginResult::Authenticated {
            handles: vec![handle],
        })
    }

    fn submit_2fa(
        &self,
        apple_id: &str,
        _password: &str,
        code: &str,
    ) -> Result<LoginResult, String> {
        self.record_op(MockOp::SubmitTwoFa {
            apple_id: apple_id.to_owned(),
            code: code.to_owned(),
        });
        if let Some(res) = lock(&self.twofa_result).clone() {
            return res;
        }
        let handle = normalize_handle(apple_id)
            .unwrap_or_else(|_| format!("mailto:{}", apple_id.trim().to_ascii_lowercase()));
        Ok(LoginResult::Authenticated {
            handles: vec![handle],
        })
    }

    fn register_device(
        &self,
        handle: &str,
        _baa_cmd: Option<&str>,
        _baa_url: Option<&str>,
    ) -> Result<String, String> {
        let norm = normalize_handle(handle).unwrap_or_else(|_| handle.to_owned());
        self.record_op(MockOp::Register {
            handle: norm.clone(),
        });
        Ok(norm)
    }

    fn verify_registration(&self, loopback: bool) -> Result<String, String> {
        if loopback {
            Ok("verified (loopback)".into())
        } else {
            Ok("verified".into())
        }
    }

    fn connect(&self) -> Result<String, String> {
        self.connect_attempts.fetch_add(1, Ordering::SeqCst);
        self.record_op(MockOp::Connect);
        if let Some(err) = lock(&self.connect_errors).pop_front() {
            return Err(err);
        }
        Ok(lock(&self.doctor_report)
            .default_handle
            .clone()
            .unwrap_or_default())
    }

    fn poll(&self, _timeout_ms: u64, _inbox_dir: &Path) -> Result<Vec<InboundMsg>, String> {
        if let Some(err) = lock(&self.poll_errors).pop_front() {
            return Err(err);
        }
        let mut q = lock(&self.inbound);
        Ok(std::mem::take(&mut *q))
    }

    fn send_text(&self, recipient: &str, text: &str) -> Result<SendReceipt, String> {
        let seq = self.record_op(MockOp::SendText {
            recipient: recipient.to_owned(),
            text: text.to_owned(),
        });
        if let Some(err) = self.next_send_error() {
            return Err(err);
        }
        Ok(SendReceipt {
            guid: format!("MOCK-TEXT-{seq:04}"),
        })
    }

    fn send_file(
        &self,
        recipient: &str,
        _path: &Path,
        filename: &str,
        mime: &str,
        _caption: Option<&str>,
    ) -> Result<SendReceipt, String> {
        let seq = self.record_op(MockOp::SendFile {
            recipient: recipient.to_owned(),
            filename: filename.to_owned(),
            mime: mime.to_owned(),
        });
        if let Some(err) = self.next_send_error() {
            return Err(err);
        }
        Ok(SendReceipt {
            guid: format!("MOCK-FILE-{seq:04}"),
        })
    }

    fn send_typing(&self, recipient: &str, typing: bool) -> Result<(), String> {
        self.record_op(MockOp::SendTyping {
            recipient: recipient.to_owned(),
            typing,
        });
        Ok(())
    }

    fn sign_out(&self) -> Result<(), String> {
        self.record_op(MockOp::SignOut);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn mock_transport_records_ops_and_drains_inbound() {
        let mock = MockTransport::new();
        mock.push_inbound(InboundMsg {
            guid: "IN-1".into(),
            sender: "mailto:peer@example.com".into(),
            chat_id: "mailto:peer@example.com".into(),
            is_group: false,
            group_title: None,
            text: "hello".into(),
            attachments: Vec::new(),
            from_self: false,
        });

        let drained = mock.poll(100, Path::new("/tmp")).unwrap();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].guid, "IN-1");
        assert!(mock.poll(100, Path::new("/tmp")).unwrap().is_empty());

        let _ = mock.login("alice@example.com", "secret-pw").unwrap();
        let _ = mock
            .submit_2fa("alice@example.com", "secret-pw", "123456")
            .unwrap();
        let _ = mock
            .register_device("mailto:alice@example.com", None, None)
            .unwrap();
        let _ = mock.connect().unwrap();
        let r1 = mock.send_text("mailto:peer@example.com", "hi").unwrap();
        assert!(!r1.guid.is_empty());
        let r2 = mock
            .send_file(
                "mailto:peer@example.com",
                &PathBuf::from("/tmp/a.png"),
                "a.png",
                "image/png",
                None,
            )
            .unwrap();
        assert_ne!(r1.guid, r2.guid);
        mock.send_typing("mailto:peer@example.com", true).unwrap();
        mock.sign_out().unwrap();

        let ops = mock.recorded_ops();
        assert_eq!(
            ops,
            vec![
                MockOp::Login {
                    apple_id: "alice@example.com".into()
                },
                MockOp::SubmitTwoFa {
                    apple_id: "alice@example.com".into(),
                    code: "123456".into()
                },
                MockOp::Register {
                    handle: "mailto:alice@example.com".into()
                },
                MockOp::Connect,
                MockOp::SendText {
                    recipient: "mailto:peer@example.com".into(),
                    text: "hi".into()
                },
                MockOp::SendFile {
                    recipient: "mailto:peer@example.com".into(),
                    filename: "a.png".into(),
                    mime: "image/png".into()
                },
                MockOp::SendTyping {
                    recipient: "mailto:peer@example.com".into(),
                    typing: true
                },
                MockOp::SignOut,
            ]
        );
    }

    #[test]
    fn mock_transport_ready_writes_jsonl_ops_log() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("mock_ops.jsonl");
        let transport = MockTransport::ready("mailto:bot@example.com", Some(log_path.clone()));
        assert!(transport.doctor().ok);
        assert_eq!(transport.connect().unwrap(), "mailto:bot@example.com");
        transport
            .send_text("mailto:owner@example.com", "hello from mock")
            .unwrap();
        let lines = std::fs::read_to_string(&log_path).unwrap();
        assert!(lines.contains("mailto:owner@example.com"));
        assert!(lines.contains("hello from mock"));
    }
}
