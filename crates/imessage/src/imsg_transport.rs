//! Real [`IMessageTransport`] backed by `ehmo/imsg` (rev `2c7ceb08`, macOS only).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use imsg::adi_provision::{DeviceHeaders, provision_direct};
use imsg::anisette::{AnisetteConfig, AnisetteProvider, DirectAnisette, MacAnisetteProvider};
use imsg::apns::{CourierLifecycle, PushIdentity, RsaPrivateKey, obtain_push_identity};
use imsg::client::{AuthOutcome, Client};
use imsg::csr::{IdsRegistrationRsaKeyPair, cert_validity_unix};
use imsg::error::IMessageError;
use imsg::ids::{
    AuthSignatureMaterial, BaaSigner, IdsAuthMaterial, RemoteBaaSigner, build_register_request,
    device_ua,
};
use imsg::message_ops::TypingPayload;
use imsg::messages::{
    IMMessage, IdSigningKey, IdsMessageIdentity, Messenger, ReceivedEvent, TOPIC_MADRID,
    TOPIC_PRIVATE_IDS,
};
use imsg::mmcs_upload::MmcsConfig;
use imsg::nac::{NacProvider, PureRustNacProvider};
use imsg::ngm::NgmIdentity;
use imsg::store::LocalStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::hex_encode;
use crate::contract::{
    DoctorReport, IMessageConfig, IMessageTransport, InboundAttachment, InboundMsg, LoginResult,
    SendReceipt, strings,
};
use crate::state::{normalize_handle, write_atomic_0600};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RuntimeMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    apple_id_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_handle: Option<String>,
}

#[derive(Default)]
struct Inner {
    client: Option<Client>,
    messenger: Option<Messenger>,
    store: Option<LocalStore>,
    self_handle: Option<String>,
    ids_cert: Option<Vec<u8>>,
    ids_key: Option<RsaPrivateKey>,
}

/// Pure-Rust iMessage transport delegating to `imsg::{Client, CourierLifecycle, Messenger, LocalStore}`.
pub struct ImsgTransport {
    runtime_dir: PathBuf,
    inner: Mutex<Inner>,
}

impl ImsgTransport {
    /// Construct a transport rooted at `runtime_dir` (`<data_dir>/imessage/runtime`).
    #[must_use]
    pub fn new(runtime_dir: PathBuf) -> Self {
        Self {
            runtime_dir,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// The hydrated runtime state directory.
    #[must_use]
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    fn lock_inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn load_runtime_meta(&self) -> RuntimeMeta {
        fs::read_to_string(self.runtime_dir.join("config.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<RuntimeMeta>(&s).ok())
            .unwrap_or_default()
    }

    fn save_runtime_meta(&self, meta: &RuntimeMeta) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(meta)
            .map_err(|e| format!("serialize runtime config.json: {e}"))?;
        write_atomic_0600(&self.runtime_dir.join("config.json"), &bytes)
    }

    fn resolve_handle(&self, cached: Option<&str>) -> Option<String> {
        if let Some(h) = cached.filter(|s| !s.trim().is_empty()) {
            return Some(normalize_handle(h).unwrap_or_else(|_| h.to_owned()));
        }
        if let Ok(env_h) = std::env::var("IMSG_HANDLE") {
            let trimmed = env_h.trim();
            if !trimmed.is_empty() {
                return Some(normalize_handle(trimmed).unwrap_or_else(|_| trimmed.to_owned()));
            }
        }
        if let Some(h) = self.load_runtime_meta().default_handle {
            let trimmed = h.trim();
            if !trimmed.is_empty() {
                return Some(normalize_handle(trimmed).unwrap_or_else(|_| trimmed.to_owned()));
            }
        }
        if let Some(parent) = self.runtime_dir.parent()
            && let Ok(raw) = fs::read_to_string(parent.join("config.json"))
            && let Ok(cfg) = serde_json::from_str::<IMessageConfig>(&raw)
            && let Some(h) = cfg.self_handle
        {
            let trimmed = h.trim();
            if !trimmed.is_empty() {
                return Some(normalize_handle(trimmed).unwrap_or_else(|_| trimmed.to_owned()));
            }
        }
        None
    }

    fn complete_post_login(
        &self,
        client: &mut Client,
        apple_id: &str,
        headers: &DeviceHeaders,
        ani: &mut dyn AnisetteProvider,
    ) -> Result<LoginResult, String> {
        if let Err(e) = client.mme_login(apple_id, &headers.unique_device_id, ani) {
            let msg = e.to_string();
            if is_apple_blocked(&msg) {
                return Ok(LoginResult::Blocked(strings::APPLE_BLOCKED_HINT.into()));
            }
            return Err(msg);
        }

        client
            .save_state(&self.runtime_dir.join("client.json"))
            .map_err(|e| e.to_string())?;

        if let Ok(mut store) = LocalStore::open(&self.runtime_dir)
            && let Ok(bag) = client.ensure_ids_bag()
        {
            store.set_ids_bag(bag.clone());
            let _ = store.save();
        }

        let auth_path = self.runtime_dir.join("ids_auth.json");
        let auth = match IdsAuthMaterial::load_json(&auth_path).map_err(|e| e.to_string())? {
            Some(existing)
                if existing
                    .validity_unix()
                    .is_ok_and(|(_, na)| na > now_unix_secs().saturating_add(86_400)) =>
            {
                existing
            }
            _ => {
                let reg_key = IdsRegistrationRsaKeyPair::generate().map_err(|e| e.to_string())?;
                let auth_cert_der = match client.authenticate_ds(&reg_key) {
                    Ok(der) => der,
                    Err(e) => {
                        let msg = e.to_string();
                        if is_apple_blocked(&msg) {
                            return Ok(LoginResult::Blocked(strings::APPLE_BLOCKED_HINT.into()));
                        }
                        return Err(msg);
                    }
                };
                let mat = IdsAuthMaterial {
                    reg_key,
                    auth_cert_der,
                };
                mat.save_json(&auth_path).map_err(|e| e.to_string())?;
                mat
            }
        };

        let mut handles: Vec<String> = Vec::new();
        let fetched = client.get_handles().or_else(|_| {
            if let Ok(Some(push)) =
                PushIdentity::load_json(&self.runtime_dir.join("push_identity.json"))
                && !push.token.is_empty()
            {
                return client.get_handles_signed(&auth, &push);
            }
            Err(IMessageError::Ids("handles unavailable".into()))
        });
        if let Ok(acct) = fetched {
            for raw in acct.confirmed.into_iter().chain(acct.candidate) {
                let norm = normalize_handle(&raw).unwrap_or(raw);
                if !handles.iter().any(|h| h == &norm) {
                    handles.push(norm);
                }
            }
        }
        if handles.is_empty() {
            let fallback = normalize_handle(apple_id)
                .unwrap_or_else(|_| format!("mailto:{}", apple_id.trim().to_ascii_lowercase()));
            handles.push(fallback);
        }

        let mut meta = self.load_runtime_meta();
        meta.apple_id_email = Some(apple_id.to_owned());
        if meta.default_handle.is_none() {
            meta.default_handle = handles.first().cloned();
        }
        let _ = self.save_runtime_meta(&meta);

        Ok(LoginResult::Authenticated { handles })
    }
}

impl IMessageTransport for ImsgTransport {
    fn doctor(&self) -> DoctorReport {
        let dir = &self.runtime_dir;
        let now = now_unix_secs();

        let adi_provisioned =
            dir.join("device.json").is_file() && dir.join("direct-state.json").is_file();

        let signed_in = load_client_from_dir(dir)
            .ok()
            .and_then(|c| c.login_session().map(|l| !l.needs_2fa))
            .unwrap_or(false);

        let ids_auth_cert_days = IdsAuthMaterial::load_json(&dir.join("ids_auth.json"))
            .ok()
            .flatten()
            .and_then(|auth| auth.validity_unix().ok())
            .map(|(_, na)| days_until(na, now));

        let push_cert_days = PushIdentity::load_json(&dir.join("push_identity.json"))
            .ok()
            .flatten()
            .filter(|p| !p.token.is_empty())
            .and_then(|push| cert_validity_unix(&push.cert_der).ok())
            .map(|(_, na)| days_until(na, now));

        let madrid_cert_days = fs::read(dir.join("ids_cert.der"))
            .ok()
            .and_then(|cert| cert_validity_unix(&cert).ok())
            .map(|(_, na)| days_until(na, now));

        let has_ngm = NgmIdentity::load_json(&dir.join("ngm_identity.json"))
            .ok()
            .flatten()
            .is_some();

        let cached_handle = self.lock_inner().self_handle.clone();
        let default_handle = self.resolve_handle(cached_handle.as_deref());

        let mut missing: Vec<&'static str> = Vec::new();
        if !adi_provisioned {
            missing.push("adi");
        }
        if !signed_in {
            missing.push("sign-in");
        }
        if !ids_auth_cert_days.is_some_and(|d| d > 0) {
            missing.push("ids_auth");
        }
        if !push_cert_days.is_some_and(|d| d > 0) {
            missing.push("push");
        }
        if !madrid_cert_days.is_some_and(|d| d > 0) {
            missing.push("madrid_cert");
        }
        if !has_ngm {
            missing.push("ngm");
        }
        if default_handle.is_none() {
            missing.push("handle");
        }

        let ok = missing.is_empty();
        let summary = if ok {
            "ready".into()
        } else {
            format!("incomplete: {}", missing.join(", "))
        };

        DoctorReport {
            ok,
            adi_provisioned,
            signed_in,
            ids_auth_cert_days,
            push_cert_days,
            madrid_cert_days,
            default_handle,
            summary,
        }
    }

    fn login(&self, apple_id: &str, password: &str) -> Result<LoginResult, String> {
        let mut inner = self.lock_inner();
        let (headers, mut ani) = ensure_provisioned_anisette(&self.runtime_dir)?;

        let mut client = Client::new();
        let outcome = match client.login(apple_id, password, &mut *ani) {
            Ok(outcome) => outcome,
            Err(IMessageError::TwoFactorRequired) => AuthOutcome::NeedsTwoFactor,
            Err(e) => {
                let msg = e.to_string();
                if is_apple_blocked(&msg) {
                    return Ok(LoginResult::Blocked(strings::APPLE_BLOCKED_HINT.into()));
                }
                return Err(msg);
            }
        };

        if outcome == AuthOutcome::NeedsTwoFactor {
            if let Err(e) = client.trigger_2fa(&mut *ani) {
                let msg = e.to_string();
                if is_apple_blocked(&msg) {
                    return Ok(LoginResult::Blocked(strings::APPLE_BLOCKED_HINT.into()));
                }
                return Err(msg);
            }
            client
                .save_state(&self.runtime_dir.join("client.json"))
                .map_err(|e| e.to_string())?;
            let mut meta = self.load_runtime_meta();
            meta.apple_id_email = Some(apple_id.to_owned());
            let _ = self.save_runtime_meta(&meta);
            inner.client = Some(client);
            return Ok(LoginResult::NeedsTwoFactor);
        }

        let res = self.complete_post_login(&mut client, apple_id, &headers, &mut *ani);
        inner.client = Some(client);
        res
    }

    fn submit_2fa(
        &self,
        apple_id: &str,
        password: &str,
        code: &str,
    ) -> Result<LoginResult, String> {
        let mut inner = self.lock_inner();
        let (headers, mut ani) = ensure_provisioned_anisette(&self.runtime_dir)?;

        let mut client = match inner.client.take() {
            Some(c) => c,
            None => load_client_from_dir(&self.runtime_dir)?,
        };

        if let Err(e) = client.submit_2fa(code, &mut *ani) {
            let msg = e.to_string();
            inner.client = Some(client);
            if is_apple_blocked(&msg) {
                return Ok(LoginResult::Blocked(strings::APPLE_BLOCKED_HINT.into()));
            }
            return Err(msg);
        }

        // Wait briefly inside Apple's 2FA trust window before re-running SRP login.
        std::thread::sleep(Duration::from_secs(1));

        let outcome = match client.login(apple_id, password, &mut *ani) {
            Ok(outcome) => outcome,
            Err(IMessageError::TwoFactorRequired) => AuthOutcome::NeedsTwoFactor,
            Err(e) => {
                let msg = e.to_string();
                inner.client = Some(client);
                if is_apple_blocked(&msg) {
                    return Ok(LoginResult::Blocked(strings::APPLE_BLOCKED_HINT.into()));
                }
                return Err(msg);
            }
        };

        if outcome == AuthOutcome::NeedsTwoFactor {
            let _ = client.save_state(&self.runtime_dir.join("client.json"));
            inner.client = Some(client);
            return Err("2FA still required after code submission".into());
        }

        let res = self.complete_post_login(&mut client, apple_id, &headers, &mut *ani);
        inner.client = Some(client);
        res
    }

    fn register_device(
        &self,
        handle: &str,
        baa_cmd: Option<&str>,
        baa_url: Option<&str>,
    ) -> Result<String, String> {
        let mut inner = self.lock_inner();
        let dir = &self.runtime_dir;
        let norm_handle = normalize_handle(handle)?;

        let ids_cert_path = dir.join("ids_cert.der");
        let ids_key_path = dir.join("ids_key.der");
        let ngm_path = dir.join("ngm_identity.json");
        let msg_ec_path = dir.join("msg_ec.der");
        let msg_rsa_path = dir.join("msg_rsa.der");

        // Guard against redundant id-register calls to protect Apple's ~10/serial cap.
        if ids_cert_path.is_file()
            && ids_key_path.is_file()
            && ngm_path.is_file()
            && msg_ec_path.is_file()
            && msg_rsa_path.is_file()
            && let Ok(existing_cert) = fs::read(&ids_cert_path)
            && let Ok((_, na)) = cert_validity_unix(&existing_cert)
            && na > now_unix_secs().saturating_add(3600)
        {
            let mut meta = self.load_runtime_meta();
            meta.default_handle = Some(norm_handle.clone());
            let _ = self.save_runtime_meta(&meta);
            inner.self_handle = Some(norm_handle.clone());
            inner.ids_cert = Some(existing_cert);
            if let Ok(key_bytes) = fs::read(&ids_key_path)
                && let Ok(key) = RsaPrivateKey::from_pkcs1_der(&key_bytes)
            {
                inner.ids_key = Some(key);
            }
            return Ok(norm_handle);
        }

        if inner.client.is_none() {
            inner.client = Some(load_client_from_dir(dir)?);
        }
        let client = inner.client.as_ref().expect("client loaded");
        let dsid = client
            .login_session()
            .map(|l| l.dsid.clone())
            .ok_or_else(|| "missing login session; sign in first".to_owned())?;
        let user_id = format!("D:{dsid}");
        let ids_client = client.ids_client();

        let auth = IdsAuthMaterial::load_json(&dir.join("ids_auth.json"))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "missing ids_auth.json; sign in first".to_owned())?;

        let push_path = dir.join("push_identity.json");
        let push = match PushIdentity::load_json(&push_path).map_err(|e| e.to_string())? {
            Some(mut existing) => {
                if existing.token.is_empty() {
                    existing.refresh_token().map_err(|e| e.to_string())?;
                    existing.save_json(&push_path).map_err(|e| e.to_string())?;
                }
                existing
            }
            None => {
                let enrolled = obtain_push_identity().map_err(|e| e.to_string())?;
                enrolled.save_json(&push_path).map_err(|e| e.to_string())?;
                enrolled
            }
        };
        if push.token.is_empty() {
            return Err("APNs push identity has an empty push token".into());
        }

        let msg_id = if msg_ec_path.is_file() && msg_rsa_path.is_file() {
            let ec = fs::read(&msg_ec_path).map_err(|e| format!("read msg_ec.der: {e}"))?;
            let rsa = fs::read(&msg_rsa_path).map_err(|e| format!("read msg_rsa.der: {e}"))?;
            IdsMessageIdentity::from_der(&ec, &rsa).map_err(|e| e.to_string())?
        } else {
            let fresh = IdsMessageIdentity::generate().map_err(|e| e.to_string())?;
            write_atomic_0600(&msg_ec_path, fresh.signing_pkcs8())?;
            write_atomic_0600(&msg_rsa_path, &fresh.encryption_pkcs1())?;
            fresh
        };

        let ngm = match NgmIdentity::load_json(&ngm_path).map_err(|e| e.to_string())? {
            Some(existing) => existing,
            None => {
                let fresh = NgmIdentity::generate().map_err(|e| e.to_string())?;
                fresh.save_json(&ngm_path).map_err(|e| e.to_string())?;
                fresh
            }
        };
        let prekey_data = ngm.build_prekey_data().map_err(|e| e.to_string())?;
        let kt_loggable = ngm.kt_loggable_data().map_err(|e| e.to_string())?;
        ngm.save_json(&ngm_path).map_err(|e| e.to_string())?;

        let baa_signer = build_baa_signer(baa_cmd, baa_url)?;
        if let Some(ref signer) = baa_signer {
            let _ = signer.baa_cert_chain().map_err(|e| e.to_string())?;
            let _ = signer
                .sign_ecdsa_sha256(b"imsg-baa-preflight")
                .map_err(|e| e.to_string())?;
        }

        let mut nac = PureRustNacProvider::new();
        let vd_b64 = nac.generate_validation_data().map_err(|e| e.to_string())?;
        let vd = base64_decode(vd_b64.trim())?;

        let mut req = build_register_request(
            &user_id,
            std::slice::from_ref(&norm_handle),
            &vd,
            &msg_id.encode_public(),
            &prekey_data,
            &kt_loggable,
            None,
            None,
            None,
        )
        .map_err(|e| e.to_string())?;

        let reg_rsa =
            RsaPrivateKey::from_pkcs1_der(auth.reg_key.pkcs1_der()).map_err(|e| e.to_string())?;
        let push_sig = push.push_signature_material(&req.body_bytes);
        let auth_sig = AuthSignatureMaterial::from_rsa_key(
            &reg_rsa,
            &auth.auth_cert_der,
            &req.body_bytes,
            &push.token,
        );
        req = req.with_signatures(Some(&push_sig), Some(&auth_sig));
        if baa_signer.is_some() {
            req.headers.push(("absinthe-baa".into(), "true".into()));
        }

        let resp = ids_client
            .register_with_baa(&req, &push.token, baa_signer.as_deref(), true)
            .map_err(|e| {
                let msg = e.to_string();
                if is_apple_blocked(&msg) {
                    strings::APPLE_BLOCKED_HINT.to_owned()
                } else {
                    msg
                }
            })?;

        let dict = resp
            .as_dictionary()
            .ok_or_else(|| "id-register response is not a dict".to_owned())?;
        let top_status = dict
            .get("status")
            .and_then(|v| v.as_signed_integer())
            .unwrap_or(-1);
        if top_status != 0 {
            return Err(format_register_status_err("top", top_status));
        }

        let svc = dict
            .get("services")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_dictionary())
            .ok_or_else(|| "id-register missing services[0]".to_owned())?;
        let svc_status = svc
            .get("status")
            .and_then(|v| v.as_signed_integer())
            .unwrap_or(-1);
        if svc_status != 0 {
            return Err(format_register_status_err("service", svc_status));
        }

        let user = svc
            .get("users")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_dictionary())
            .ok_or_else(|| "id-register missing users[0]".to_owned())?;
        let user_status = user
            .get("status")
            .and_then(|v| v.as_signed_integer())
            .unwrap_or(-1);
        if user_status != 0 {
            return Err(format_register_status_err("user", user_status));
        }

        let cert_der = user
            .get("cert")
            .and_then(|v| v.as_data())
            .ok_or_else(|| "id-register missing issued cert".to_owned())?;

        write_atomic_0600(&ids_cert_path, cert_der)?;
        write_atomic_0600(&ids_key_path, auth.reg_key.pkcs1_der())?;

        let now_s = now_unix_secs();
        let renew_at_s = cert_validity_unix(cert_der)
            .ok()
            .map(|(_, na)| {
                na.saturating_sub(7 * 86_400)
                    .max(now_s.saturating_add(3600))
            })
            .unwrap_or_else(|| now_s.saturating_add(30 * 86_400));
        if let Ok(mut store) = LocalStore::open(dir) {
            store.set_registration_schedule(now_s, renew_at_s);
            let _ = store.save();
        }

        let mut meta = self.load_runtime_meta();
        meta.default_handle = Some(norm_handle.clone());
        let _ = self.save_runtime_meta(&meta);

        // Fail-closed live id-query verification proving Apple published our push token.
        if let Err(err) = verify_self_published(dir, &norm_handle, &push.token) {
            if err.starts_with("routing verification failed:") {
                let _ = fs::remove_file(&ids_cert_path);
            }
            return Err(err);
        }

        inner.self_handle = Some(norm_handle.clone());
        inner.ids_cert = Some(cert_der.to_vec());
        inner.ids_key = Some(reg_rsa);
        Ok(norm_handle)
    }

    fn verify_registration(&self, loopback: bool) -> Result<String, String> {
        let inner = self.lock_inner();
        let dir = &self.runtime_dir;
        let handle = self
            .resolve_handle(inner.self_handle.as_deref())
            .ok_or_else(|| "no registered handle configured".to_owned())?;
        drop(inner);

        let push = PushIdentity::load_json(&dir.join("push_identity.json"))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "missing push_identity.json".to_owned())?;
        let ids_cert =
            fs::read(dir.join("ids_cert.der")).map_err(|_| "missing ids_cert.der".to_owned())?;
        let (_, na) = cert_validity_unix(&ids_cert).map_err(|e| e.to_string())?;
        let days = days_until(na, now_unix_secs());
        if days <= 0 {
            return Err(format!("ids_cert.der is expired ({days} days remaining)"));
        }

        let (total, has_ngm, has_tetra) = verify_self_published(dir, &handle, &push.token)?;

        if loopback {
            let mut store = LocalStore::open(dir).map_err(|e| e.to_string())?;
            let mut bundle = open_courier_bundle(dir, &handle)?;
            let _ = store.restore_messenger(&mut bundle.messenger);
            let signer = IdSigningKey::Rsa {
                key: &bundle.ids_key,
                cert_der: &bundle.ids_cert,
            };
            let probe_text = format!("theuth imessage loopback {}", now_unix_secs());
            let msg = IMMessage::new_text(&probe_text, vec![handle.clone()], handle.clone());
            let targets = bundle
                .messenger
                .query_devices(std::slice::from_ref(&handle), &signer)
                .map_err(|e| e.to_string())?;
            bundle
                .messenger
                .send_message_to_devices(&msg, &targets)
                .map_err(|e| e.to_string())?;
            let events = bundle
                .messenger
                .poll_messages_with_signer(Duration::from_secs(10), &HashMap::new(), Some(&signer))
                .map_err(|e| e.to_string())?;
            let mut confirmed = false;
            let mut received_back = false;
            for ev in &events {
                store.apply_event(ev);
                match ev {
                    ReceivedEvent::SendConfirm { status: 0, .. } => confirmed = true,
                    ReceivedEvent::Message { msg: m, .. } if m.text == probe_text => {
                        received_back = true;
                    }
                    _ => {}
                }
            }
            let _ = store.snapshot_messenger(&bundle.messenger);
            let _ = store.save();
            if !confirmed && !received_back {
                return Err(
                    "loopback probe did not receive SendConfirm status=0 or incoming message within 10s"
                        .into(),
                );
            }
            return Ok(format!(
                "verified {handle} ({total} device(s), ngm={has_ngm}, tetra={has_tetra}, loopback=ok)"
            ));
        }

        Ok(format!(
            "verified {handle} ({total} device(s), ngm={has_ngm}, tetra={has_tetra}, cert_days={days})"
        ))
    }

    fn connect(&self) -> Result<String, String> {
        let mut inner = self.lock_inner();
        let dir = &self.runtime_dir;
        let handle = self
            .resolve_handle(inner.self_handle.as_deref())
            .ok_or_else(|| "no registered handle configured".to_owned())?;

        let mut bundle = open_courier_bundle(dir, &handle)?;
        let mut store = LocalStore::open(dir).map_err(|e| e.to_string())?;
        let _ = store.restore_messenger(&mut bundle.messenger);

        let signer = IdSigningKey::Rsa {
            key: &bundle.ids_key,
            cert_der: &bundle.ids_cert,
        };
        if let Ok(targets) = bundle
            .messenger
            .query_devices(std::slice::from_ref(&handle), &signer)
        {
            store.cache_peer_targets(&targets, now_unix_secs());
            let _ = store.save();
        }

        inner.messenger = Some(bundle.messenger);
        inner.store = Some(store);
        inner.self_handle = Some(handle.clone());
        inner.ids_cert = Some(bundle.ids_cert);
        inner.ids_key = Some(bundle.ids_key);
        Ok(handle)
    }

    fn poll(&self, timeout_ms: u64, inbox_dir: &Path) -> Result<Vec<InboundMsg>, String> {
        let mut inner = self.lock_inner();
        let Inner {
            messenger,
            store,
            ids_cert,
            ids_key,
            self_handle,
            ..
        } = &mut *inner;

        let messenger = messenger
            .as_mut()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_cert = ids_cert
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_key = ids_key
            .as_ref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let self_handle = self_handle
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;

        let signer = IdSigningKey::Rsa {
            key: ids_key,
            cert_der: ids_cert,
        };
        let events = messenger
            .poll_messages_with_signer(
                Duration::from_millis(timeout_ms),
                &HashMap::new(),
                Some(&signer),
            )
            .map_err(|e| e.to_string())?;

        if events.is_empty() {
            return Ok(Vec::new());
        }

        let mut inbound = Vec::new();
        let mut mmcs_cfg_cache: Option<MmcsConfig> = None;

        for ev in &events {
            if let Some(st) = store.as_mut() {
                st.apply_event(ev);
            }

            if let ReceivedEvent::Message { msg, sender, .. } = ev {
                let norm_sender = normalize_handle(sender).unwrap_or_else(|_| sender.clone());
                let from_self = norm_sender == self_handle;

                let mut others: Vec<String> = Vec::new();
                for p in &msg.participants {
                    let norm_p = normalize_handle(p).unwrap_or_else(|_| p.clone());
                    if norm_p != self_handle && !others.iter().any(|x| x == &norm_p) {
                        others.push(norm_p);
                    }
                }

                let is_group =
                    others.len() > 1 || (msg.group_name.is_some() && !msg.group_id.is_empty());
                let chat_id = if is_group {
                    if !msg.group_id.is_empty() {
                        msg.group_id.clone()
                    } else {
                        LocalStore::thread_key(&msg.participants)
                    }
                } else if from_self {
                    others
                        .first()
                        .cloned()
                        .unwrap_or_else(|| norm_sender.clone())
                } else {
                    norm_sender.clone()
                };

                let mut attachments = Vec::new();
                if !msg.attachments.is_empty() {
                    let _ = fs::create_dir_all(inbox_dir);
                    if mmcs_cfg_cache.is_none()
                        && let Ok((headers, _)) = device_identity(&self.runtime_dir)
                    {
                        mmcs_cfg_cache = Some(build_mmcs_config(&headers));
                    }
                    if let Some(ref mmcs_cfg) = mmcs_cfg_cache {
                        let safe_guid = sanitize_filename(&msg.id);
                        for att in &msg.attachments {
                            if let Ok(bytes) = messenger.download_attachment(att, mmcs_cfg) {
                                let safe_base = sanitize_filename(&att.name);
                                let out_name = format!("{safe_guid}-{safe_base}");
                                let out_path = inbox_dir.join(&out_name);
                                if write_atomic_0600(&out_path, &bytes).is_ok() {
                                    attachments.push(InboundAttachment {
                                        path: out_path,
                                        filename: safe_base,
                                        mime: att
                                            .mime_type
                                            .clone()
                                            .unwrap_or_else(|| "application/octet-stream".into()),
                                    });
                                }
                            }
                        }
                    }
                }

                inbound.push(InboundMsg {
                    guid: msg.id.clone(),
                    sender: norm_sender,
                    chat_id,
                    is_group,
                    group_title: msg.group_name.clone(),
                    text: msg.text.clone(),
                    attachments,
                    from_self,
                });
            }
        }

        if let Some(st) = store.as_mut() {
            let _ = st.snapshot_messenger(messenger);
            let _ = st.save();
        }

        Ok(inbound)
    }

    fn send_text(&self, recipient: &str, text: &str) -> Result<SendReceipt, String> {
        let norm_recipient = normalize_handle(recipient)?;
        let mut inner = self.lock_inner();
        let Inner {
            messenger,
            store,
            ids_cert,
            ids_key,
            self_handle,
            ..
        } = &mut *inner;

        let messenger = messenger
            .as_mut()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_cert = ids_cert
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_key = ids_key
            .as_ref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let self_handle = self_handle
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;

        let participants =
            canonical_participants(std::slice::from_ref(&norm_recipient), self_handle);
        let group_id = store
            .as_mut()
            .map(|st| st.get_or_create_group_id(&participants));

        let mut msg = IMMessage::new_text(text, participants, self_handle.to_owned());
        if let Some(gid) = group_id {
            msg.group_id = gid;
        }

        let signer = IdSigningKey::Rsa {
            key: ids_key,
            cert_der: ids_cert,
        };
        let uris = vec![norm_recipient];
        let guid = messenger
            .send_with_5032_retry(&msg, &uris, &signer, Duration::from_secs(5))
            .map_err(|e| e.to_string())?;

        if let Some(st) = store.as_mut() {
            let _ = st.snapshot_messenger(messenger);
            let _ = st.save();
        }

        Ok(SendReceipt { guid })
    }

    fn send_file(
        &self,
        recipient: &str,
        path: &Path,
        filename: &str,
        mime: &str,
        caption: Option<&str>,
    ) -> Result<SendReceipt, String> {
        let norm_recipient = normalize_handle(recipient)?;
        let data =
            fs::read(path).map_err(|e| format!("read attachment {}: {e}", path.display()))?;
        let (headers, _) = device_identity(&self.runtime_dir)?;
        let mmcs_cfg = build_mmcs_config(&headers);
        let (uti, effective_mime) = guess_uti_and_mime(path, mime);

        let mut inner = self.lock_inner();
        let Inner {
            messenger,
            store,
            ids_cert,
            ids_key,
            self_handle,
            ..
        } = &mut *inner;

        let messenger = messenger
            .as_mut()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_cert = ids_cert
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_key = ids_key
            .as_ref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let self_handle = self_handle
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;

        let participants =
            canonical_participants(std::slice::from_ref(&norm_recipient), self_handle);
        let group_id = store
            .as_mut()
            .map(|st| st.get_or_create_group_id(&participants))
            .unwrap_or_default();

        let mut uris = vec![norm_recipient];
        if !uris.iter().any(|u| u == self_handle) {
            uris.push(self_handle.to_owned());
        }

        let signer = IdSigningKey::Rsa {
            key: ids_key,
            cert_der: ids_cert,
        };
        let targets = messenger
            .query_devices(&uris, &signer)
            .map_err(|e| e.to_string())?;
        let (guid, _att) = messenger
            .send_attachment_with_meta(
                &group_id,
                filename,
                &data,
                uti,
                effective_mime,
                caption,
                &targets,
                &mmcs_cfg,
            )
            .map_err(|e| e.to_string())?;

        if let Some(st) = store.as_mut() {
            let _ = st.snapshot_messenger(messenger);
            let _ = st.save();
        }

        Ok(SendReceipt { guid })
    }

    fn send_typing(&self, recipient: &str, typing: bool) -> Result<(), String> {
        let norm_recipient = normalize_handle(recipient)?;
        let mut inner = self.lock_inner();
        let Inner {
            messenger,
            store,
            ids_cert,
            ids_key,
            self_handle,
            ..
        } = &mut *inner;

        let messenger = messenger
            .as_mut()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_cert = ids_cert
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let ids_key = ids_key
            .as_ref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;
        let self_handle = self_handle
            .as_deref()
            .ok_or_else(|| strings::ERR_NOT_CONNECTED.to_owned())?;

        let signer = IdSigningKey::Rsa {
            key: ids_key,
            cert_der: ids_cert,
        };
        let targets = messenger
            .query_devices(std::slice::from_ref(&norm_recipient), &signer)
            .map_err(|e| e.to_string())?;
        let payload = TypingPayload {
            is_typing: typing,
            participants: vec![norm_recipient, self_handle.to_owned()],
            group_id: None,
            guid: None,
        };
        messenger
            .send_typing(&payload, &targets)
            .map_err(|e| e.to_string())?;

        if let Some(st) = store.as_mut() {
            let _ = st.snapshot_messenger(messenger);
            let _ = st.save();
        }
        Ok(())
    }

    fn sign_out(&self) -> Result<(), String> {
        let mut inner = self.lock_inner();
        *inner = Inner::default();
        if self.runtime_dir.exists() {
            fs::remove_dir_all(&self.runtime_dir)
                .map_err(|e| format!("remove runtime dir {}: {e}", self.runtime_dir.display()))?;
        }
        Ok(())
    }
}

struct CourierBundle {
    messenger: Messenger,
    ids_cert: Vec<u8>,
    ids_key: RsaPrivateKey,
}

fn open_courier_bundle(dir: &Path, handle: &str) -> Result<CourierBundle, String> {
    let push_path = dir.join("push_identity.json");
    let push = PushIdentity::load_json(&push_path)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "missing push_identity.json".to_owned())?;
    let prev_tok = if push.token.is_empty() {
        None
    } else {
        Some(push.token.clone())
    };

    let ids_cert =
        fs::read(dir.join("ids_cert.der")).map_err(|e| format!("read ids_cert.der: {e}"))?;
    let ids_key_bytes =
        fs::read(dir.join("ids_key.der")).map_err(|e| format!("read ids_key.der: {e}"))?;
    let ids_key = RsaPrivateKey::from_pkcs1_der(&ids_key_bytes).map_err(|e| e.to_string())?;

    let ec_bytes = fs::read(dir.join("msg_ec.der")).map_err(|e| format!("read msg_ec.der: {e}"))?;
    let rsa_bytes =
        fs::read(dir.join("msg_rsa.der")).map_err(|e| format!("read msg_rsa.der: {e}"))?;
    let msg_id = IdsMessageIdentity::from_der(&ec_bytes, &rsa_bytes).map_err(|e| e.to_string())?;

    let mut lifecycle = CourierLifecycle::new(push.cert_der.clone(), push.key.clone(), prev_tok);
    lifecycle.set_topics(&[TOPIC_MADRID.into(), TOPIC_PRIVATE_IDS.into()]);
    let courier = lifecycle.connect().map_err(|e| e.to_string())?;

    if let Some(tok) = lifecycle.token()
        && tok != push.token.as_slice()
    {
        let updated = PushIdentity {
            key: push.key,
            cert_der: push.cert_der,
            token: tok.to_vec(),
        };
        let _ = updated.save_json(&push_path);
    }

    let mut messenger =
        Messenger::new(courier, msg_id, handle.to_owned()).map_err(|e| e.to_string())?;
    if let Some(ngm) =
        NgmIdentity::load_json(&dir.join("ngm_identity.json")).map_err(|e| e.to_string())?
    {
        messenger.set_ngm(ngm);
    }

    Ok(CourierBundle {
        messenger,
        ids_cert,
        ids_key,
    })
}

fn verify_self_published(
    dir: &Path,
    handle: &str,
    expected_token: &[u8],
) -> Result<(usize, bool, bool), String> {
    let mut bundle = open_courier_bundle(dir, handle)?;
    let signer = IdSigningKey::Rsa {
        key: &bundle.ids_key,
        cert_der: &bundle.ids_cert,
    };
    let targets = bundle
        .messenger
        .query_devices(&[handle.to_owned()], &signer)
        .map_err(|e| e.to_string())?;
    let Some(self_target) = targets.iter().find(|t| t.push_token == expected_token) else {
        return Err(format!(
            "routing verification failed: Apple returned {} device(s) for {handle}, none matching this client's push token",
            targets.len()
        ));
    };
    Ok((
        targets.len(),
        self_target.ngm.is_some(),
        self_target.tetra.is_some(),
    ))
}

fn load_client_from_dir(dir: &Path) -> Result<Client, String> {
    let mut client = Client::new();
    let path = dir.join("client.json");
    if client.load_state(&path).map_err(|e| e.to_string())? {
        return Ok(client);
    }
    Err("no Apple ID session; sign in first".into())
}

fn device_identity(dir: &Path) -> Result<(DeviceHeaders, String), String> {
    let path = dir.join("device.json");
    if path.is_file() {
        let raw = fs::read_to_string(&path).map_err(|e| format!("read device.json: {e}"))?;
        let val: Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse device.json: {e}"))?;
        let field = |k: &str| {
            val.get(k)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("device.json missing {k}"))
        };
        Ok((
            DeviceHeaders {
                unique_device_id: field("unique_device_id")?,
                server_friendly_description: field("server_friendly_description")?,
                local_user_uuid: field("local_user_uuid")?,
            },
            field("adi_identifier")?,
        ))
    } else {
        let dh = DeviceHeaders::generate();
        let adi_identifier = hex_encode(&random_bytes_8()?);
        let bytes = serde_json::to_vec_pretty(&json!({
            "unique_device_id": dh.unique_device_id,
            "server_friendly_description": dh.server_friendly_description,
            "local_user_uuid": dh.local_user_uuid,
            "adi_identifier": adi_identifier,
        }))
        .map_err(|e| format!("serialize device.json: {e}"))?;
        write_atomic_0600(&path, &bytes)?;
        Ok((dh, adi_identifier))
    }
}

fn ensure_provisioned_anisette(
    dir: &Path,
) -> Result<(DeviceHeaders, Box<dyn AnisetteProvider>), String> {
    let (headers, adi_identifier) = device_identity(dir)?;
    if let Ok(mac) = MacAnisetteProvider::from_env() {
        return Ok((headers, Box::new(mac)));
    }

    let dh_json: Value = fs::read_to_string(dir.join("device.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    let config = AnisetteConfig {
        adi_identifier,
        ds_id: -2,
        routing_info: std::env::var("IMSG_RINFO")
            .unwrap_or_else(|_| dh_json["rinfo"].as_str().unwrap_or("").to_owned()),
        local_user_uuid: headers.local_user_uuid.clone(),
        device_id: headers.unique_device_id.clone(),
        serial_number: String::new(),
        timezone: "UTC".into(),
        locale: "en_US".into(),
        client_info: headers.server_friendly_description.clone(),
    };

    let state_path = dir.join("direct-state.json");
    if let Some(provider) =
        DirectAnisette::load_state(&state_path, config.clone()).map_err(|e| e.to_string())?
    {
        return Ok((headers, Box::new(provider)));
    }

    let provisioned = provision_direct(-2, &headers).map_err(|e| e.to_string())?;
    let provider = DirectAnisette::new(config, provisioned);
    provider
        .save_state(&state_path)
        .map_err(|e| e.to_string())?;
    Ok((headers, Box::new(provider)))
}

fn build_baa_signer(
    baa_cmd: Option<&str>,
    baa_url: Option<&str>,
) -> Result<Option<Box<dyn BaaSigner>>, String> {
    let cmd = baa_cmd.map(str::trim).filter(|s| !s.is_empty());
    let url = baa_url.map(str::trim).filter(|s| !s.is_empty());
    match (cmd, url) {
        (Some(_), Some(_)) => Err("configure either BAA signer command or URL, not both".into()),
        (Some(c), None) => {
            let signer = RemoteBaaSigner::from_command_line(c).map_err(|e| e.to_string())?;
            Ok(Some(Box::new(signer)))
        }
        (None, Some(u)) => Ok(Some(Box::new(RemoteBaaSigner::http(u, None)))),
        (None, None) => Ok(None),
    }
}

fn build_mmcs_config(headers: &DeviceHeaders) -> MmcsConfig {
    let ua = device_ua();
    MmcsConfig {
        mme_client_info: headers.server_friendly_description.clone(),
        user_agent: format!("IMTransferAgent/1000 {ua}"),
        mini_ua: ua,
        allow_insecure_http: false,
    }
}

fn canonical_participants(recipients: &[String], self_handle: &str) -> Vec<String> {
    let mut parts: Vec<String> = recipients.to_vec();
    parts.sort();
    parts.dedup();
    parts.retain(|p| p != self_handle);
    parts.push(self_handle.to_owned());
    parts
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "attachment.bin".into()
    } else {
        cleaned
    }
}

fn guess_uti_and_mime<'a>(
    path: &Path,
    mime_override: &'a str,
) -> (Option<&'static str>, Option<&'a str>) {
    let (uti, default_mime) = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => (Some("public.png"), "image/png"),
        Some("jpg" | "jpeg") => (Some("public.jpeg"), "image/jpeg"),
        Some("heic" | "heif") => (Some("public.heic"), "image/heic"),
        Some("gif") => (Some("com.compuserve.gif"), "image/gif"),
        Some("pdf") => (Some("com.adobe.pdf"), "application/pdf"),
        Some("caf") => (Some("com.apple.coreaudio-format"), "audio/x-caf"),
        Some("txt") => (Some("public.plain-text"), "text/plain"),
        _ => (Some("public.data"), "application/octet-stream"),
    };
    let effective = if mime_override.trim().is_empty() {
        default_mime
    } else {
        mime_override
    };
    (uti, Some(effective))
}

pub(crate) fn is_apple_blocked(msg: &str) -> bool {
    msg.contains("6005") || msg.contains("6009")
}

fn format_register_status_err(level: &str, status: i64) -> String {
    if status == 6005 || status == 6009 {
        strings::APPLE_BLOCKED_HINT.to_owned()
    } else {
        format!("id-register {level} status {status}")
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn days_until(not_after_unix: u64, now_unix: u64) -> i64 {
    (not_after_unix as i64 - now_unix as i64) / 86_400
}

fn random_bytes_8() -> Result<[u8; 8], String> {
    let mut buf = [0u8; 8];
    use std::io::Read;
    let mut f = fs::File::open("/dev/urandom").map_err(|e| format!("open /dev/urandom: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("read /dev/urandom: {e}"))?;
    Ok(buf)
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut vals: Vec<u8> = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        vals.push(b);
    }
    if !vals.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((vals.len() / 4) * 3);
    for chunk in vals.as_chunks::<4>().0 {
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = b64_val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = b64_val(chunk[3])?;
                out.push((c << 6) | d);
            }
        } else if chunk[3] != b'=' {
            return Err("invalid base64 padding".into());
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("invalid base64 byte: 0x{b:02x}")),
    }
}
