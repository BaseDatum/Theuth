//! Apple ID sign-in, 2FA via native masked `secret_request` cards, vault bundle sync, and BAA registration.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::contract::{
    ChannelState, HostBridge, IMessageTransport, LoginResult, SECRET_APPLE_ID, SECRET_PASSWORD,
    SECRET_STATE_BUNDLE, SECRET_TWOFA, strings,
};
use crate::state::write_atomic_0600;

/// Fixed allowlist of sensitive runtime state files persisted inside [`SECRET_STATE_BUNDLE`].
const BUNDLE_FILES: &[&str] = &[
    "device.json",
    "direct-state.json",
    "client.json",
    "ids_auth.json",
    "push_identity.json",
    "ids_cert.der",
    "ids_key.der",
    "msg_ec.der",
    "msg_rsa.der",
    "ngm_identity.json",
];

fn ensure_dir_0700(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create runtime dir {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod runtime dir {}: {e}", dir.display()))?;
    }
    Ok(())
}

fn harden_runtime_permissions(runtime_dir: &Path) -> Result<(), String> {
    if !runtime_dir.is_dir() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(runtime_dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod runtime dir {}: {e}", runtime_dir.display()))?;
        for entry in fs::read_dir(runtime_dir)
            .map_err(|e| format!("read runtime dir {}: {e}", runtime_dir.display()))?
        {
            let entry = entry.map_err(|e| format!("read runtime dir entry: {e}"))?;
            let path = entry.path();
            if path.is_file() {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("chmod runtime file {}: {e}", path.display()))?;
            }
        }
    }
    Ok(())
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err("invalid hex length".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(format!("invalid hex byte: 0x{b:02x}")),
    }
}

/// Orchestrates credentialed sign-in, 2FA, BAA registration, and encrypted vault persistence.
pub struct AuthFlow;

impl AuthFlow {
    /// Restore `imessage.state.bundle` from the vault into `runtime_dir` with mode `0600`.
    pub fn hydrate_from_vault(host: &dyn HostBridge, runtime_dir: &Path) -> Result<bool, String> {
        let Some((raw_bundle, _version)) = host.secret_get(SECRET_STATE_BUNDLE)? else {
            return Ok(false);
        };
        let raw_bundle = Zeroizing::new(raw_bundle);
        let entries: BTreeMap<String, String> = serde_json::from_str(&raw_bundle)
            .map_err(|e| format!("parse {SECRET_STATE_BUNDLE}: {e}"))?;

        ensure_dir_0700(runtime_dir)?;
        for (filename, encoded) in entries {
            // Strict allowlist check prevents path traversal and unknown writes.
            if !BUNDLE_FILES.contains(&filename.as_str()) {
                continue;
            }
            let decoded = Zeroizing::new(
                hex_decode(&encoded)
                    .map_err(|e| format!("decode {filename} from {SECRET_STATE_BUNDLE}: {e}"))?,
            );
            write_atomic_0600(&runtime_dir.join(&filename), &decoded)?;
        }
        Ok(true)
    }

    /// Snapshot sensitive files from `runtime_dir` into the vault under `imessage.state.bundle`.
    pub fn sync_to_vault(host: &dyn HostBridge, runtime_dir: &Path) -> Result<(), String> {
        harden_runtime_permissions(runtime_dir)?;
        let mut bundle: BTreeMap<String, String> = BTreeMap::new();
        for &filename in BUNDLE_FILES {
            let path = runtime_dir.join(filename);
            if path.is_file() {
                let bytes = Zeroizing::new(
                    fs::read(&path)
                        .map_err(|e| format!("read runtime file {}: {e}", path.display()))?,
                );
                bundle.insert(filename.to_owned(), hex_encode(&bytes));
            }
        }
        let encoded = Zeroizing::new(
            serde_json::to_string(&bundle)
                .map_err(|e| format!("serialize {SECRET_STATE_BUNDLE}: {e}"))?,
        );
        host.secret_set(
            SECRET_STATE_BUNDLE,
            &encoded,
            Some("iMessage encrypted protocol state"),
        )?;
        Ok(())
    }

    /// Trigger the native masked Sign-In `secret_request` card (Apple ID + Password, expires=5m),
    /// run `transport.login`, immediately delete `SECRET_PASSWORD` unless 2FA retry still needs it
    /// (and ALWAYS delete on exit or completion), and return the next [`ChannelState`].
    pub fn start_sign_in(
        host: &dyn HostBridge,
        transport: &dyn IMessageTransport,
        runtime_dir: &Path,
    ) -> Result<ChannelState, String> {
        let card = host.secret_request(
            strings::SIGN_IN_CARD_TITLE,
            json!([
                {
                    "name": SECRET_APPLE_ID,
                    "label": "Apple ID",
                    "masked": false,
                    "note": "Apple ID email"
                },
                {
                    "name": SECRET_PASSWORD,
                    "label": "Password",
                    "masked": true,
                    "note": "Apple ID password (ephemeral; deleted after sign-in)"
                }
            ]),
            Some("5m"),
        )?;

        if card.get("status").and_then(Value::as_str) != Some("stored") {
            return Ok(ChannelState::Unconfigured);
        }

        let apple_id = match host.secret_get(SECRET_APPLE_ID)? {
            Some((val, _)) if !val.trim().is_empty() => val.trim().to_owned(),
            _ => {
                let _ = host.secret_delete(SECRET_PASSWORD);
                return Err("Apple ID was not stored in vault".into());
            }
        };
        // Persist Apple ID as a non-expiring vault entry so the 5-minute card TTL
        // applies only to the ephemeral password and 2FA code, and restarts can still
        // recover the Apple ID for NeedsRegistration fallback.
        if let Err(e) = host.secret_set(SECRET_APPLE_ID, &apple_id, Some("Apple ID email")) {
            let _ = host.secret_delete(SECRET_PASSWORD);
            return Err(e);
        }
        let password = match host.secret_get(SECRET_PASSWORD)? {
            Some((val, _)) if !val.is_empty() => Zeroizing::new(val),
            _ => {
                let _ = host.secret_delete(SECRET_PASSWORD);
                return Err("Apple ID password was not stored in vault".into());
            }
        };

        ensure_dir_0700(runtime_dir)?;
        let result = transport.login(&apple_id, &password);
        drop(password);

        match result {
            Ok(LoginResult::NeedsTwoFactor) => {
                // Retain SECRET_PASSWORD briefly only until submit_twofa completes (bounded by 5m TTL).
                Self::sync_to_vault(host, runtime_dir)?;
                Ok(ChannelState::AwaitingTwoFactor { apple_id })
            }
            Ok(LoginResult::Authenticated { handles }) => {
                let _ = host.secret_delete(SECRET_PASSWORD);
                Self::sync_to_vault(host, runtime_dir)?;
                Ok(ChannelState::NeedsRegistration { apple_id, handles })
            }
            Ok(LoginResult::Blocked(reason)) => {
                let _ = host.secret_delete(SECRET_PASSWORD);
                Ok(ChannelState::Blocked { reason })
            }
            Err(e) => {
                let _ = host.secret_delete(SECRET_PASSWORD);
                Err(e)
            }
        }
    }

    /// Trigger the native masked 2FA `secret_request` card (6-digit code, expires=5m),
    /// submit 2FA via `transport.submit_2fa`, immediately delete BOTH `SECRET_TWOFA` and
    /// `SECRET_PASSWORD`, sync state to vault, and return the next [`ChannelState`].
    pub fn submit_twofa(
        host: &dyn HostBridge,
        transport: &dyn IMessageTransport,
        runtime_dir: &Path,
    ) -> Result<ChannelState, String> {
        let apple_id = match host.secret_get(SECRET_APPLE_ID)? {
            Some((val, _)) if !val.trim().is_empty() => val.trim().to_owned(),
            _ => return Err("sign-in session expired; press Sign in again".into()),
        };
        let password = match host.secret_get(SECRET_PASSWORD)? {
            Some((val, _)) if !val.is_empty() => Zeroizing::new(val),
            _ => return Err("sign-in session expired; press Sign in again".into()),
        };

        let card = host.secret_request(
            strings::TWOFA_CARD_TITLE,
            json!([
                {
                    "name": SECRET_TWOFA,
                    "label": "6-digit verification code",
                    "masked": true,
                    "note": "Trusted-device 2FA code (ephemeral)"
                }
            ]),
            Some("5m"),
        )?;

        if card.get("status").and_then(Value::as_str) != Some("stored") {
            let _ = host.secret_delete(SECRET_TWOFA);
            let _ = host.secret_delete(SECRET_PASSWORD);
            return Ok(ChannelState::Unconfigured);
        }

        let code = match host.secret_get(SECRET_TWOFA)? {
            Some((val, _)) if !val.trim().is_empty() => Zeroizing::new(val.trim().to_owned()),
            _ => {
                let _ = host.secret_delete(SECRET_TWOFA);
                let _ = host.secret_delete(SECRET_PASSWORD);
                return Err("2FA verification code was not stored in vault".into());
            }
        };

        ensure_dir_0700(runtime_dir)?;
        let res = transport.submit_2fa(&apple_id, &password, &code);
        drop(code);
        drop(password);
        let _ = host.secret_delete(SECRET_TWOFA);
        let _ = host.secret_delete(SECRET_PASSWORD);

        match res {
            Ok(LoginResult::Authenticated { handles }) => {
                Self::sync_to_vault(host, runtime_dir)?;
                Ok(ChannelState::NeedsRegistration { apple_id, handles })
            }
            Ok(LoginResult::NeedsTwoFactor) => {
                Err("2FA still required after code submission; press Sign in again".into())
            }
            Ok(LoginResult::Blocked(reason)) => Ok(ChannelState::Blocked { reason }),
            Err(e) => Err(e),
        }
    }

    /// Complete one-time SEP BAA `id-register` for `handle`, sync updated certs to vault, and connect.
    pub fn register_and_connect(
        host: &dyn HostBridge,
        transport: &dyn IMessageTransport,
        runtime_dir: &Path,
        handle: &str,
        baa_cmd: Option<&str>,
        baa_url: Option<&str>,
    ) -> Result<ChannelState, String> {
        ensure_dir_0700(runtime_dir)?;
        let registered = transport.register_device(handle, baa_cmd, baa_url)?;
        Self::sync_to_vault(host, runtime_dir)?;
        let active = transport.connect()?;
        Ok(ChannelState::Connected {
            handle: if active.is_empty() {
                registered
            } else {
                active
            },
        })
    }

    /// Sign out: disconnect transport, wipe `runtime_dir`, delete all `imessage.*` vault keys.
    pub fn sign_out(
        host: &dyn HostBridge,
        transport: &dyn IMessageTransport,
        runtime_dir: &Path,
    ) -> Result<ChannelState, String> {
        let _ = transport.sign_out();
        let _ = fs::remove_dir_all(runtime_dir);
        let _ = host.secret_delete(SECRET_PASSWORD);
        let _ = host.secret_delete(SECRET_TWOFA);
        let _ = host.secret_delete(SECRET_STATE_BUNDLE);
        let _ = host.secret_delete(SECRET_APPLE_ID);
        Ok(ChannelState::Unconfigured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;
    use tempfile::tempdir;

    use crate::mock_transport::{MockOp, MockTransport};

    #[derive(Default)]
    struct FakeHost {
        secrets: Mutex<HashMap<String, (String, u32)>>,
        expiring: Mutex<HashMap<String, bool>>,
        card_responses: Mutex<VecDeque<(String, HashMap<String, String>)>>,
        deleted: Mutex<Vec<String>>,
    }

    impl FakeHost {
        fn enqueue_card(&self, status: &str, values: &[(&str, &str)]) {
            let map = values
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            self.card_responses
                .lock()
                .unwrap()
                .push_back((status.to_owned(), map));
        }

        fn has_secret(&self, key: &str) -> bool {
            self.secrets.lock().unwrap().contains_key(key)
        }

        fn is_expiring(&self, key: &str) -> bool {
            self.expiring
                .lock()
                .unwrap()
                .get(key)
                .copied()
                .unwrap_or(false)
        }
    }

    impl HostBridge for FakeHost {
        fn input_with(&self, _params: Value) -> Result<Value, String> {
            Ok(json!({}))
        }

        fn secret_request(
            &self,
            _title: &str,
            _fields: Value,
            expires: Option<&str>,
        ) -> Result<Value, String> {
            let (status, values) = self
                .card_responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ("declined".into(), HashMap::new()));
            if status == "stored" {
                let mut secrets = self.secrets.lock().unwrap();
                let mut expiring = self.expiring.lock().unwrap();
                for (k, v) in values {
                    let ver = secrets.get(&k).map(|(_, ver)| ver + 1).unwrap_or(1);
                    secrets.insert(k.clone(), (v, ver));
                    expiring.insert(k, expires.is_some());
                }
            }
            Ok(json!({ "status": status }))
        }

        fn secret_get(&self, name: &str) -> Result<Option<(String, u32)>, String> {
            Ok(self.secrets.lock().unwrap().get(name).cloned())
        }

        fn secret_set(&self, name: &str, value: &str, _note: Option<&str>) -> Result<u32, String> {
            let mut secrets = self.secrets.lock().unwrap();
            let ver = secrets.get(name).map(|(_, v)| v + 1).unwrap_or(1);
            secrets.insert(name.to_owned(), (value.to_owned(), ver));
            self.expiring.lock().unwrap().insert(name.to_owned(), false);
            Ok(ver)
        }

        fn secret_delete(&self, name: &str) -> Result<bool, String> {
            self.deleted.lock().unwrap().push(name.to_owned());
            self.expiring.lock().unwrap().remove(name);
            Ok(self.secrets.lock().unwrap().remove(name).is_some())
        }

        fn emit(&self, _event: &str, _data: Value, _session: Option<&str>) {}
        fn log(&self, _level: &str, _message: &str) {}
    }

    #[test]
    fn sign_in_success_deletes_password_and_syncs_vault_bundle() {
        let dir = tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::write(runtime_dir.join("client.json"), b"{\"dsid\":\"123\"}").unwrap();

        let host = FakeHost::default();
        host.enqueue_card(
            "stored",
            &[
                (SECRET_APPLE_ID, "alice@example.com"),
                (SECRET_PASSWORD, "super-secret-pw"),
            ],
        );

        let transport = MockTransport::new();
        *transport.login_result.lock().unwrap() = Some(Ok(LoginResult::Authenticated {
            handles: vec!["mailto:alice@example.com".into()],
        }));

        let state = AuthFlow::start_sign_in(&host, &transport, &runtime_dir).unwrap();
        assert_eq!(
            state,
            ChannelState::NeedsRegistration {
                apple_id: "alice@example.com".into(),
                handles: vec!["mailto:alice@example.com".into()],
            }
        );
        assert!(!host.has_secret(SECRET_PASSWORD));
        assert!(host.has_secret(SECRET_APPLE_ID));
        assert!(
            !host.is_expiring(SECRET_APPLE_ID),
            "Apple ID must be re-stored without expiry so restarts do not lose it"
        );
        assert!(host.has_secret(SECRET_STATE_BUNDLE));

        // Hydrating into a fresh directory restores client.json.
        let restored_dir = dir.path().join("restored");
        assert!(AuthFlow::hydrate_from_vault(&host, &restored_dir).unwrap());
        assert_eq!(
            fs::read(restored_dir.join("client.json")).unwrap(),
            b"{\"dsid\":\"123\"}"
        );
    }

    #[test]
    fn sign_in_2fa_flow_deletes_both_password_and_twofa_code() {
        let dir = tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::write(runtime_dir.join("device.json"), b"{}").unwrap();

        let host = FakeHost::default();
        host.enqueue_card(
            "stored",
            &[
                (SECRET_APPLE_ID, "alice@example.com"),
                (SECRET_PASSWORD, "ephemeral-pw"),
            ],
        );
        host.enqueue_card("stored", &[(SECRET_TWOFA, "654321")]);

        let transport = MockTransport::new();
        *transport.login_result.lock().unwrap() = Some(Ok(LoginResult::NeedsTwoFactor));
        *transport.twofa_result.lock().unwrap() = Some(Ok(LoginResult::Authenticated {
            handles: vec!["mailto:alice@example.com".into()],
        }));

        let st1 = AuthFlow::start_sign_in(&host, &transport, &runtime_dir).unwrap();
        assert_eq!(
            st1,
            ChannelState::AwaitingTwoFactor {
                apple_id: "alice@example.com".into(),
            }
        );
        // Password retained only while awaiting 2FA completion, and still expiring.
        assert!(host.has_secret(SECRET_PASSWORD));
        assert!(host.is_expiring(SECRET_PASSWORD));
        // Apple ID was immediately promoted to a non-expiring entry.
        assert!(host.has_secret(SECRET_APPLE_ID));
        assert!(!host.is_expiring(SECRET_APPLE_ID));

        let st2 = AuthFlow::submit_twofa(&host, &transport, &runtime_dir).unwrap();
        assert_eq!(
            st2,
            ChannelState::NeedsRegistration {
                apple_id: "alice@example.com".into(),
                handles: vec!["mailto:alice@example.com".into()],
            }
        );
        assert!(!host.has_secret(SECRET_PASSWORD));
        assert!(!host.has_secret(SECRET_TWOFA));
        assert!(host.has_secret(SECRET_STATE_BUNDLE));
        let deleted = host.deleted.lock().unwrap().clone();
        assert!(deleted.contains(&SECRET_TWOFA.to_owned()));
        assert!(deleted.contains(&SECRET_PASSWORD.to_owned()));
        assert_eq!(
            transport.recorded_ops(),
            vec![
                MockOp::Login {
                    apple_id: "alice@example.com".into()
                },
                MockOp::SubmitTwoFa {
                    apple_id: "alice@example.com".into(),
                    code: "654321".into()
                },
            ]
        );
    }

    #[test]
    fn sign_in_declined_returns_unconfigured_and_never_calls_login() {
        let dir = tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");

        let host = FakeHost::default();
        host.enqueue_card("declined", &[]);
        let transport = MockTransport::new();

        let state = AuthFlow::start_sign_in(&host, &transport, &runtime_dir).unwrap();
        assert_eq!(state, ChannelState::Unconfigured);
        assert!(transport.recorded_ops().is_empty());
    }

    #[test]
    fn sign_in_blocked_6005_returns_blocked_and_deletes_password() {
        let dir = tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");

        let host = FakeHost::default();
        host.enqueue_card(
            "stored",
            &[
                (SECRET_APPLE_ID, "alice@example.com"),
                (SECRET_PASSWORD, "ephemeral-pw"),
            ],
        );
        let transport = MockTransport::new();
        *transport.login_result.lock().unwrap() =
            Some(Ok(LoginResult::Blocked(strings::APPLE_BLOCKED_HINT.into())));

        let state = AuthFlow::start_sign_in(&host, &transport, &runtime_dir).unwrap();
        assert_eq!(
            state,
            ChannelState::Blocked {
                reason: strings::APPLE_BLOCKED_HINT.into(),
            }
        );
        assert!(!host.has_secret(SECRET_PASSWORD));
    }

    #[test]
    fn hydrate_ignores_path_traversal_filenames() {
        let dir = tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");

        let host = FakeHost::default();
        let malicious_bundle = json!({
            "../escaped.txt": hex_encode(b"pwned"),
            "/tmp/absolute.txt": hex_encode(b"pwned"),
            "sub/nested.json": hex_encode(b"pwned"),
            "unknown.json": hex_encode(b"ignored"),
            "device.json": hex_encode(b"{\"ok\":true}")
        })
        .to_string();
        host.secret_set(SECRET_STATE_BUNDLE, &malicious_bundle, None)
            .unwrap();

        assert!(AuthFlow::hydrate_from_vault(&host, &runtime_dir).unwrap());
        assert!(runtime_dir.join("device.json").exists());
        assert!(!dir.path().join("escaped.txt").exists());
        assert!(!runtime_dir.join("unknown.json").exists());
        assert!(!runtime_dir.join("sub").exists());
    }

    #[test]
    fn sign_out_wipes_runtime_dir_and_deletes_all_vault_keys() {
        let dir = tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::write(runtime_dir.join("ids_key.der"), b"secret-key").unwrap();

        let host = FakeHost::default();
        host.secret_set(SECRET_APPLE_ID, "alice@example.com", None)
            .unwrap();
        host.secret_set(SECRET_PASSWORD, "pw", None).unwrap();
        host.secret_set(SECRET_TWOFA, "123456", None).unwrap();
        host.secret_set(SECRET_STATE_BUNDLE, "{}", None).unwrap();

        let transport = MockTransport::new();
        let state = AuthFlow::sign_out(&host, &transport, &runtime_dir).unwrap();
        assert_eq!(state, ChannelState::Unconfigured);
        assert!(!runtime_dir.exists());
        assert!(!host.has_secret(SECRET_APPLE_ID));
        assert!(!host.has_secret(SECRET_PASSWORD));
        assert!(!host.has_secret(SECRET_TWOFA));
        assert!(!host.has_secret(SECRET_STATE_BUNDLE));
        assert_eq!(transport.recorded_ops(), vec![MockOp::SignOut]);
    }
}
