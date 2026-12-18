//! Public and private keys: SPKI, PKCS#1, SEC1, DSA, PKCS#8 (plain and encrypted), OpenSSH and RFC 4716 SSH keys.
//!
//! Private material is redacted here, at the format layer: a summary names the algorithm, size, encryption and the
//! public half (fingerprint + public PEM), and never contains a private scalar, prime or seed.

use crate::util::{self, CONTEXT, T_BITSTR, T_INT, T_OCTETS, T_OID, T_SEQ, Tlv, UNIVERSAL};
use base64::Engine;
use serde_json::{Value, json};

pub const REDACTED: &str = "redacted: private key material is never shown";

/// A described key plus its public half as SPKI DER (when it can be derived without key arithmetic).
pub struct Key {
    pub summary: Value,
    pub spki: Option<Vec<u8>>,
}

fn curve_bits(curve_oid: &str) -> Option<usize> {
    Some(match curve_oid {
        "1.2.840.10045.3.1.7" | "1.3.132.0.10" | "1.3.36.3.3.2.8.1.1.7" => 256,
        "1.3.132.0.34" | "1.3.36.3.3.2.8.1.1.11" => 384,
        "1.3.132.0.35" => 521,
        "1.3.36.3.3.2.8.1.1.13" => 512,
        _ => return None,
    })
}

/// Summary of a SubjectPublicKeyInfo (DER).
pub fn spki(raw: &[u8]) -> Value {
    let Ok((t, _)) = Tlv::parse(raw) else {
        return json!({"error": "malformed SubjectPublicKeyInfo"});
    };
    let (Some(alg), Some(bits)) = (t.child(0), t.child(1)) else {
        return json!({"error": "malformed SubjectPublicKeyInfo"});
    };
    let Some(oid) = alg.child(0).filter(|o| o.is(UNIVERSAL, T_OID)) else {
        return json!({"error": "malformed AlgorithmIdentifier"});
    };
    let dotted = util::oid_str(oid.content);
    let key = bits.content.get(1..).unwrap_or_default();
    let mut v = json!({"algorithm": util::oid_name(oid.content)});
    match dotted.as_str() {
        "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.10" => {
            if let Ok((rsa, _)) = Tlv::parse(key)
                && let (Some(n), Some(e)) = (rsa.child(0), rsa.child(1))
            {
                v["bits"] = util::int_bits(n.content).into();
                if let Some(e) = util::int_u64(e.content) {
                    v["exponent"] = e.into();
                }
            }
        }
        "1.2.840.10045.2.1" => {
            if let Some(c) = alg.child(1).filter(|p| p.is(UNIVERSAL, T_OID)) {
                let cd = util::oid_str(c.content);
                v["curve"] = util::oid_name(c.content).into();
                v["bits"] = curve_bits(&cd)
                    .unwrap_or(key.len().saturating_sub(1) / 2 * 8)
                    .into();
            }
        }
        "1.2.840.10040.4.1" => {
            if let Some(p) = alg.child(1).and_then(|params| params.child(0)) {
                v["bits"] = util::int_bits(p.content).into();
            }
        }
        "1.3.101.110" => v["bits"] = 255.into(),
        "1.3.101.111" => v["bits"] = 448.into(),
        "1.3.101.112" => v["bits"] = 256.into(),
        "1.3.101.113" => v["bits"] = 456.into(),
        _ => {}
    }
    let fp = util::sha256(raw);
    v["spki_sha256"] = util::colon_hex(&fp).into();
    v["pin_sha256"] = base64::engine::general_purpose::STANDARD.encode(&fp).into();
    v
}

fn with_public(mut summary: Value, spki_der: Option<Vec<u8>>) -> Key {
    if let Some(s) = &spki_der {
        summary["public_key"] = spki(s);
        summary["public_key_pem"] = crate::pem::encode("PUBLIC KEY", s).into();
    } else if summary.get("private").and_then(Value::as_bool) == Some(true)
        && summary.get("encrypted").is_none()
    {
        summary["public_key"] = "not stored in this encoding".into();
    }
    Key {
        summary,
        spki: spki_der,
    }
}

fn spki_der(alg_oid: &[u8], params: Option<&[u8]>, key_bits: &[u8]) -> Vec<u8> {
    let mut alg = util::der(0x06, alg_oid);
    match params {
        Some(p) => alg.extend_from_slice(p),
        None => alg.extend_from_slice(&[0x05, 0x00]),
    }
    let mut bs = vec![0u8];
    bs.extend_from_slice(key_bits);
    let mut body = util::der(0x30, &alg);
    body.extend(util::der(0x03, &bs));
    util::der(0x30, &body)
}

const RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const EC_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const DSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x01];

/// PKCS#1 RSAPrivateKey.
pub fn rsa_private(t: &Tlv<'_>, format: &str) -> Key {
    let ints: Vec<_> = t.children().collect();
    let mut s = json!({"kind": "private key", "format": format, "private": true, "algorithm": "rsaEncryption", "private_material": REDACTED});
    let (Some(n), Some(e)) = (ints.get(1), ints.get(2)) else {
        s["error"] = "malformed RSAPrivateKey".into();
        return Key {
            summary: s,
            spki: None,
        };
    };
    s["bits"] = util::int_bits(n.content).into();
    if let Some(x) = util::int_u64(e.content) {
        s["exponent"] = x.into();
    }
    if ints.len() > 9 {
        s["multi_prime"] = true.into();
    }
    let mut pk = n.raw.to_vec();
    pk.extend_from_slice(e.raw);
    let spki = spki_der(RSA_OID, None, &util::der(0x30, &pk));
    with_public(s, Some(spki))
}

/// SEC1 ECPrivateKey; `curve` comes from PKCS#8 parameters when the inner key omits them.
pub fn ec_private(t: &Tlv<'_>, format: &str, outer_curve: Option<&[u8]>) -> Key {
    let mut s = json!({"kind": "private key", "format": format, "private": true, "algorithm": "ecPublicKey", "private_material": REDACTED});
    let mut curve: Option<Vec<u8>> = outer_curve.map(<[u8]>::to_vec);
    let mut pubkey: Option<&[u8]> = None;
    for c in t.children() {
        if c.class == CONTEXT && c.tag == 0 {
            if let Some(o) = c.child(0).filter(|o| o.is(UNIVERSAL, T_OID)) {
                curve = Some(o.raw.to_vec());
            }
        } else if c.class == CONTEXT
            && c.tag == 1
            && let Some(b) = c.child(0).filter(|b| b.is(UNIVERSAL, T_BITSTR))
        {
            pubkey = b.content.get(1..);
        }
    }
    if let Some(cv) = &curve
        && let Ok((o, _)) = Tlv::parse(cv)
    {
        s["curve"] = util::oid_name(o.content).into();
        if let Some(b) = curve_bits(&util::oid_str(o.content)) {
            s["bits"] = b.into();
        }
    }
    let spki = match (&curve, pubkey) {
        (Some(c), Some(p)) => Some(spki_der(EC_OID, Some(c), p)),
        _ => None,
    };
    with_public(s, spki)
}

/// OpenSSL "DSA PRIVATE KEY": SEQ { 0, p, q, g, y, x }.
pub fn dsa_private(t: &Tlv<'_>) -> Key {
    let ints: Vec<_> = t.children().collect();
    let mut s = json!({"kind": "private key", "format": "OpenSSL DSA", "private": true, "algorithm": "dsa", "private_material": REDACTED});
    if ints.len() < 6 {
        s["error"] = "malformed DSA private key".into();
        return Key {
            summary: s,
            spki: None,
        };
    }
    s["bits"] = util::int_bits(ints[1].content).into();
    let mut params = Vec::new();
    for i in &ints[1..4] {
        params.extend_from_slice(i.raw);
    }
    let spki = spki_der(DSA_OID, Some(&util::der(0x30, &params)), ints[4].raw);
    with_public(s, Some(spki))
}

/// PKCS#8 PrivateKeyInfo / OneAsymmetricKey.
pub fn pkcs8(t: &Tlv<'_>) -> Key {
    let kids: Vec<_> = t.children().collect();
    let mut s = json!({"kind": "private key", "format": "PKCS#8", "private": true, "private_material": REDACTED});
    let (Some(alg), Some(pk)) = (kids.get(1), kids.get(2)) else {
        s["error"] = "malformed PrivateKeyInfo".into();
        return Key {
            summary: s,
            spki: None,
        };
    };
    let Some(oid) = alg.child(0).filter(|o| o.is(UNIVERSAL, T_OID)) else {
        s["error"] = "malformed AlgorithmIdentifier".into();
        return Key {
            summary: s,
            spki: None,
        };
    };
    let inner = pk.octets();
    let pubkey = kids
        .iter()
        .find(|c| c.class == CONTEXT && c.tag == 1)
        .map(|c| {
            // [1] IMPLICIT BIT STRING: content = unused-bits byte + key
            c.content.get(1..).unwrap_or_default().to_vec()
        });
    match util::oid_str(oid.content).as_str() {
        "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.10" => match Tlv::parse(&inner) {
            Ok((r, _)) => {
                let mut k = rsa_private(&r, "PKCS#8");
                k.summary["algorithm"] = util::oid_name(oid.content).into();
                k
            }
            Err(e) => {
                s["error"] = format!("inner RSA key: {e}").into();
                Key {
                    summary: s,
                    spki: None,
                }
            }
        },
        "1.2.840.10045.2.1" => match Tlv::parse(&inner) {
            Ok((r, _)) => ec_private(&r, "PKCS#8", alg.child(1).map(|c| c.raw)),
            Err(e) => {
                s["error"] = format!("inner EC key: {e}").into();
                Key {
                    summary: s,
                    spki: None,
                }
            }
        },
        "1.2.840.10040.4.1" => {
            s["algorithm"] = "dsa".into();
            if let Some(p) = alg.child(1).and_then(|params| params.child(0)) {
                s["bits"] = util::int_bits(p.content).into();
            }
            with_public(s, None)
        }
        d @ ("1.3.101.110" | "1.3.101.111" | "1.3.101.112" | "1.3.101.113") => {
            s["algorithm"] = util::oid_name(oid.content).into();
            s["bits"] = match d {
                "1.3.101.110" => 255,
                "1.3.101.111" => 448,
                "1.3.101.112" => 256,
                _ => 456,
            }
            .into();
            let spki = pubkey.map(|p| {
                let alg = util::der(0x30, oid.raw);
                let mut bs = vec![0u8];
                bs.extend_from_slice(&p);
                let mut body = alg;
                body.extend(util::der(0x03, &bs));
                util::der(0x30, &body)
            });
            with_public(s, spki)
        }
        _ => {
            s["algorithm"] = util::oid_name(oid.content).into();
            with_public(s, None)
        }
    }
}

/// Encryption parameters of an EncryptedPrivateKeyInfo / PKCS#12 shrouded bag / PBES2 AlgorithmIdentifier.
pub fn pbe_params(alg: &Tlv<'_>) -> Value {
    let mut v = util::alg_id(alg);
    let Some(oid) = alg.child(0) else { return v };
    let params = alg.child(1);
    match util::oid_str(oid.content).as_str() {
        "1.2.840.113549.1.5.13" => {
            let (kdf, enc) = match params {
                Some(p) => (p.child(0), p.child(1)),
                None => (None, None),
            };
            if let Some(kdf) = kdf {
                v["kdf"] = util::alg_id(&kdf);
                if let Some(kp) = kdf.child(1) {
                    for c in kp.children() {
                        if c.is(UNIVERSAL, T_INT) && v["kdf"].get("iterations").is_none() {
                            v["kdf"]["iterations"] = util::int_u64(c.content).into();
                        } else if c.is(UNIVERSAL, T_SEQ) {
                            v["kdf"]["prf"] = util::alg_id(&c)["name"].clone();
                        }
                    }
                    if v["kdf"].get("prf").is_none()
                        && util::oid_str(kdf.child(0).map(|o| o.content).unwrap_or_default())
                            == "1.2.840.113549.1.5.12"
                    {
                        v["kdf"]["prf"] = "hmacWithSHA1".into();
                    }
                }
            }
            if let Some(enc) = enc {
                v["cipher"] = util::alg_id(&enc)["name"].clone();
            }
        }
        _ => {
            if let Some(p) = params
                && let Some(it) = p.child(1).filter(|i| i.is(UNIVERSAL, T_INT))
            {
                v["iterations"] = util::int_u64(it.content).into();
            }
        }
    }
    v
}

/// EncryptedPrivateKeyInfo: only the scheme is visible without the password.
pub fn encrypted_pkcs8(t: &Tlv<'_>) -> Key {
    let mut s = json!({"kind": "private key", "format": "PKCS#8 (encrypted)", "private": true, "encrypted": true,
        "private_material": REDACTED, "note": "Encrypted: algorithm, size and public key are inside the encrypted blob."});
    if let Some(alg) = t.child(0) {
        s["encryption"] = pbe_params(&alg);
    }
    Key {
        summary: s,
        spki: None,
    }
}

/// Which key structure a DER SEQUENCE is, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerKey {
    Pkcs8,
    EncPkcs8,
    Pkcs1,
    Pkcs1Public,
    Sec1,
    Dsa,
    Spki,
}

/// Classify a key structure from its children (works on a lenient, truncated parse).
pub fn classify(t: &Tlv<'_>) -> Option<DerKey> {
    if !t.is_seq() {
        return None;
    }
    let k: Vec<_> = t.children_lenient().take(10).collect();
    let c0 = k.first()?;
    let c1 = k.get(1)?;
    let is_int = |x: &Tlv<'_>| x.is(UNIVERSAL, T_INT);
    let alg_like = |x: &Tlv<'_>| {
        x.is_seq()
            && x.children_lenient()
                .next()
                .is_some_and(|o| o.is(UNIVERSAL, T_OID))
    };
    if is_int(c0) {
        let v = util::int_u64(c0.content);
        if alg_like(c1)
            && k.get(2).is_some_and(|o| o.is(UNIVERSAL, T_OCTETS))
            && matches!(v, Some(0 | 1))
        {
            return Some(DerKey::Pkcs8);
        }
        if v == Some(1) && c1.is(UNIVERSAL, T_OCTETS) {
            return Some(DerKey::Sec1);
        }
        if v == Some(0) && k.iter().all(is_int) {
            return match k.len() {
                9 | 10 => Some(DerKey::Pkcs1),
                6 => Some(DerKey::Dsa),
                _ => None,
            };
        }
        if k.len() == 2 && is_int(c1) && util::int_bits(c0.content) >= 512 {
            return Some(DerKey::Pkcs1Public);
        }
        return None;
    }
    if alg_like(c0) && k.len() == 2 {
        if c1.is(UNIVERSAL, T_BITSTR) {
            return Some(DerKey::Spki);
        }
        if c1.is(UNIVERSAL, T_OCTETS) {
            return Some(DerKey::EncPkcs8);
        }
    }
    None
}

/// Describe a DER key of a known kind.
pub fn describe(kind: DerKey, t: &Tlv<'_>) -> Key {
    match kind {
        DerKey::Pkcs8 => pkcs8(t),
        DerKey::EncPkcs8 => encrypted_pkcs8(t),
        DerKey::Pkcs1 => rsa_private(t, "PKCS#1"),
        DerKey::Sec1 => ec_private(t, "SEC1", None),
        DerKey::Dsa => dsa_private(t),
        DerKey::Spki => {
            let mut s = spki(t.raw);
            s["kind"] = "public key".into();
            s["format"] = "SubjectPublicKeyInfo".into();
            s["private"] = false.into();
            Key {
                summary: s,
                spki: Some(t.raw.to_vec()),
            }
        }
        DerKey::Pkcs1Public => {
            let spki = spki_der(RSA_OID, None, t.raw);
            let mut s = spki_summary_as("PKCS#1 RSAPublicKey", &spki);
            s["private"] = false.into();
            Key {
                summary: s,
                spki: Some(spki),
            }
        }
    }
}

fn spki_summary_as(format: &str, spki_der: &[u8]) -> Value {
    let mut s = spki(spki_der);
    s["kind"] = "public key".into();
    s["format"] = format.into();
    s
}

/// A legacy OpenSSL-encrypted PEM key (Proc-Type: 4,ENCRYPTED).
pub fn legacy_encrypted(label: &str, headers: &[(String, String)]) -> Value {
    let cipher = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("DEK-Info"))
        .map(|(_, v)| v.split(',').next().unwrap_or("").to_string());
    json!({"kind": "private key", "format": format!("{label} (legacy OpenSSL encryption)"), "private": true, "encrypted": true,
        "encryption": {"cipher": cipher, "kdf": "EVP_BytesToKey (MD5)"}, "private_material": REDACTED})
}

// ------------------------------------------------------------------ SSH

struct Wire<'a>(&'a [u8]);

impl<'a> Wire<'a> {
    fn u32(&mut self) -> Option<u32> {
        let b = self.0.get(..4)?;
        self.0 = &self.0[4..];
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn string(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        let s = self.0.get(..n)?;
        self.0 = &self.0[n..];
        Some(s)
    }
}

/// `SHA256:<base64>` as `ssh-keygen -l` prints it.
pub fn ssh_fingerprint(blob: &[u8]) -> String {
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(util::sha256(blob))
    )
}

/// Describe an SSH public key blob (RFC 4253 wire format).
pub fn ssh_blob(blob: &[u8]) -> Value {
    let mut w = Wire(blob);
    let Some(ty) = w.string() else {
        return json!({"error": "malformed SSH key blob"});
    };
    let ty = String::from_utf8_lossy(ty).into_owned();
    let mut v = json!({"algorithm": ty, "fingerprint": ssh_fingerprint(blob)});
    let base = ty.trim_end_matches("-cert-v01@openssh.com");
    if base != ty {
        v["certificate"] = true.into();
        let _nonce = w.string();
    }
    match base {
        "ssh-rsa" => {
            let _e = w.string();
            if let Some(n) = w.string() {
                v["bits"] = util::int_bits(n).into();
            }
        }
        "ssh-dss" => {
            if let Some(p) = w.string() {
                v["bits"] = util::int_bits(p).into();
            }
        }
        "ssh-ed25519" | "sk-ssh-ed25519@openssh.com" => v["bits"] = 256.into(),
        "ssh-ed448" => v["bits"] = 456.into(),
        t if t.starts_with("ecdsa-sha2-") || t.starts_with("sk-ecdsa-sha2-") => {
            if let Some(c) = w.string() {
                let c = String::from_utf8_lossy(c).into_owned();
                v["bits"] = match c.as_str() {
                    "nistp256" => 256,
                    "nistp384" => 384,
                    "nistp521" => 521,
                    _ => 0,
                }
                .into();
                v["curve"] = c.into();
            }
        }
        _ => {}
    }
    if base.starts_with("sk-") {
        v["security_key"] = true.into();
    }
    v
}

const SSH_TYPES: &[&str] = &[
    "ssh-rsa",
    "ssh-dss",
    "ssh-ed25519",
    "ssh-ed448",
    "ecdsa-sha2-",
    "sk-ssh-ed25519",
    "sk-ecdsa-sha2-",
];

/// Whether `token` names an SSH public key type.
pub fn is_ssh_type(token: &str) -> bool {
    SSH_TYPES.iter().any(|p| token.starts_with(p))
}

/// OpenSSH public key lines (`id_*.pub`, `authorized_keys`, `known_hosts`): one entry per key.
pub fn ssh_public_lines(text: &str, max: usize) -> Vec<Value> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if out.len() >= max {
            break;
        }
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let toks: Vec<&str> = line.split_whitespace().collect();
        let Some(i) = toks.iter().position(|t| is_ssh_type(t)) else {
            continue;
        };
        let Some(b64) = toks.get(i + 1) else { continue };
        let Ok(blob) = base64::engine::general_purpose::STANDARD.decode(b64) else {
            continue;
        };
        let mut v = ssh_blob(&blob);
        v["kind"] = "public key".into();
        v["format"] = "OpenSSH public key".into();
        v["private"] = false.into();
        v["line"] = (n + 1).into();
        let comment = toks[i + 2..].join(" ");
        if !comment.is_empty() {
            v["comment"] = comment.into();
        }
        if i > 0 {
            v["prefix"] = toks[..i].join(" ").into();
        }
        out.push(v);
    }
    out
}

/// RFC 4716 "---- BEGIN SSH2 PUBLIC KEY ----" blocks.
pub fn ssh2_public(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    while let Some(l) = lines.next() {
        if l.trim() != "---- BEGIN SSH2 PUBLIC KEY ----" {
            continue;
        }
        let mut body = String::new();
        let mut comment = None;
        let mut cont = false;
        for l in lines.by_ref() {
            let l = l.trim();
            if l == "---- END SSH2 PUBLIC KEY ----" {
                break;
            }
            if cont {
                cont = l.ends_with('\\');
                continue;
            }
            if let Some((k, v)) = l.split_once(':') {
                if k.eq_ignore_ascii_case("Comment") {
                    comment = Some(v.trim().trim_matches('"').to_string());
                }
                cont = l.ends_with('\\');
                continue;
            }
            body.push_str(l);
        }
        if let Ok(blob) = base64::engine::general_purpose::STANDARD.decode(body) {
            let mut v = ssh_blob(&blob);
            v["kind"] = "public key".into();
            v["format"] = "SSH2 public key (RFC 4716)".into();
            v["private"] = false.into();
            if let Some(c) = comment {
                v["comment"] = c.into();
            }
            out.push(v);
        }
    }
    out
}

/// "OPENSSH PRIVATE KEY": cipher, KDF and the public keys from the unencrypted header. The private section is
/// never parsed.
pub fn openssh_private(der: &[u8]) -> Value {
    let mut s = json!({"kind": "private key", "format": "OpenSSH private key", "private": true, "private_material": REDACTED});
    let Some(rest) = der.strip_prefix(b"openssh-key-v1\0") else {
        s["error"] = "missing openssh-key-v1 magic".into();
        return s;
    };
    let mut w = Wire(rest);
    let cipher = w
        .string()
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .unwrap_or_default();
    let kdf = w
        .string()
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .unwrap_or_default();
    let kdf_opts = w.string().unwrap_or_default();
    s["encrypted"] = (cipher != "none").into();
    if cipher != "none" {
        let mut enc = json!({"cipher": cipher, "kdf": kdf});
        let mut o = Wire(kdf_opts);
        if o.string().is_some()
            && let Some(r) = o.u32()
        {
            enc["rounds"] = r.into();
        }
        s["encryption"] = enc;
    }
    let n = w.u32().unwrap_or(0).min(64);
    let mut keys = Vec::new();
    for _ in 0..n {
        let Some(blob) = w.string() else { break };
        keys.push(ssh_blob(blob));
    }
    if keys.len() == 1 {
        let k = keys.remove(0);
        if let Value::Object(m) = k {
            for (key, val) in m {
                if key == "fingerprint" {
                    s["public_key_fingerprint"] = val;
                } else {
                    s[key] = val;
                }
            }
        }
    } else {
        s["public_keys"] = keys.into();
    }
    s
}
