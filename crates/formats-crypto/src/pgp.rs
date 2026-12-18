//! OpenPGP (RFC 4880 / RFC 9580) packets, binary or ASCII-armoured: keys (fingerprints, key ids, algorithms,
//! sizes, user ids, expiry), signatures, encrypted-message recipients. Nothing is decrypted, decompressed or
//! verified; secret key material is reported only as present/encrypted.

use crate::util;
use base64::Engine;
use serde_json::{Value, json};

/// Decode every ASCII-armoured block (`-----BEGIN PGP …-----`), returning (block type, binary) pairs.
pub fn dearmor(text: &str) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    while let Some(l) = lines.next() {
        let Some(kind) = l
            .trim()
            .strip_prefix("-----BEGIN PGP ")
            .and_then(|r| r.strip_suffix("-----"))
        else {
            continue;
        };
        let mut in_headers = true;
        let mut body = String::new();
        for l in lines.by_ref() {
            let l = l.trim();
            if l.starts_with("-----END PGP ") {
                break;
            }
            if in_headers {
                if l.is_empty() {
                    in_headers = false;
                    continue;
                }
                if l.contains(": ") {
                    continue;
                }
                in_headers = false;
            }
            if l.starts_with('=') && l.len() == 5 {
                continue; // CRC-24
            }
            body.push_str(l);
        }
        if kind == "SIGNED MESSAGE" {
            out.push((kind.to_string(), Vec::new()));
            continue;
        }
        if let Ok(b) = base64::engine::general_purpose::STANDARD.decode(body) {
            out.push((kind.to_string(), b));
        }
    }
    out
}

/// A packet header: (tag, body, rest).
fn packet(b: &[u8]) -> Option<(u8, Vec<u8>, &[u8], bool)> {
    let h = *b.first()?;
    if h & 0x80 == 0 {
        return None;
    }
    if h & 0x40 != 0 {
        let tag = h & 0x3f;
        let mut i = 1;
        let mut body = Vec::new();
        let mut partial = false;
        loop {
            let o1 = usize::from(*b.get(i)?);
            let (len, hl, more) = match o1 {
                0..=191 => (o1, 1, false),
                192..=223 => (
                    ((o1 - 192) << 8) + usize::from(*b.get(i + 1)?) + 192,
                    2,
                    false,
                ),
                255 => (
                    u32::from_be_bytes(b.get(i + 1..i + 5)?.try_into().ok()?) as usize,
                    5,
                    false,
                ),
                _ => (1usize << (o1 & 0x1f), 1, true),
            };
            i += hl;
            let end = i.checked_add(len)?;
            body.extend_from_slice(b.get(i..end)?);
            i = end;
            if !more {
                break;
            }
            partial = true;
        }
        Some((tag, body, &b[i..], partial))
    } else {
        let tag = (h >> 2) & 0x0f;
        let (len, hl): (usize, usize) = match h & 3 {
            0 => (usize::from(*b.get(1)?), 2),
            1 => (usize::from(u16::from_be_bytes([*b.get(1)?, *b.get(2)?])), 3),
            2 => (
                u32::from_be_bytes(b.get(1..5)?.try_into().ok()?) as usize,
                5,
            ),
            _ => (b.len() - 1, 1),
        };
        let end = hl.checked_add(len)?;
        Some((tag, b.get(hl..end)?.to_vec(), &b[end..], false))
    }
}

/// Plausible first packet of an OpenPGP binary (for sniffing).
pub fn sniff_binary(head: &[u8]) -> bool {
    let Some(&h) = head.first() else { return false };
    if h & 0x80 == 0 {
        return false;
    }
    let tag = if h & 0x40 != 0 {
        h & 0x3f
    } else {
        (h >> 2) & 0x0f
    };
    let hl = if h & 0x40 != 0 {
        match head.get(1) {
            Some(0..=191) => 2,
            Some(192..=223) => 3,
            Some(255) => 6,
            _ => return false,
        }
    } else {
        match h & 3 {
            0 => 2,
            1 => 3,
            2 => 5,
            _ => 1,
        }
    };
    let v = head.get(hl).copied().unwrap_or(0);
    match tag {
        5 | 6 => matches!(v, 3..=6) && head.get(hl + 5).is_some_and(|a| PK_ALGOS.contains(a)),
        2 => matches!(v, 3..=6),
        1 => matches!(v, 3 | 6),
        3 => matches!(v, 4..=6),
        4 => v == 3 || v == 6,
        8 => matches!(v, 0..=3),
        _ => false,
    }
}

const PK_ALGOS: &[u8] = &[1, 2, 3, 16, 17, 18, 19, 20, 22, 25, 26, 27, 28];

fn pk_algo(a: u8) -> &'static str {
    match a {
        1 => "RSA",
        2 => "RSA (encrypt only)",
        3 => "RSA (sign only)",
        16 => "Elgamal",
        17 => "DSA",
        18 => "ECDH",
        19 => "ECDSA",
        20 => "Elgamal (sign+encrypt, deprecated)",
        22 => "EdDSA (legacy)",
        25 => "X25519",
        26 => "X448",
        27 => "Ed25519",
        28 => "Ed448",
        _ => "unknown",
    }
}

fn hash_algo(a: u8) -> &'static str {
    match a {
        1 => "MD5",
        2 => "SHA1",
        3 => "RIPEMD160",
        8 => "SHA256",
        9 => "SHA384",
        10 => "SHA512",
        11 => "SHA224",
        12 => "SHA3-256",
        14 => "SHA3-512",
        _ => "unknown",
    }
}

fn sym_algo(a: u8) -> &'static str {
    match a {
        0 => "plaintext",
        2 => "TripleDES",
        3 => "CAST5",
        7 => "AES-128",
        8 => "AES-192",
        9 => "AES-256",
        10 => "Twofish",
        11 => "Camellia-128",
        12 => "Camellia-192",
        13 => "Camellia-256",
        _ => "unknown",
    }
}

fn curve(oid: &[u8]) -> String {
    match util::oid_str(oid).as_str() {
        "1.3.6.1.4.1.11591.15.1" => "Ed25519".into(),
        "1.3.101.112" => "Ed25519".into(),
        "1.3.6.1.4.1.3029.1.5.1" => "Curve25519".into(),
        "1.3.101.110" => "X25519".into(),
        "1.2.840.10045.3.1.7" => "NIST P-256".into(),
        "1.3.132.0.34" => "NIST P-384".into(),
        "1.3.132.0.35" => "NIST P-521".into(),
        "1.3.36.3.3.2.8.1.1.7" => "brainpoolP256r1".into(),
        "1.3.36.3.3.2.8.1.1.11" => "brainpoolP384r1".into(),
        "1.3.36.3.3.2.8.1.1.13" => "brainpoolP512r1".into(),
        "1.3.132.0.10" => "secp256k1".into(),
        other => other.into(),
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.0.get(..n)?;
        self.0 = &self.0[n..];
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    /// An MPI; returns its bit count.
    fn mpi(&mut self) -> Option<usize> {
        let b = self.take(2)?;
        let bits = usize::from(u16::from_be_bytes([b[0], b[1]]));
        self.take(bits.div_ceil(8))?;
        Some(bits)
    }
}

/// Public key fields; returns (summary, length of the public part within `body`).
fn public_key(body: &[u8]) -> Option<(Value, usize)> {
    let mut r = R(body);
    let ver = r.u8()?;
    let created = r.u32()?;
    let mut v = json!({"version": ver, "created": util::rfc3339(i64::from(created))});
    if ver == 3 {
        let _valid_days = r.take(2)?;
    }
    let algo = r.u8()?;
    v["algorithm"] = pk_algo(algo).into();
    let material_start = body.len() - r.0.len();
    let declared = if matches!(ver, 5 | 6) {
        Some(r.u32()? as usize)
    } else {
        None
    };
    let key_start = body.len() - r.0.len();
    match algo {
        1..=3 => {
            v["bits"] = r.mpi()?.into();
            r.mpi()?;
        }
        16 | 20 => {
            v["bits"] = r.mpi()?.into();
            r.mpi()?;
            r.mpi()?;
        }
        17 => {
            v["bits"] = r.mpi()?.into();
            r.mpi()?;
            r.mpi()?;
            r.mpi()?;
        }
        18 | 19 | 22 => {
            let n = usize::from(r.u8()?);
            v["curve"] = curve(r.take(n)?).into();
            r.mpi()?;
            if algo == 18 {
                let n = usize::from(r.u8()?);
                r.take(n)?;
            }
        }
        25 => {
            r.take(32)?;
            v["bits"] = 255.into();
        }
        26 => {
            r.take(56)?;
            v["bits"] = 448.into();
        }
        27 => {
            r.take(32)?;
            v["bits"] = 256.into();
        }
        28 => {
            r.take(57)?;
            v["bits"] = 456.into();
        }
        _ => {
            r.take(declared?)?;
        }
    }
    let mut end = body.len() - r.0.len();
    if let Some(d) = declared {
        end = key_start + d;
    }
    let _ = material_start;
    let public = body.get(..end)?;
    let (fpr, keyid) = match ver {
        4 => {
            let mut pre = vec![0x99];
            pre.extend_from_slice(&(public.len() as u16).to_be_bytes());
            pre.extend_from_slice(public);
            let f = util::sha1(&pre);
            let id = f[12..].to_vec();
            (f, id)
        }
        5 | 6 => {
            let mut pre = vec![if ver == 6 { 0x9b } else { 0x9a }];
            pre.extend_from_slice(&(public.len() as u32).to_be_bytes());
            pre.extend_from_slice(public);
            let f = util::sha256(&pre);
            let id = f[..8].to_vec();
            (f, id)
        }
        _ => (Vec::new(), Vec::new()),
    };
    if !fpr.is_empty() {
        v["fingerprint"] = hex::encode_upper(&fpr).into();
        v["key_id"] = hex::encode_upper(&keyid).into();
    }
    Some((v, end))
}

fn subpackets(mut b: &[u8], out: &mut Value) {
    while let Some(&o1) = b.first() {
        let (len, hl) = match o1 {
            0..=191 => (usize::from(o1), 1),
            192..=254 => match b.get(1) {
                Some(&o2) => (((usize::from(o1) - 192) << 8) + usize::from(o2) + 192, 2),
                None => return,
            },
            255 => match b.get(1..5) {
                Some(x) => (u32::from_be_bytes([x[0], x[1], x[2], x[3]]) as usize, 5),
                None => return,
            },
        };
        let Some(sp) = b.get(hl..hl + len) else {
            return;
        };
        b = &b[hl + len..];
        let Some((&ty, data)) = sp.split_first() else {
            continue;
        };
        let u32v = || {
            data.get(..4)
                .map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]))
        };
        match ty & 0x7f {
            2 => out["created"] = u32v().map(|t| util::rfc3339(i64::from(t))).into(),
            3 => out["signature_expires_after_s"] = u32v().into(),
            9 => out["key_expires_after_s"] = u32v().into(),
            16 => out["issuer_key_id"] = hex::encode_upper(data).into(),
            33 => {
                out["issuer_fingerprint"] =
                    hex::encode_upper(data.get(1..).unwrap_or_default()).into()
            }
            27 => {
                let f = data.first().copied().unwrap_or(0);
                let mut fl = Vec::new();
                for (bit, n) in [
                    (1, "certify"),
                    (2, "sign"),
                    (4, "encrypt communications"),
                    (8, "encrypt storage"),
                    (0x20, "authenticate"),
                ] {
                    if f & bit != 0 {
                        fl.push(n);
                    }
                }
                out["key_flags"] = fl.into();
            }
            _ => {}
        }
    }
}

fn sig_type(t: u8) -> &'static str {
    match t {
        0x00 => "binary document",
        0x01 => "text document",
        0x02 => "standalone",
        0x10..=0x13 => "user id certification",
        0x18 => "subkey binding",
        0x19 => "primary key binding",
        0x1f => "direct key",
        0x20 => "key revocation",
        0x28 => "subkey revocation",
        0x30 => "certification revocation",
        0x40 => "timestamp",
        0x50 => "third-party confirmation",
        _ => "unknown",
    }
}

fn signature(body: &[u8]) -> Value {
    let mut r = R(body);
    let Some(ver) = r.u8() else {
        return json!({"error": "empty signature"});
    };
    let mut v = json!({"version": ver});
    match ver {
        3 => {
            let _ = r.u8();
            let ty = r.u8().unwrap_or(0);
            v["type"] = sig_type(ty).into();
            v["created"] = r.u32().map(|t| util::rfc3339(i64::from(t))).into();
            v["issuer_key_id"] = r.take(8).map(hex::encode_upper).into();
            v["algorithm"] = r.u8().map(pk_algo).into();
            v["hash"] = r.u8().map(hash_algo).into();
        }
        4..=6 => {
            let ty = r.u8().unwrap_or(0);
            v["type"] = sig_type(ty).into();
            v["sig_type_code"] = ty.into();
            v["algorithm"] = r.u8().map(pk_algo).into();
            v["hash"] = r.u8().map(hash_algo).into();
            let len = |r: &mut R<'_>| -> Option<usize> {
                if ver == 4 {
                    r.take(2)
                        .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                } else {
                    r.u32().map(|n| n as usize)
                }
            };
            if let Some(h) = len(&mut r).and_then(|n| r.take(n)) {
                subpackets(h, &mut v);
            }
            if let Some(u) = len(&mut r).and_then(|n| r.take(n)) {
                subpackets(u, &mut v);
            }
        }
        _ => {}
    }
    v
}

const TAG_NAMES: &[(u8, &str)] = &[
    (1, "public-key encrypted session key"),
    (2, "signature"),
    (3, "symmetric-key encrypted session key"),
    (4, "one-pass signature"),
    (5, "secret key"),
    (6, "public key"),
    (7, "secret subkey"),
    (8, "compressed data"),
    (9, "symmetrically encrypted data"),
    (10, "marker"),
    (11, "literal data"),
    (12, "trust"),
    (13, "user id"),
    (14, "public subkey"),
    (17, "user attribute"),
    (18, "sym. encrypted integrity protected data"),
    (19, "modification detection code"),
    (20, "AEAD encrypted data"),
    (21, "padding"),
];

fn tag_name(t: u8) -> &'static str {
    TAG_NAMES
        .iter()
        .find(|(n, _)| *n == t)
        .map_or("unknown/private", |(_, s)| s)
}

/// Every packet (flat list) and a per-key summary.
pub struct Parsed {
    pub packets: Vec<Value>,
    pub keys: Vec<Value>,
    pub kind: &'static str,
    pub truncated: bool,
}

/// Parse a binary packet stream. Stops at `max_packets`.
pub fn parse(mut b: &[u8], max_packets: usize, deadline: std::time::Instant) -> Parsed {
    let mut packets = Vec::new();
    let mut keys: Vec<Value> = Vec::new();
    let mut tags = Vec::new();
    let mut truncated = false;
    let mut current_sub: Option<usize> = None;
    while !b.is_empty() {
        if packets.len() >= max_packets || std::time::Instant::now() >= deadline {
            truncated = true;
            break;
        }
        let Some((tag, body, rest, partial)) = packet(b) else {
            packets.push(json!({"error": format!("unparsable packet header at byte {}", 0)}));
            break;
        };
        b = rest;
        tags.push(tag);
        let mut p = json!({"tag": tag, "packet": tag_name(tag), "length": body.len()});
        if partial {
            p["partial_lengths"] = true.into();
        }
        match tag {
            5 | 6 | 7 | 14 => {
                if let Some((mut k, end)) = public_key(&body) {
                    let secret = matches!(tag, 5 | 7);
                    if secret {
                        let usage = body.get(end).copied().unwrap_or(0);
                        k["secret_material"] = match usage {
                            0 => "present, unencrypted (redacted)".into(),
                            253..=255 => {
                                let sym = body.get(end + 1).copied().unwrap_or(0);
                                format!("present, encrypted with {} (redacted)", sym_algo(sym))
                                    .into()
                            }
                            s => {
                                format!("present, encrypted with {} (redacted)", sym_algo(s)).into()
                            }
                        };
                    }
                    p["key"] = k.clone();
                    if matches!(tag, 5 | 6) {
                        k["secret"] = secret.into();
                        k["user_ids"] = json!([]);
                        k["subkeys"] = json!([]);
                        keys.push(k);
                        current_sub = None;
                    } else if let Some(pk) = keys.last_mut()
                        && let Some(a) = pk["subkeys"].as_array_mut()
                    {
                        a.push(k);
                        current_sub = Some(a.len() - 1);
                    }
                }
            }
            13 => {
                let uid = String::from_utf8_lossy(&body).into_owned();
                p["user_id"] = uid.clone().into();
                if let Some(a) = keys.last_mut().and_then(|k| k["user_ids"].as_array_mut()) {
                    a.push(uid.into());
                }
            }
            2 => {
                let s = signature(&body);
                // Self-signature expiry/flags onto the key or subkey it binds.
                if let Some(k) = keys.last_mut() {
                    let own = s
                        .get("issuer_fingerprint")
                        .or(s.get("issuer_key_id"))
                        .and_then(Value::as_str)
                        .is_some_and(|i| k["fingerprint"].as_str().is_some_and(|f| f.ends_with(i)));
                    let ty = s["sig_type_code"].as_u64().unwrap_or(0);
                    let target = match (current_sub, ty) {
                        (Some(i), 0x18) => k["subkeys"].get_mut(i),
                        (None, 0x10..=0x13 | 0x1f) if own => Some(&mut *k),
                        _ => None,
                    };
                    if let Some(t) = target {
                        if let (Some(exp), Some(created)) =
                            (s["key_expires_after_s"].as_u64(), t["created"].as_str())
                        {
                            let _ = created;
                            t["expires_after_s"] = exp.into();
                        }
                        if let Some(f) = s.get("key_flags") {
                            t["key_flags"] = f.clone();
                        }
                    }
                    if ty == 0x20 || (ty == 0x28 && current_sub.is_some()) {
                        let t = match current_sub {
                            Some(i) if ty == 0x28 => k["subkeys"].get_mut(i),
                            _ => Some(&mut *k),
                        };
                        if let Some(t) = t {
                            t["revoked"] = true.into();
                        }
                    }
                }
                p["signature"] = s;
            }
            1 => {
                let mut r = R(&body);
                let ver = r.u8().unwrap_or(0);
                if ver == 3 {
                    p["recipient_key_id"] = r.take(8).map(hex::encode_upper).into();
                    p["algorithm"] = r.u8().map(pk_algo).into();
                } else if ver == 6 {
                    let n = usize::from(r.u8().unwrap_or(0));
                    p["recipient_fingerprint"] = r
                        .take(n)
                        .map(|f| hex::encode_upper(f.get(1..).unwrap_or_default()))
                        .into();
                }
            }
            3 => {
                let mut r = R(&body);
                let ver = r.u8().unwrap_or(0);
                if ver == 4 {
                    p["cipher"] = r.u8().map(sym_algo).into();
                }
            }
            4 => {
                let mut r = R(&body);
                if r.u8() == Some(3) {
                    p["type"] = r.u8().map(sig_type).into();
                    p["hash"] = r.u8().map(hash_algo).into();
                    p["algorithm"] = r.u8().map(pk_algo).into();
                    p["issuer_key_id"] = r.take(8).map(hex::encode_upper).into();
                }
            }
            8 => {
                p["compression"] = match body.first() {
                    Some(0) => "uncompressed",
                    Some(1) => "ZIP",
                    Some(2) => "ZLIB",
                    Some(3) => "BZip2",
                    _ => "unknown",
                }
                .into();
                p["note"] = "contents not decompressed".into();
            }
            11 => {
                let mut r = R(&body);
                let fmt = r.u8().unwrap_or(0);
                let n = usize::from(r.u8().unwrap_or(0));
                p["format"] = (fmt as char).to_string().into();
                p["filename"] = r
                    .take(n)
                    .map(|f| String::from_utf8_lossy(f).into_owned())
                    .into();
                p["date"] = r.u32().map(|t| util::rfc3339(i64::from(t))).into();
                p["data_bytes"] = r.0.len().into();
            }
            18 | 9 | 20 => p["note"] = "encrypted; never decrypted".into(),
            _ => {}
        }
        packets.push(p);
    }
    for k in &mut keys {
        finalize_expiry(k);
        if let Some(a) = k["subkeys"].as_array_mut() {
            a.iter_mut().for_each(finalize_expiry);
        }
    }
    let kind = if tags.contains(&5) {
        "secret key"
    } else if tags.contains(&6) {
        "public key"
    } else if tags.iter().any(|t| matches!(t, 1 | 3)) {
        "encrypted message"
    } else if tags.first() == Some(&2) && tags.iter().all(|t| *t == 2) {
        "signature"
    } else if tags.iter().any(|t| matches!(t, 4 | 8 | 11)) {
        "message"
    } else {
        "OpenPGP data"
    };
    Parsed {
        packets,
        keys,
        kind,
        truncated,
    }
}

fn finalize_expiry(k: &mut Value) {
    let created = k["created"]
        .as_str()
        .and_then(|c| util::asn1_time(24, c.replace(['-', ':', 'T'], "").as_bytes()));
    if let (Some(c), Some(e)) = (created, k.get("expires_after_s").and_then(Value::as_u64))
        && e > 0
    {
        let exp = c + e as i64;
        k["expires"] = util::rfc3339(exp).into();
        k["expired"] = (util::now() > exp).into();
    }
    if let Some(o) = k.as_object_mut() {
        o.remove("expires_after_s");
    }
}
