//! PKCS#12 / PFX: the safe and bag structure, MAC parameters and every certificate in a clear safe. With a password
//! (args.password, normally a `{{secret:…}}` placeholder) PBES2 safes and shrouded keys are decrypted in memory so
//! their certificates and key *metadata* show; private key material stays redacted. The MAC is not verified.

use crate::keys;
use crate::util::{self, CONTEXT, T_INT, T_OCTETS, T_OID, Tlv, UNIVERSAL};
use crate::x509;
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use serde_json::{Value, json};

const MAX_ITER: u64 = 10_000_000;

/// Whether a head looks like a PFX: SEQ { INT 3, SEQ { OID data, … } … }.
pub fn sniff(t: &Tlv<'_>) -> bool {
    if !t.is_seq() {
        return false;
    }
    let mut k = t.children_lenient();
    let (Some(v), Some(ci)) = (k.next(), k.next()) else {
        return false;
    };
    v.is(UNIVERSAL, T_INT)
        && util::int_u64(v.content) == Some(3)
        && ci.is_seq()
        && ci.children_lenient().next().is_some_and(|o| {
            o.is(UNIVERSAL, T_OID) && util::oid_str(o.content) == "1.2.840.113549.1.7.1"
        })
}

enum Pw<'a> {
    None,
    Some(&'a str),
}

struct Walk<'a> {
    pw: Pw<'a>,
    certs: Vec<Vec<u8>>,
    keys: Vec<Value>,
    pw_failed: Vec<String>,
    deadline: std::time::Instant,
}

fn decrypt_pbes2(
    alg: &Tlv<'_>,
    data: &[u8],
    password: &str,
    deadline: std::time::Instant,
) -> Result<Vec<u8>, String> {
    let oid = alg
        .child(0)
        .map(|o| util::oid_str(o.content))
        .unwrap_or_default();
    if oid != "1.2.840.113549.1.5.13" {
        return Err(format!(
            "{} (legacy PKCS#12 PBE) decryption is not supported",
            util::known_oid(&oid).unwrap_or(&oid)
        ));
    }
    let params = alg.child(1).ok_or("PBES2 without parameters")?;
    let (kdf, enc) = (
        params.child(0).ok_or("no KDF")?,
        params.child(1).ok_or("no cipher")?,
    );
    let kp = kdf.child(1).ok_or("no PBKDF2 parameters")?;
    let kk: Vec<_> = kp.children().collect();
    let salt = kk
        .first()
        .filter(|s| s.is(UNIVERSAL, T_OCTETS))
        .ok_or("PBKDF2 salt is not an OCTET STRING")?
        .content;
    let iter = kk
        .get(1)
        .and_then(|i| util::int_u64(i.content))
        .ok_or("PBKDF2 iteration count")?;
    if iter == 0 || iter > MAX_ITER {
        return Err(format!(
            "PBKDF2 iteration count {iter} is outside 1..={MAX_ITER}"
        ));
    }
    let prf = kk
        .iter()
        .find(|c| c.is_seq())
        .and_then(|a| a.child(0))
        .map(|o| util::oid_str(o.content))
        .unwrap_or_else(|| "1.2.840.113549.2.7".into());
    let cipher = enc
        .child(0)
        .map(|o| util::oid_str(o.content))
        .unwrap_or_default();
    let iv = enc
        .child(1)
        .filter(|i| i.is(UNIVERSAL, T_OCTETS))
        .ok_or("cipher IV")?
        .content;
    let klen = match cipher.as_str() {
        "2.16.840.1.101.3.4.1.2" => 16,
        "2.16.840.1.101.3.4.1.22" => 24,
        "2.16.840.1.101.3.4.1.42" => 32,
        other => {
            return Err(format!(
                "cipher {} is not supported",
                util::known_oid(other).unwrap_or(other)
            ));
        }
    };
    if std::time::Instant::now() >= deadline {
        return Err("timed out".into());
    }
    let mut key = vec![0u8; klen];
    let pw = password.as_bytes();
    let it = iter as u32;
    match prf.as_str() {
        "1.2.840.113549.2.7" => pbkdf2::pbkdf2_hmac::<sha1::Sha1>(pw, salt, it, &mut key),
        "1.2.840.113549.2.9" => pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pw, salt, it, &mut key),
        "1.2.840.113549.2.10" => pbkdf2::pbkdf2_hmac::<sha2::Sha384>(pw, salt, it, &mut key),
        "1.2.840.113549.2.11" => pbkdf2::pbkdf2_hmac::<sha2::Sha512>(pw, salt, it, &mut key),
        other => {
            return Err(format!(
                "PBKDF2 PRF {} is not supported",
                util::known_oid(other).unwrap_or(other)
            ));
        }
    }
    let bad = |_| "wrong password (padding check failed)".to_string();
    let out = match klen {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, iv)
            .map_err(|e| e.to_string())?
            .decrypt_padded_vec::<Pkcs7>(data)
            .map_err(bad)?,
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(&key, iv)
            .map_err(|e| e.to_string())?
            .decrypt_padded_vec::<Pkcs7>(data)
            .map_err(bad)?,
        _ => cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, iv)
            .map_err(|e| e.to_string())?
            .decrypt_padded_vec::<Pkcs7>(data)
            .map_err(bad)?,
    };
    key.iter_mut().for_each(|b| *b = 0);
    Ok(out)
}

fn bag_attrs(set: Option<Tlv<'_>>, v: &mut Value) {
    let Some(set) = set else { return };
    for a in set.children() {
        let Some(oid) = a.child(0) else { continue };
        let val = a.child(1).and_then(|s| s.child(0));
        match (util::oid_str(oid.content).as_str(), val) {
            ("1.2.840.113549.1.9.20", Some(t)) => v["friendly_name"] = util::asn1_string(&t).into(),
            ("1.2.840.113549.1.9.21", Some(t)) => v["local_key_id"] = hex::encode(t.content).into(),
            (_, _) => {
                v["attributes"]
                    .as_array_mut()
                    .map(|x| x.push(util::oid_name(oid.content).into()))
                    .unwrap_or_else(|| {
                        v["attributes"] = json!([util::oid_name(oid.content)]);
                    });
            }
        }
    }
}

impl Walk<'_> {
    fn safe_contents(&mut self, der: &[u8], depth: u32) -> Vec<Value> {
        let Ok((sc, _)) = Tlv::parse(der) else {
            return vec![json!({"error": "malformed SafeContents"})];
        };
        let mut out = Vec::new();
        for bag in sc.children() {
            if std::time::Instant::now() >= self.deadline || out.len() >= 10_000 {
                break;
            }
            let Some(oid) = bag.child(0) else { continue };
            let dotted = util::oid_str(oid.content);
            let mut v = json!({"type": util::oid_name(oid.content)});
            let value = bag
                .child(1)
                .filter(|c| c.class == CONTEXT && c.tag == 0)
                .and_then(|c| c.child(0));
            bag_attrs(bag.child(2), &mut v);
            match (dotted.as_str(), value) {
                ("1.2.840.113549.1.12.10.1.3", Some(cb)) => {
                    let ct = cb
                        .child(0)
                        .map(|o| util::oid_str(o.content))
                        .unwrap_or_default();
                    if let Some(c) = cb
                        .child(1)
                        .and_then(|w| w.child(0))
                        .filter(|_| ct == "1.2.840.113549.1.9.22.1")
                    {
                        v["certificate_index"] = self.certs.len().into();
                        self.certs.push(c.octets().into_owned());
                    } else {
                        v["cert_type"] = util::known_oid(&ct).unwrap_or(&ct).into();
                    }
                }
                ("1.2.840.113549.1.12.10.1.1", Some(k)) => {
                    v["key_index"] = self.keys.len().into();
                    self.keys.push(keys::pkcs8(&k).summary);
                }
                ("1.2.840.113549.1.12.10.1.2", Some(k)) => {
                    v["encryption"] = k
                        .child(0)
                        .map(|a| keys::pbe_params(&a))
                        .unwrap_or(Value::Null);
                    if let (Pw::Some(pw), Some(alg), Some(data)) =
                        (&self.pw, k.child(0), k.child(1))
                    {
                        match decrypt_pbes2(&alg, &data.octets(), pw, self.deadline) {
                            Ok(mut plain) => {
                                if let Ok((pk, _)) = Tlv::parse(&plain) {
                                    v["key_index"] = self.keys.len().into();
                                    self.keys.push(keys::pkcs8(&pk).summary);
                                }
                                plain.iter_mut().for_each(|b| *b = 0);
                            }
                            Err(e) => self.pw_failed.push(format!("shrouded key: {e}")),
                        }
                    }
                }
                ("1.2.840.113549.1.12.10.1.6", Some(inner)) if depth < 4 => {
                    v["bags"] = self.safe_contents(inner.raw, depth + 1).into();
                }
                _ => {}
            }
            out.push(v);
        }
        out
    }

    fn safe(&mut self, ci: &Tlv<'_>) -> Value {
        let ct = ci
            .child(0)
            .map(|o| util::oid_str(o.content))
            .unwrap_or_default();
        let body = ci
            .child(1)
            .filter(|c| c.class == CONTEXT && c.tag == 0)
            .and_then(|c| c.child(0));
        let mut v = json!({"type": util::known_oid(&ct).unwrap_or(&ct)});
        match (ct.as_str(), body) {
            ("1.2.840.113549.1.7.1", Some(o)) => {
                v["bags"] = self.safe_contents(&o.octets(), 0).into()
            }
            ("1.2.840.113549.1.7.6", Some(ed)) => {
                let eci = ed.child(1);
                let alg = eci.and_then(|e| e.child(1));
                if let Some(a) = alg {
                    v["encryption"] = keys::pbe_params(&a);
                }
                let data = eci
                    .and_then(|e| e.children().find(|c| c.class == CONTEXT && c.tag == 0))
                    .map(|d| {
                        if d.constructed {
                            d.octets().into_owned()
                        } else {
                            d.content.to_vec()
                        }
                    });
                match (&self.pw, alg, data) {
                    (Pw::Some(pw), Some(a), Some(d)) => match decrypt_pbes2(&a, &d, pw, self.deadline) {
                        Ok(plain) => {
                            v["decrypted"] = true.into();
                            v["bags"] = self.safe_contents(&plain, 0).into();
                        }
                        Err(e) => {
                            v["decrypted"] = false.into();
                            self.pw_failed.push(format!("encrypted safe: {e}"));
                        }
                    },
                    (Pw::None, _, _) => v["note"] = "Encrypted with the PFX password: pass `password` (a {{secret:…}} placeholder) to list its bags.".into(),
                    _ => v["error"] = "malformed EncryptedData".into(),
                }
            }
            ("1.2.840.113549.1.7.3", _) => {
                v["note"] = "Public-key encrypted safe (envelopedData): not decrypted.".into()
            }
            _ => {}
        }
        v
    }
}

/// Describe a PFX and return its certificates (DER). `password`: decrypt PBES2 safes and shrouded keys in memory.
pub fn walk(
    t: &Tlv<'_>,
    password: Option<&str>,
    max: usize,
    deadline: std::time::Instant,
) -> (Value, Vec<Vec<u8>>) {
    let k: Vec<_> = t.children().collect();
    let mut w = Walk {
        pw: password.map_or(Pw::None, Pw::Some),
        certs: Vec::new(),
        keys: Vec::new(),
        pw_failed: Vec::new(),
        deadline,
    };
    let mut v =
        json!({"kind": "pkcs12", "version": k.first().and_then(|x| util::int_u64(x.content))});
    if let Some(mac) = k.get(2) {
        let di = mac.child(0);
        v["mac"] = json!({
            "digest": di.and_then(|d| d.child(0)).map(|a| util::alg_id(&a)["name"].clone()),
            "salt_bytes": mac.child(1).map(|s| s.content.len()),
            "iterations": mac.child(2).and_then(|i| util::int_u64(i.content)).unwrap_or(1),
            "verified": false,
        });
    } else {
        v["mac"] = Value::Null;
    }
    let auth = k
        .get(1)
        .and_then(|ci| ci.child(1))
        .and_then(|c| c.child(0))
        .map(|o| o.octets().into_owned());
    let mut safes = Vec::new();
    if let Some(auth) = auth {
        if let Ok((seq, _)) = Tlv::parse(&auth) {
            for ci in seq.children().take(256) {
                safes.push(w.safe(&ci));
            }
        }
    } else {
        v["error"] =
            "authSafe is not a data ContentInfo (public-key integrity mode is not decoded)".into();
    }
    v["safes"] = safes.into();
    let total = w.certs.len();
    v["certificate_count"] = total.into();
    v["certificates"] = w
        .certs
        .iter()
        .take(max)
        .map(|d| x509::cert(d, false))
        .collect::<Vec<_>>()
        .into();
    if total > 1 {
        v["chain"] = x509::chain(&w.certs);
    }
    v["keys"] = w.keys.into();
    v["password"] = match (password, w.pw_failed.is_empty()) {
        (None, _) => "not supplied".into(),
        (Some(_), true) => "used".into(),
        (Some(_), false) => json!({"used": true, "problems": w.pw_failed}),
    };
    v["note"] = format!(
        "{} The PKCS#12 MAC is not checked; private key material is never shown.",
        x509::NO_VERIFY
    )
    .into();
    (v, w.certs)
}
