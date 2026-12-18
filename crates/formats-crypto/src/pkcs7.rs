//! PKCS#7 / CMS ContentInfo: SignedData (JAR `META-INF/*.RSA|DSA|EC` signature blocks, `.p7b` bundles, `.p7s`,
//! Apple provisioning profiles) is walked with the BER TLV reader, so indefinite lengths work. Signatures are not
//! verified.

use crate::util::{self, CONTEXT, T_OCTETS, T_OID, T_SEQ, T_SET, Tlv, UNIVERSAL};
use crate::x509;
use serde_json::{Value, json};

pub const SIGNED_DATA: &str = "1.2.840.113549.1.7.2";

/// A walked SignedData.
pub struct Signed {
    pub summary: Value,
    /// Encapsulated content (absent for a detached signature).
    pub content: Option<Vec<u8>>,
}

/// The content type OID of a ContentInfo (lenient: for sniffing a head).
pub fn content_type(t: &Tlv<'_>) -> Option<String> {
    if !t.is_seq() {
        return None;
    }
    let o = t
        .children_lenient()
        .next()
        .filter(|o| o.is(UNIVERSAL, T_OID))?;
    Some(util::oid_str(o.content))
}

/// Describe a ContentInfo; `max` caps listed certificates.
pub fn content_info(t: &Tlv<'_>, max: usize) -> Result<Signed, String> {
    let ct = content_type(t).ok_or("not a CMS ContentInfo")?;
    let body = t
        .child(1)
        .filter(|c| c.class == CONTEXT && c.tag == 0)
        .and_then(|c| c.child(0));
    if ct != SIGNED_DATA {
        let name = util::known_oid(&ct).unwrap_or(&ct).to_string();
        return Ok(Signed {
            summary: json!({"kind": "pkcs7", "content_type": name, "note": "Only SignedData is decoded; enveloped/encrypted content is never decrypted."}),
            content: None,
        });
    }
    let sd = body.ok_or("SignedData has no content")?;
    signed_data(&sd, max)
}

fn attrs(set: &Tlv<'_>) -> Value {
    let mut names = Vec::new();
    let mut v = serde_json::Map::new();
    for a in set.children() {
        let Some(oid) = a.child(0).filter(|o| o.is(UNIVERSAL, T_OID)) else {
            continue;
        };
        let dotted = util::oid_str(oid.content);
        let val = a.child(1).and_then(|s| s.child(0));
        names.push(util::oid_name(oid.content));
        match (dotted.as_str(), val) {
            ("1.2.840.113549.1.9.5", Some(t)) => {
                if let Some(ts) = util::asn1_time(t.tag, t.content) {
                    v.insert("signing_time".into(), util::rfc3339(ts).into());
                }
            }
            ("1.2.840.113549.1.9.4", Some(t)) if t.is(UNIVERSAL, T_OCTETS) => {
                v.insert("message_digest".into(), hex::encode(t.content).into());
            }
            ("1.2.840.113549.1.9.3", Some(t)) if t.is(UNIVERSAL, T_OID) => {
                v.insert("content_type".into(), util::oid_name(t.content).into());
            }
            _ => {}
        }
    }
    v.insert("names".into(), names.into());
    Value::Object(v)
}

fn signer(si: &Tlv<'_>, certs: &[Vec<u8>]) -> Value {
    let k: Vec<_> = si.children().collect();
    let mut v = json!({});
    if let Some(ver) = k.first() {
        v["version"] = util::int_u64(ver.content).into();
    }
    let mut i = 1;
    if let Some(sid) = k.get(1) {
        if sid.is_seq() {
            if let (Some(iss), Some(ser)) = (sid.child(0), sid.child(1)) {
                v["issuer"] = x509::name_from_der(iss.raw).into();
                v["serial"] = x509::serial_hex(&ser).into();
                if let Some(idx) = x509::find_by_issuer_serial(certs, iss.raw, ser.content) {
                    v["certificate_index"] = idx.into();
                }
            }
        } else if sid.class == CONTEXT && sid.tag == 0 {
            v["subject_key_id"] = util::colon_hex(sid.content).into();
        }
        i = 2;
    }
    if let Some(d) = k.get(i) {
        v["digest_algorithm"] = util::alg_id(d)["name"].clone();
    }
    i += 1;
    if let Some(a) = k.get(i).filter(|a| a.class == CONTEXT && a.tag == 0) {
        v["signed_attributes"] = attrs(a);
        i += 1;
    }
    if let Some(s) = k.get(i) {
        v["signature_algorithm"] = util::alg_id(s)["name"].clone();
    }
    if let Some(sig) = k.get(i + 1).filter(|s| s.is(UNIVERSAL, T_OCTETS)) {
        v["signature_bytes"] = sig.content.len().into();
    }
    if let Some(u) = k.get(i + 2).filter(|a| a.class == CONTEXT && a.tag == 1) {
        v["unsigned_attributes"] = attrs(u)["names"].clone();
    }
    v
}

fn signed_data(sd: &Tlv<'_>, max: usize) -> Result<Signed, String> {
    if !sd.is(UNIVERSAL, T_SEQ) {
        return Err("SignedData is not a SEQUENCE".into());
    }
    let k: Vec<_> = sd.children().collect();
    let version = k.first().and_then(|v| util::int_u64(v.content));
    let digests: Vec<Value> = k
        .get(1)
        .map(|s| {
            s.children()
                .map(|a| util::alg_id(&a)["name"].clone())
                .collect()
        })
        .unwrap_or_default();
    let encap = k.get(2).ok_or("SignedData has no encapContentInfo")?;
    let etype = encap
        .child(0)
        .filter(|o| o.is(UNIVERSAL, T_OID))
        .map(|o| util::oid_name(o.content));
    let content = encap
        .child(1)
        .and_then(|c| c.child(0))
        .map(|o| o.octets().into_owned());
    let mut certs = Vec::new();
    let mut crls = 0usize;
    let mut signers = Vec::new();
    for c in &k[3..] {
        if c.class == CONTEXT && c.tag == 0 {
            certs.extend(c.children().filter(Tlv::is_seq).map(|x| x.raw.to_vec()));
        } else if c.class == CONTEXT && c.tag == 1 {
            crls += c.children().count();
        } else if c.is(UNIVERSAL, T_SET) {
            signers = c.children().collect();
        }
    }
    let total_certs = certs.len();
    let listed: Vec<Value> = certs
        .iter()
        .take(max)
        .map(|d| x509::cert(d, false))
        .collect();
    let signers: Vec<Value> = signers.iter().map(|s| signer(s, &certs)).collect();
    let mut summary = json!({
        "kind": "pkcs7",
        "content_type": "signedData",
        "version": version,
        "digest_algorithms": digests,
        "encapsulated_content": {"type": etype, "detached": content.is_none(), "bytes": content.as_ref().map(Vec::len)},
        "certificate_count": total_certs,
        "certificates": listed,
        "crl_count": crls,
        "signers": signers,
        "note": x509::NO_VERIFY,
    });
    if total_certs > 1 {
        summary["chain"] = x509::chain(&certs);
    }
    if total_certs > max {
        summary["certificates_truncated"] = true.into();
    }
    Ok(Signed { summary, content })
}
