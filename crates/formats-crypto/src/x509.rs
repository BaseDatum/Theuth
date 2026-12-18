//! X.509 certificates, certification requests (CSR) and CRLs through `x509-parser`. No signature or trust-chain
//! verification happens anywhere: summaries say so.

use crate::keys;
use crate::util::{self, CONTEXT, T_INT, T_OID, Tlv, UNIVERSAL};
use serde_json::{Value, json};
use x509_parser::certificate::X509Certificate;
use x509_parser::certification_request::X509CertificationRequest;
use x509_parser::extensions::{DistributionPointName, GeneralName, ParsedExtension, X509Extension};
use x509_parser::prelude::FromDer;
use x509_parser::revocation_list::CertificateRevocationList;
use x509_parser::x509::X509Name;

pub const NO_VERIFY: &str =
    "Structure only: no signature, revocation or trust-chain verification is performed.";

/// What a signed X.509 object is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signed {
    Cert,
    Csr,
    Crl,
}

/// Classify SEQ { tbs, AlgorithmIdentifier, BIT STRING } by the shape of `tbs` (lenient: works on a truncated head).
pub fn classify(t: &Tlv<'_>) -> Option<Signed> {
    if !t.is_seq() {
        return None;
    }
    let mut k = t.children_lenient();
    let tbs = k.next()?;
    if !tbs.is_seq() {
        return None;
    }
    let alg_like = |x: &Tlv<'_>| {
        x.is_seq()
            && x.children_lenient()
                .next()
                .is_some_and(|o| o.is(UNIVERSAL, T_OID))
    };
    let d: Vec<_> = tbs.children_lenient().take(5).collect();
    let d0 = d.first()?;
    if d0.class == CONTEXT && d0.tag == 0 && d0.constructed {
        return Some(Signed::Cert);
    }
    if alg_like(d0) {
        return Some(Signed::Crl); // v1 CRL: no version
    }
    if !d0.is(UNIVERSAL, T_INT) {
        return None;
    }
    let d1 = d.get(1)?;
    if d1.is_seq()
        && d1
            .children_lenient()
            .next()
            .is_some_and(|s| s.is(UNIVERSAL, crate::util::T_SET))
    {
        return Some(Signed::Csr);
    }
    if alg_like(d1) {
        // cert v1: serial, alg, issuer, validity SEQ { time, time }; CRL v2: version, alg, issuer, thisUpdate time
        return match d.get(3) {
            Some(x) if x.is_seq() => Some(Signed::Cert),
            Some(x) if x.class == UNIVERSAL && matches!(x.tag, 23 | 24) => Some(Signed::Crl),
            None if d.len() <= 3 => Some(Signed::Cert),
            _ => None,
        };
    }
    None
}

fn name(n: &X509Name<'_>) -> String {
    n.to_string_with_registry(x509_parser::objects::oid_registry())
        .unwrap_or_else(|_| n.to_string())
}

fn cn(n: &X509Name<'_>) -> Option<String> {
    n.iter_common_name()
        .next()
        .and_then(|a| a.as_str().ok())
        .map(str::to_string)
}

fn general_name(g: &GeneralName<'_>) -> String {
    match g {
        GeneralName::DNSName(s) => format!("DNS:{s}"),
        GeneralName::RFC822Name(s) => format!("email:{s}"),
        GeneralName::URI(s) => format!("URI:{s}"),
        GeneralName::IPAddress(b) => match b.len() {
            4 => format!("IP:{}", std::net::Ipv4Addr::new(b[0], b[1], b[2], b[3])),
            16 => {
                let mut a = [0u8; 16];
                a.copy_from_slice(b);
                format!("IP:{}", std::net::Ipv6Addr::from(a))
            }
            _ => format!("IP:{}", hex::encode(b)),
        },
        GeneralName::DirectoryName(n) => format!("DirName:{}", name(n)),
        GeneralName::RegisteredID(o) => format!("RID:{o}"),
        GeneralName::OtherName(o, _) => format!("othername:{o}"),
        other => format!("{other:?}"),
    }
}

fn ext_name(e: &X509Extension<'_>) -> String {
    util::oid_name(e.oid.as_bytes())
}

/// `(name, value)` for one extension; `full` adds the long ones (AIA, CRL DP, policies, SCTs).
fn ext_value(e: &X509Extension<'_>, full: bool) -> Option<Value> {
    Some(match e.parsed_extension() {
        ParsedExtension::SubjectAlternativeName(s) => s
            .general_names
            .iter()
            .map(general_name)
            .collect::<Vec<_>>()
            .into(),
        ParsedExtension::IssuerAlternativeName(s) => s
            .general_names
            .iter()
            .map(general_name)
            .collect::<Vec<_>>()
            .into(),
        ParsedExtension::KeyUsage(k) => k
            .to_string()
            .split(", ")
            .map(str::to_string)
            .collect::<Vec<_>>()
            .into(),
        ParsedExtension::ExtendedKeyUsage(k) => eku(k).into(),
        ParsedExtension::BasicConstraints(b) => {
            json!({"ca": b.ca, "path_len": b.path_len_constraint})
        }
        ParsedExtension::SubjectKeyIdentifier(k) => util::colon_hex(k.0).into(),
        ParsedExtension::AuthorityKeyIdentifier(a) => a
            .key_identifier
            .as_ref()
            .map(|k| util::colon_hex(k.0))
            .into(),
        ParsedExtension::NSCertType(t) => format!("{t:?}").into(),
        ParsedExtension::CRLNumber(n) => n.to_string().into(),
        ParsedExtension::SCT(v) if full => json!({"count": v.len()}),
        ParsedExtension::CertificatePolicies(p) if full => p
            .iter()
            .map(|i| util::oid_name(i.policy_id.as_bytes()))
            .collect::<Vec<_>>()
            .into(),
        ParsedExtension::AuthorityInfoAccess(a) if full => a
            .accessdescs
            .iter()
            .map(|d| {
                format!(
                    "{}: {}",
                    util::oid_name(d.access_method.as_bytes()),
                    general_name(&d.access_location)
                )
            })
            .collect::<Vec<_>>()
            .into(),
        ParsedExtension::CRLDistributionPoints(c) if full => c
            .points
            .iter()
            .flat_map(|p| match &p.distribution_point {
                Some(DistributionPointName::FullName(n)) => {
                    n.iter().map(general_name).collect::<Vec<_>>()
                }
                _ => Vec::new(),
            })
            .collect::<Vec<_>>()
            .into(),
        ParsedExtension::ParseError { error } => json!({"error": error.to_string()}),
        _ => return None,
    })
}

fn eku(k: &x509_parser::extensions::ExtendedKeyUsage<'_>) -> Vec<String> {
    let mut v = Vec::new();
    for (on, n) in [
        (k.any, "any"),
        (k.server_auth, "serverAuth"),
        (k.client_auth, "clientAuth"),
        (k.code_signing, "codeSigning"),
        (k.email_protection, "emailProtection"),
        (k.time_stamping, "timeStamping"),
        (k.ocsp_signing, "OCSPSigning"),
    ] {
        if on {
            v.push(n.to_string());
        }
    }
    v.extend(k.other.iter().map(|o| util::oid_name(o.as_bytes())));
    v
}

/// Summary of one certificate. `full` adds every extension's value; the default keeps it to the useful ones.
pub fn cert(der: &[u8], full: bool) -> Value {
    let c = match X509Certificate::from_der(der) {
        Ok((_, c)) => c,
        Err(e) => {
            return json!({"kind": "certificate", "error": format!("not a parsable X.509 certificate: {e}")});
        }
    };
    let raw = c.as_raw();
    let nb = c.validity().not_before.timestamp();
    let na = c.validity().not_after.timestamp();
    let now = util::now();
    let ski = c
        .iter_extensions()
        .find_map(|e| match e.parsed_extension() {
            ParsedExtension::SubjectKeyIdentifier(k) => Some(k.0.to_vec()),
            _ => None,
        });
    let aki = c
        .iter_extensions()
        .find_map(|e| match e.parsed_extension() {
            ParsedExtension::AuthorityKeyIdentifier(a) => {
                a.key_identifier.as_ref().map(|k| k.0.to_vec())
            }
            _ => None,
        });
    let self_issued = c.subject().as_raw() == c.issuer().as_raw();
    let mut v = json!({
        "kind": "certificate",
        "version": c.version().0 + 1,
        "subject": name(c.subject()),
        "issuer": name(c.issuer()),
        "serial": c.raw_serial_as_string(),
        "not_before": util::rfc3339(nb),
        "not_after": util::rfc3339(na),
        "days_left": (na - now).div_euclid(86400),
        "expired": now > na,
        "not_yet_valid": now < nb,
        "self_signed": self_issued && (aki.is_none() || aki == ski),
        "ca": c.is_ca(),
        "public_key": keys::spki(c.public_key().raw),
        "signature_algorithm": util::oid_name(c.signature_algorithm.algorithm.as_bytes()),
        "sha256": util::colon_hex(&util::sha256(raw)),
        "sha1": util::colon_hex(&util::sha1(raw)),
    });
    if let Some(n) = cn(c.subject()) {
        v["subject_cn"] = n.into();
    }
    let mut exts = Vec::new();
    for e in c.iter_extensions() {
        let n = ext_name(e);
        let val = ext_value(e, full);
        match (n.as_str(), &val) {
            ("subjectAltName", Some(x)) => v["san"] = x.clone(),
            ("keyUsage", Some(x)) => v["key_usage"] = x.clone(),
            ("extendedKeyUsage", Some(x)) => v["extended_key_usage"] = x.clone(),
            ("basicConstraints", Some(x)) => v["basic_constraints"] = x.clone(),
            _ => {}
        }
        let mut ev = json!({"name": n, "oid": e.oid.to_id_string(), "critical": e.critical});
        if full && let Some(x) = val {
            ev["value"] = x;
        }
        exts.push(ev);
    }
    v["extensions"] = exts.into();
    v
}

/// Subject and issuer raw DER names, for chain ordering.
pub fn names(der: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (_, c) = X509Certificate::from_der(der).ok()?;
    Some((c.subject().as_raw().to_vec(), c.issuer().as_raw().to_vec()))
}

/// Summary of a certification request.
pub fn csr(der: &[u8]) -> Value {
    let r = match X509CertificationRequest::from_der(der) {
        Ok((_, r)) => r,
        Err(e) => {
            return json!({"kind": "certificate request", "error": format!("not a parsable PKCS#10 request: {e}")});
        }
    };
    let info = &r.certification_request_info;
    let mut v = json!({
        "kind": "certificate request",
        "version": info.version.0 + 1,
        "subject": name(&info.subject),
        "public_key": keys::spki(info.subject_pki.raw),
        "signature_algorithm": util::oid_name(r.signature_algorithm.algorithm.as_bytes()),
        "attributes": info.attributes().iter().map(|a| util::oid_name(a.oid.as_bytes())).collect::<Vec<_>>(),
    });
    if let Some(n) = cn(&info.subject) {
        v["subject_cn"] = n.into();
    }
    if let Some(exts) = r.requested_extensions() {
        let mut out = serde_json::Map::new();
        for e in exts {
            let (k, val) = match e {
                ParsedExtension::SubjectAlternativeName(s) => (
                    "san",
                    s.general_names
                        .iter()
                        .map(general_name)
                        .collect::<Vec<_>>()
                        .into(),
                ),
                ParsedExtension::KeyUsage(k) => (
                    "key_usage",
                    k.to_string()
                        .split(", ")
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                        .into(),
                ),
                ParsedExtension::ExtendedKeyUsage(k) => ("extended_key_usage", eku(k).into()),
                ParsedExtension::BasicConstraints(b) => (
                    "basic_constraints",
                    json!({"ca": b.ca, "path_len": b.path_len_constraint}),
                ),
                other => {
                    let n = format!("{other:?}");
                    let n = n
                        .split(['(', ' ', '{'])
                        .next()
                        .unwrap_or("extension")
                        .to_string();
                    if let Some(a) = out
                        .entry("other")
                        .or_insert_with(|| Value::Array(Vec::new()))
                        .as_array_mut()
                    {
                        a.push(n.into())
                    }
                    continue;
                }
            };
            out.insert(k.into(), val);
        }
        v["requested_extensions"] = Value::Object(out);
    }
    v
}

/// Summary of a CRL (revoked serials capped at `max`).
pub fn crl(der: &[u8], max: usize) -> (Value, bool) {
    let c = match CertificateRevocationList::from_der(der) {
        Ok((_, c)) => c,
        Err(e) => {
            return (
                json!({"kind": "crl", "error": format!("not a parsable CRL: {e}")}),
                false,
            );
        }
    };
    let mut revoked = Vec::new();
    let mut total = 0usize;
    for r in c.iter_revoked_certificates() {
        total += 1;
        if revoked.len() < max {
            let mut e = json!({"serial": r.raw_serial_as_string(), "date": util::rfc3339(r.revocation_date.timestamp())});
            if let Some((_, rc)) = r.reason_code() {
                e["reason"] = format!("{rc:?}").into();
            }
            revoked.push(e);
        }
    }
    let mut v = json!({
        "kind": "crl",
        "issuer": name(c.issuer()),
        "this_update": util::rfc3339(c.last_update().timestamp()),
        "next_update": c.next_update().map(|t| util::rfc3339(t.timestamp())),
        "revoked_count": total,
        "revoked": revoked,
        "signature_algorithm": util::oid_name(c.signature_algorithm.algorithm.as_bytes()),
    });
    if let Some(n) = c.crl_number() {
        v["crl_number"] = n.to_string().into();
    }
    (v, total > max)
}

/// Issuer name (RFC 4514-ish) of an IssuerAndSerialNumber Name SEQUENCE.
pub fn name_from_der(raw: &[u8]) -> String {
    match X509Name::from_der(raw) {
        Ok((_, n)) => name(&n),
        Err(_) => "<unparsable name>".into(),
    }
}

/// Index of the certificate in `ders` that matches an issuer name + serial (both DER contents).
pub fn find_by_issuer_serial(ders: &[Vec<u8>], issuer_raw: &[u8], serial: &[u8]) -> Option<usize> {
    ders.iter().position(|d| {
        X509Certificate::from_der(d).is_ok_and(|(_, c)| {
            c.issuer().as_raw() == issuer_raw
                && util::strip_zeros(c.raw_serial()) == util::strip_zeros(serial)
        })
    })
}

/// Chain links within a bundle: for each certificate, the index of its issuer in the same bundle.
pub fn chain(ders: &[Vec<u8>]) -> Value {
    let names: Vec<_> = ders.iter().map(|d| names(d)).collect();
    let mut links = Vec::new();
    let mut ordered = true;
    for (i, n) in names.iter().enumerate() {
        let Some((subj, iss)) = n else {
            links.push(json!({"index": i, "issuer_index": null}));
            continue;
        };
        let issuer = if subj == iss {
            Some(i)
        } else {
            names
                .iter()
                .position(|m| m.as_ref().is_some_and(|(s, _)| s == iss))
        };
        if i + 1 < names.len() && subj != iss && issuer != Some(i + 1) {
            ordered = false;
        }
        links.push(json!({"index": i, "issuer_index": issuer}));
    }
    json!({"links": links, "leaf_first_order": ordered, "note": NO_VERIFY})
}

/// `true` when `t` (a TLV with INTEGER content) is serial-like.
pub fn serial_hex(t: &Tlv<'_>) -> String {
    util::colon_hex(util::strip_zeros(t.content)).to_ascii_lowercase()
}

/// The SubjectPublicKeyInfo DER of a certificate.
pub fn spki_of(der: &[u8]) -> Option<Vec<u8>> {
    let (_, c) = X509Certificate::from_der(der).ok()?;
    Some(c.public_key().raw.to_vec())
}
