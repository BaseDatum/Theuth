//! Certificates, keys, signatures and a few small binary formats, read-only:
//!
//! * `cert`: X.509 certificates, chains/bundles, CSRs and CRLs in PEM or DER (`.pem .crt .cer .der .csr .crl`).
//! * `key`: public and private keys (PKCS#1/#8, SEC1, SPKI, OpenSSH, RFC 4716); private material is redacted here.
//! * `pkcs7`: CMS SignedData, including JAR signature blocks (`META-INF/*.RSA|DSA|EC`) and `.p7b` bundles.
//! * `pkcs12`: PFX structure; with a password (a `{{secret:…}}` placeholder) PBES2 safes are decrypted in memory.
//! * `provision`: Apple provisioning profiles (CMS around a plist).
//! * `pgp`: OpenPGP packets (keys, user ids, signatures, recipients); never decrypts.
//! * `lnk`: Windows shell links. `torrent`: BitTorrent metainfo with the info-hash.
//!
//! Every format sniffs content (an extension only adds the registry's +30), and nothing verifies a signature or a
//! trust chain: summaries say so.

mod keys;
mod lnk;
mod pem;
mod pgp;
mod pkcs12;
mod pkcs7;
mod provision;
mod torrent;
mod util;
mod x509;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use serde_json::{Value, json};
use std::path::Path;
use util::Tlv;

/// Register every format of this crate.
pub fn register(reg: &mut Registry) {
    for k in [
        Kind::Cert,
        Kind::Key,
        Kind::Pkcs7,
        Kind::Pkcs12,
        Kind::Provision,
        Kind::Pgp,
        Kind::Lnk,
        Kind::Torrent,
    ] {
        reg.add(Box::new(Crypto(k)));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Cert,
    Key,
    Pkcs7,
    Pkcs12,
    Provision,
    Pgp,
    Lnk,
    Torrent,
}

struct Crypto(Kind);

const IQC: &[Op] = &[Op::Inspect, Op::Query, Op::Convert];

static CERT: FormatInfo = FormatInfo {
    id: "cert",
    name: "X.509 certificate / CSR / CRL (PEM or DER)",
    family: "crypto",
    extensions: &["pem", "crt", "cer", "der", "csr", "crl"],
    used_for: "TLS/code-signing certificates and chains: subject, issuer, validity and days left, SANs, key type/size, signature algorithm, extensions, SHA-256/SHA-1 fingerprints, chain order; CSRs and CRLs. Keys in the same PEM are summarised with private material redacted. No trust verification.",
    ops: IQC,
    convert_to: &["pem", "der", "pub"],
};

static KEY: FormatInfo = FormatInfo {
    id: "key",
    name: "Public / private key (PEM, DER, OpenSSH, RFC 4716)",
    family: "crypto",
    extensions: &["key", "pub"],
    used_for: "RSA/EC/Ed25519/DSA keys in PKCS#1, PKCS#8 (incl. encrypted), SEC1, SPKI, OpenSSH and SSH2 formats: algorithm, size, curve, encryption scheme, public key and fingerprints. Private key material is never shown.",
    ops: IQC,
    convert_to: &["pem", "der", "pub"],
};

static PKCS7: FormatInfo = FormatInfo {
    id: "pkcs7",
    name: "PKCS#7 / CMS signature (JAR .RSA/.DSA/.EC, .p7b, .p7s)",
    family: "crypto",
    extensions: &["p7b", "p7c", "p7s", "p7m", "rsa", "dsa", "ec", "spc"],
    used_for: "CMS SignedData: signers (issuer, serial, digest and signature algorithms, signing time), embedded certificate chain, detached or attached content. Signatures are not verified; enveloped content is never decrypted.",
    ops: IQC,
    convert_to: &["pem", "der", "pub"],
};

static PKCS12: FormatInfo = FormatInfo {
    id: "pkcs12",
    name: "PKCS#12 / PFX keystore",
    family: "crypto",
    extensions: &["p12", "pfx"],
    used_for: "PFX keystores: safes, bags, friendly names, MAC and encryption parameters, certificates in clear safes. With `password` (pass a {{secret:NAME}} placeholder, never a literal) PBES2-encrypted certificates and key metadata are listed; key material is never shown.",
    ops: &[Op::Inspect, Op::Convert],
    convert_to: &["pem"],
};

static PROVISION: FormatInfo = FormatInfo {
    id: "provision",
    name: "Apple provisioning profile",
    family: "crypto",
    extensions: &["mobileprovision", "provisionprofile"],
    used_for: "iOS/macOS provisioning profiles: name, type (development/ad hoc/enterprise/app store), team, app id, expiry, device count and UDIDs, entitlements, developer certificates, CMS signer. Not verified.",
    ops: IQC,
    convert_to: &["plist", "json"],
};

static PGP: FormatInfo = FormatInfo {
    id: "pgp",
    name: "OpenPGP keys, signatures and messages (binary or armoured)",
    family: "crypto",
    extensions: &["gpg", "pgp", "asc", "sig"],
    used_for: "OpenPGP packets: keys (fingerprints, key ids, algorithms, sizes, curves, expiry, user ids, subkeys), signatures (issuer, hash, time), encrypted-message recipients. Never decrypts or verifies; secret key material is never shown.",
    ops: &[Op::Inspect, Op::Query],
    convert_to: &[],
};

static LNK: FormatInfo = FormatInfo {
    id: "lnk",
    name: "Windows shortcut (.lnk)",
    family: "misc",
    extensions: &["lnk"],
    used_for: "Windows shell links: target path, arguments, working directory, icon, timestamps, volume label/serial, network share, tracker machine id, extra data blocks. Nothing is resolved or launched.",
    ops: &[Op::Inspect],
    convert_to: &[],
};

static TORRENT: FormatInfo = FormatInfo {
    id: "torrent",
    name: "BitTorrent metainfo (.torrent)",
    family: "misc",
    extensions: &["torrent"],
    used_for: "Torrent files: name, info-hash (v1 SHA-1, v2 SHA-256) and magnet link, total size, file list, piece length/count, trackers, web seeds, private flag, creator.",
    ops: IQC,
    convert_to: &["csv"],
};

const CERT_LABELS: &[&str] = &[
    "CERTIFICATE",
    "X509 CERTIFICATE",
    "TRUSTED CERTIFICATE",
    "CERTIFICATE REQUEST",
    "NEW CERTIFICATE REQUEST",
    "X509 CRL",
];
const KEY_LABELS: &[&str] = &[
    "PRIVATE KEY",
    "RSA PRIVATE KEY",
    "EC PRIVATE KEY",
    "DSA PRIVATE KEY",
    "ENCRYPTED PRIVATE KEY",
    "PUBLIC KEY",
    "RSA PUBLIC KEY",
    "OPENSSH PRIVATE KEY",
    "EC PARAMETERS",
    "DH PARAMETERS",
];
const P7_LABELS: &[&str] = &["PKCS7", "CMS", "PKCS #7 SIGNED DATA"];

fn has(head: &[u8], needle: &[u8]) -> bool {
    head.windows(needle.len()).any(|w| w == needle)
}

/// What a DER head is, for sniffing.
fn der_sniff(head: &[u8]) -> Option<Kind> {
    if head.first() != Some(&0x30) {
        return None;
    }
    let (t, _) = Tlv::parse_lenient(head).ok()?;
    if pkcs12::sniff(&t) {
        return Some(Kind::Pkcs12);
    }
    if let Some(ct) = pkcs7::content_type(&t) {
        if ct == pkcs7::SIGNED_DATA && (has(head, b"<plist") || has(head, b"<?xml")) {
            return Some(Kind::Provision);
        }
        if ct.starts_with("1.2.840.113549.1.7.") {
            return Some(Kind::Pkcs7);
        }
        return None;
    }
    if x509::classify(&t).is_some() {
        return Some(Kind::Cert);
    }
    keys::classify(&t).map(|_| Kind::Key)
}

fn text_head(head: &[u8]) -> Option<&str> {
    // Text formats here are ASCII; tolerate a cut multi-byte char at the 8 KiB boundary.
    match std::str::from_utf8(head) {
        Ok(s) => Some(s),
        Err(e) if e.valid_up_to() + 4 >= head.len() => {
            std::str::from_utf8(&head[..e.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

fn sniff_kind(head: &[u8]) -> Option<(Kind, u8)> {
    if head.starts_with(&lnk::MAGIC) {
        return Some((Kind::Lnk, 100));
    }
    if let Some(k) = der_sniff(head) {
        let score = match k {
            Kind::Provision => 100,
            Kind::Key => 80,
            _ => 95,
        };
        return Some((k, score));
    }
    match torrent::sniff(head) {
        0 => {}
        s => return Some((Kind::Torrent, s)),
    }
    if let Some(text) = text_head(head) {
        if text.contains("-----BEGIN PGP ") {
            return Some((Kind::Pgp, 100));
        }
        if let Some(label) = pem::first_label(head) {
            let l = label.as_str();
            if CERT_LABELS.contains(&l) {
                return Some((Kind::Cert, 100));
            }
            if KEY_LABELS.contains(&l) {
                return Some((Kind::Key, 100));
            }
            if P7_LABELS.contains(&l) {
                return Some((Kind::Pkcs7, 100));
            }
        }
        if text.contains("---- BEGIN SSH2 PUBLIC KEY ----")
            || text.lines().take(50).any(|l| {
                l.split_whitespace().take(8).any(keys::is_ssh_type)
                    && !keys::ssh_public_lines(l, 1).is_empty()
            })
        {
            return Some((Kind::Key, 100));
        }
    }
    if pgp::sniff_binary(head) {
        return Some((Kind::Pgp, 70));
    }
    None
}

fn bad(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(e.to_string())
}

// ------------------------------------------------------------------ PEM / DER / SSH describe (cert, key, pkcs7)

/// Something exportable from a described file.
struct Item {
    label: &'static str,
    der: Option<Vec<u8>>,
    spki: Option<Vec<u8>>,
}

struct Described {
    encoding: &'static str,
    items: Vec<Value>,
    exports: Vec<Item>,
    errors: Vec<String>,
    truncated: bool,
}

fn item_from_der(der: &[u8], full: bool, max: usize) -> (Value, Item, bool) {
    let none = Item {
        label: "",
        der: None,
        spki: None,
    };
    let (t, rest) = match Tlv::parse(der) {
        Ok(x) => x,
        Err(e) => return (json!({"error": format!("not DER: {e}")}), none, false),
    };
    let mut v;
    let mut item = none;
    let mut truncated = false;
    if pkcs12::sniff(&t) {
        v = pkcs12::walk(
            &t,
            None,
            max,
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .0;
    } else if let Some(ct) = pkcs7::content_type(&t) {
        let _ = ct;
        match pkcs7::content_info(&t, max) {
            Ok(s) => {
                v = s.summary;
                item = Item {
                    label: "PKCS7",
                    der: Some(t.raw.to_vec()),
                    spki: None,
                };
            }
            Err(e) => v = json!({"kind": "pkcs7", "error": e}),
        }
    } else if let Some(k) = x509::classify(&t) {
        match k {
            x509::Signed::Cert => {
                v = x509::cert(t.raw, full);
                let spki = x509::spki_of(t.raw);
                item = Item {
                    label: "CERTIFICATE",
                    der: Some(t.raw.to_vec()),
                    spki,
                };
            }
            x509::Signed::Csr => {
                v = x509::csr(t.raw);
                item = Item {
                    label: "CERTIFICATE REQUEST",
                    der: Some(t.raw.to_vec()),
                    spki: None,
                };
            }
            x509::Signed::Crl => {
                let (c, cut) = x509::crl(t.raw, max);
                v = c;
                truncated = cut;
                item = Item {
                    label: "X509 CRL",
                    der: Some(t.raw.to_vec()),
                    spki: None,
                };
            }
        }
    } else if let Some(k) = keys::classify(&t) {
        let key = keys::describe(k, &t);
        v = key.summary;
        let public = matches!(k, keys::DerKey::Spki | keys::DerKey::Pkcs1Public);
        item = Item {
            label: if public { "PUBLIC KEY" } else { "" },
            der: public.then(|| key.spki.clone()).flatten(),
            spki: key.spki,
        };
    } else {
        v = json!({"error": "unrecognised DER structure (not a certificate, CSR, CRL, key, PKCS#7 or PKCS#12)"});
    }
    if !rest.is_empty() {
        v["trailing_bytes"] = rest.len().into();
    }
    (v, item, truncated)
}

fn pem_item(b: &pem::Block, full: bool, max: usize) -> (Value, Item, bool) {
    let label = b.label.as_str();
    let encrypted_legacy = b
        .headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("Proc-Type") && v.contains("ENCRYPTED"));
    let (mut v, item, cut) = if encrypted_legacy {
        (
            keys::legacy_encrypted(label, &b.headers),
            Item {
                label: "",
                der: None,
                spki: None,
            },
            false,
        )
    } else if label == "OPENSSH PRIVATE KEY" {
        (
            keys::openssh_private(&b.der),
            Item {
                label: "",
                der: None,
                spki: None,
            },
            false,
        )
    } else if label == "EC PARAMETERS" {
        let curve = Tlv::parse(&b.der)
            .ok()
            .filter(|(t, _)| t.is(util::UNIVERSAL, util::T_OID))
            .map(|(t, _)| util::oid_name(t.content));
        (
            json!({"kind": "ec parameters", "curve": curve}),
            Item {
                label: "",
                der: None,
                spki: None,
            },
            false,
        )
    } else if label == "DH PARAMETERS" {
        let bits = Tlv::parse(&b.der)
            .ok()
            .and_then(|(t, _)| t.child(0))
            .map(|p| util::int_bits(p.content));
        (
            json!({"kind": "dh parameters", "bits": bits}),
            Item {
                label: "",
                der: None,
                spki: None,
            },
            false,
        )
    } else if CERT_LABELS.contains(&label)
        || KEY_LABELS.contains(&label)
        || P7_LABELS.contains(&label)
    {
        item_from_der(&b.der, full, max)
    } else {
        (
            json!({"kind": "unknown PEM block", "bytes": b.der.len()}),
            Item {
                label: "",
                der: None,
                spki: None,
            },
            false,
        )
    };
    v["pem_label"] = label.into();
    v["line"] = b.line.into();
    (v, item, cut)
}

fn describe(ctx: &Ctx, path: &Path, full: bool) -> Result<Described, FmtError> {
    let bytes = util::read_capped(path)?;
    let max = ctx.max_rows;
    let mut d = Described {
        encoding: "DER",
        items: Vec::new(),
        exports: Vec::new(),
        errors: Vec::new(),
        truncated: false,
    };
    let text = std::str::from_utf8(&bytes).ok();
    if let Some(text) = text.filter(|t| t.contains("-----BEGIN ")) {
        d.encoding = "PEM";
        let (blocks, errors) = pem::parse(text, 100_000);
        d.errors = errors;
        for b in &blocks {
            ctx.check_deadline()?;
            if d.items.len() >= max {
                d.truncated = true;
                break;
            }
            let (v, item, cut) = pem_item(b, full, max);
            d.truncated |= cut;
            d.items.push(v);
            d.exports.push(item);
        }
        if blocks.is_empty() && d.errors.is_empty() {
            d.errors.push("no complete PEM block".into());
        }
        return Ok(d);
    }
    if let Some(text) = text {
        let mut keys = keys::ssh2_public(text);
        if keys.is_empty() {
            keys = keys::ssh_public_lines(text, max + 1);
        }
        if !keys.is_empty() {
            d.encoding = "OpenSSH";
            d.truncated = util::cap_rows(&mut keys, max);
            d.exports = keys
                .iter()
                .map(|_| Item {
                    label: "",
                    der: None,
                    spki: None,
                })
                .collect();
            d.items = keys;
            return Ok(d);
        }
    }
    let mut rest: &[u8] = &bytes;
    // DER: usually one object; concatenated DER certificates are walked too.
    while !rest.is_empty() && d.items.len() < max {
        ctx.check_deadline()?;
        let (one, next) = match Tlv::parse(rest) {
            Ok((t, next)) => (t.raw, next),
            Err(e) => {
                if d.items.is_empty() {
                    return Err(bad(format!("neither PEM, OpenSSH nor DER: {e}")));
                }
                d.errors
                    .push(format!("{} trailing bytes are not DER", rest.len()));
                break;
            }
        };
        let (mut v, item, cut) = item_from_der(one, full, max);
        if let Some(o) = v.as_object_mut() {
            o.remove("trailing_bytes");
        }
        d.truncated |= cut;
        d.items.push(v);
        d.exports.push(item);
        rest = next;
    }
    if !rest.is_empty() && d.items.len() >= max {
        d.truncated = true;
    }
    Ok(d)
}

fn bundle_summary(d: Described, kind: Kind) -> OpResult {
    let mut s = json!({"format": if kind == Kind::Key { "key" } else if kind == Kind::Pkcs7 { "pkcs7" } else { "cert" }, "encoding": d.encoding, "count": d.items.len()});
    let certs: Vec<Vec<u8>> = d
        .exports
        .iter()
        .filter(|i| i.label == "CERTIFICATE")
        .filter_map(|i| i.der.clone())
        .collect();
    if certs.len() > 1 {
        s["chain"] = x509::chain(&certs);
    }
    let mut kinds: Vec<String> = Vec::new();
    for i in &d.items {
        if let Some(k) = i.get("kind").and_then(Value::as_str)
            && !kinds.iter().any(|x| x == k)
        {
            kinds.push(k.to_string());
        }
    }
    s["contains"] = kinds.into();
    if d.items
        .iter()
        .any(|i| i.get("private").and_then(Value::as_bool) == Some(true))
    {
        s["warning"] = "This file holds a PRIVATE KEY. Its material is redacted here; do not paste or upload the file.".into();
    }
    s["items"] = d.items.into();
    if !d.errors.is_empty() {
        s["errors"] = d.errors.into();
    }
    s["note"] = x509::NO_VERIFY.into();
    OpResult {
        summary: s,
        outputs: Vec::new(),
        truncated: d.truncated,
    }
}

fn index_arg(args: &Value) -> Result<Option<usize>, FmtError> {
    match args.get("index") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|i| Some(i as usize))
            .ok_or_else(|| FmtError::Args("`index` must be a non-negative integer".into())),
    }
}

fn write_text(ctx: &Ctx, path: &Path, ext: &str, body: &[u8]) -> Result<Output, FmtError> {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("out");
    let out = ctx.out_path(stem, ext);
    std::fs::write(&out, body)?;
    Ok(Output::file(out))
}

fn convert_bundle(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let d = describe(ctx, path, false)?;
    let index = index_arg(args)?;
    let pick = |i: usize| index.is_none_or(|x| x == i);
    let skipped_private = d
        .items
        .iter()
        .filter(|i| i.get("private").and_then(Value::as_bool) == Some(true))
        .count();
    let (body, ext, n) = match to {
        "pem" => {
            let mut s = String::new();
            let mut n = 0;
            for (i, it) in d.exports.iter().enumerate().filter(|(i, _)| pick(*i)) {
                if let (Some(der), false) = (&it.der, it.label.is_empty()) {
                    s.push_str(&pem::encode(it.label, der));
                    n += 1;
                }
                let _ = i;
            }
            (s.into_bytes(), "pem", n)
        }
        "pub" => {
            let mut s = String::new();
            let mut n = 0;
            for (_, it) in d.exports.iter().enumerate().filter(|(i, _)| pick(*i)) {
                if let Some(spki) = &it.spki {
                    s.push_str(&pem::encode("PUBLIC KEY", spki));
                    n += 1;
                }
            }
            (s.into_bytes(), "pub.pem", n)
        }
        "der" => {
            let cands: Vec<_> = d
                .exports
                .iter()
                .enumerate()
                .filter(|(i, it)| pick(*i) && it.der.is_some() && !it.label.is_empty())
                .collect();
            let Some((_, it)) = cands.first() else {
                return Err(FmtError::Unsupported(
                    "nothing exportable as DER (private keys are never exported)".into(),
                ));
            };
            if cands.len() > 1 {
                return Err(FmtError::Args(format!(
                    "{} exportable items; pass `index` to pick one",
                    cands.len()
                )));
            }
            (it.der.clone().unwrap_or_default(), "der", 1)
        }
        other => {
            return Err(FmtError::Unsupported(format!(
                "convert to {other:?}; use pem, der or pub"
            )));
        }
    };
    if n == 0 {
        return Err(FmtError::Unsupported("nothing to export (private keys are never exported; pub needs a certificate or a key whose public half is stored)".into()));
    }
    let out = write_text(ctx, path, ext, &body)?;
    let mut s = json!({"written": out.path.display().to_string(), "items": n});
    if skipped_private > 0 {
        s["private_keys_skipped"] = skipped_private.into();
    }
    Ok(OpResult {
        summary: s,
        outputs: vec![out],
        truncated: false,
    })
}

// ------------------------------------------------------------------ Format

fn schema(props: Value) -> Value {
    json!({"type": "object", "properties": props, "additionalProperties": false})
}

impl Format for Crypto {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            Kind::Cert => &CERT,
            Kind::Key => &KEY,
            Kind::Pkcs7 => &PKCS7,
            Kind::Pkcs12 => &PKCS12,
            Kind::Provision => &PROVISION,
            Kind::Pgp => &PGP,
            Kind::Lnk => &LNK,
            Kind::Torrent => &TORRENT,
        }
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match sniff_kind(head) {
            Some((k, s)) if k == self.0 => s,
            // A provisioning profile is also valid PKCS#7, a PEM bundle is both cert and key.
            Some((Kind::Provision, _)) if self.0 == Kind::Pkcs7 => 60,
            Some((Kind::Key, _)) if self.0 == Kind::Cert && head.starts_with(b"-----") => 50,
            Some((Kind::Cert, _)) if self.0 == Kind::Key && head.starts_with(b"-----") => 50,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let index = json!({"type": "integer", "minimum": 0, "description": "Item index (from inspect `items`); default all."});
        match (self.0, op) {
            (Kind::Cert | Kind::Key | Kind::Pkcs7, Op::Inspect) => schema(
                json!({"full": {"type": "boolean", "default": false, "description": "Every extension with its value (AIA, CRL DPs, policies, SCTs)."}}),
            ),
            (Kind::Cert | Kind::Key | Kind::Pkcs7, Op::Query) => schema(json!({"index": index})),
            (Kind::Cert | Kind::Key | Kind::Pkcs7, Op::Convert) => schema(json!({"index": index})),
            (Kind::Pkcs12, _) => schema(
                json!({"password": {"type": "string", "description": "PFX password. Pass a {{secret:NAME}} placeholder (ask the user with secret_request), never a literal. Without it only clear safes are listed."}}),
            ),
            (Kind::Provision, Op::Query) => schema(
                json!({"what": {"type": "string", "enum": ["devices", "entitlements", "plist"], "default": "devices", "description": "devices: provisioned UDIDs; entitlements: the full entitlements dict; plist: the whole payload as JSON."}, "offset": {"type": "integer", "default": 0}}),
            ),
            (Kind::Pgp, Op::Query) => schema(
                json!({"offset": {"type": "integer", "default": 0, "description": "First packet."}, "tag": {"type": "integer", "description": "Only packets with this tag (2 signature, 6 public key, 13 user id, 14 subkey, …)."}}),
            ),
            (Kind::Torrent, Op::Query) => schema(
                json!({"contains": {"type": "string", "description": "Case-insensitive substring of the file path."}, "offset": {"type": "integer", "default": 0}, "sort": {"type": "string", "enum": ["path", "size"], "default": "path"}}),
            ),
            _ => schema(json!({})),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        match self.0 {
            Kind::Cert | Kind::Key | Kind::Pkcs7 => {
                let full = args.get("full").and_then(Value::as_bool).unwrap_or(false);
                Ok(bundle_summary(describe(ctx, path, full)?, self.0))
            }
            Kind::Pkcs12 => {
                let bytes = util::read_capped(path)?;
                let pw = args.get("password").and_then(Value::as_str);
                if pw.is_some_and(|p| p.contains("{{secret:")) {
                    return Err(FmtError::Args(
                        "the password placeholder was not expanded (no secret vault in this build)"
                            .into(),
                    ));
                }
                let (t, _) = Tlv::parse(&bytes).map_err(bad)?;
                if !pkcs12::sniff(&t) {
                    return Err(bad("not a PKCS#12 PFX"));
                }
                let (mut s, _) = pkcs12::walk(&t, pw, ctx.max_rows, ctx.deadline);
                s["format"] = "pkcs12".into();
                let truncated =
                    s["certificate_count"].as_u64().unwrap_or(0) as usize > ctx.max_rows;
                Ok(OpResult {
                    summary: s,
                    outputs: Vec::new(),
                    truncated,
                })
            }
            Kind::Provision => {
                let bytes = util::read_capped(path)?;
                let mut p = provision::describe(&bytes, ctx.max_rows).map_err(bad)?;
                p.summary["format"] = "provision".into();
                Ok(OpResult {
                    summary: p.summary,
                    outputs: Vec::new(),
                    truncated: false,
                })
            }
            Kind::Pgp => {
                let (parsed, armored) = pgp_load(ctx, path, ctx.max_rows.max(2000))?;
                let mut s = json!({"format": "pgp", "kind": parsed.kind, "armored": armored, "packet_count": parsed.packets.len()});
                let mut keys = parsed.keys;
                let cut = util::cap_rows(&mut keys, ctx.max_rows);
                if !keys.is_empty() {
                    s["keys"] = keys.into();
                } else {
                    let mut p = parsed.packets;
                    util::cap_rows(&mut p, ctx.max_rows.min(50));
                    s["packets"] = p.into();
                }
                if parsed.kind == "secret key" {
                    s["warning"] = "This file holds OpenPGP SECRET keys. Their material is redacted here; do not paste or upload the file.".into();
                }
                s["note"] =
                    "Packets are listed only: nothing is decrypted, decompressed or verified."
                        .into();
                Ok(OpResult {
                    summary: s,
                    outputs: Vec::new(),
                    truncated: cut || parsed.truncated,
                })
            }
            Kind::Lnk => {
                let bytes = util::read_capped(path)?;
                let mut s = lnk::describe(&bytes).map_err(bad)?;
                s["format"] = "lnk".into();
                Ok(OpResult {
                    summary: s,
                    outputs: Vec::new(),
                    truncated: false,
                })
            }
            Kind::Torrent => {
                let bytes = util::read_capped(path)?;
                let t = torrent::describe(&bytes).map_err(bad)?;
                let mut s = t.summary;
                s["format"] = "torrent".into();
                let n = ctx.max_rows.min(50);
                s["files"] = t
                    .files
                    .iter()
                    .take(n)
                    .map(|(p, l)| json!({"path": p, "size": l}))
                    .collect::<Vec<_>>()
                    .into();
                if t.files.len() > n {
                    s["files_note"] = format!(
                        "first {n} of {} files; file_query lists them all",
                        t.files.len()
                    )
                    .into();
                }
                Ok(OpResult {
                    summary: s,
                    outputs: Vec::new(),
                    truncated: t.files.len() > n,
                })
            }
        }
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        match self.0 {
            Kind::Cert | Kind::Key | Kind::Pkcs7 => {
                let mut d = describe(ctx, path, true)?;
                match index_arg(args)? {
                    Some(i) => {
                        let item = d.items.get(i).cloned().ok_or_else(|| {
                            FmtError::Args(format!("index {i} out of range (0..{})", d.items.len()))
                        })?;
                        Ok(OpResult {
                            summary: json!({"index": i, "item": item}),
                            outputs: Vec::new(),
                            truncated: false,
                        })
                    }
                    None => {
                        d.items.drain(..offset.min(d.items.len()));
                        Ok(bundle_summary(d, self.0))
                    }
                }
            }
            Kind::Provision => {
                let bytes = util::read_capped(path)?;
                let p = provision::describe(&bytes, ctx.max_rows).map_err(bad)?;
                let what = args
                    .get("what")
                    .and_then(Value::as_str)
                    .unwrap_or("devices");
                let pl = plist::Value::from_reader(std::io::Cursor::new(&p.plist)).map_err(bad)?;
                let to_json = |v: &plist::Value| serde_json::to_value(v).unwrap_or(Value::Null);
                let summary = match what {
                    "devices" => {
                        let all = provision::devices(&p.plist);
                        let rows: Vec<_> = all
                            .iter()
                            .skip(offset)
                            .take(ctx.max_rows)
                            .cloned()
                            .collect();
                        let cut = offset + rows.len() < all.len();
                        return Ok(OpResult {
                            summary: json!({"total": all.len(), "offset": offset, "devices": rows}),
                            outputs: Vec::new(),
                            truncated: cut,
                        });
                    }
                    "entitlements" => {
                        json!({"entitlements": pl.as_dictionary().and_then(|d| d.get("Entitlements")).map(to_json)})
                    }
                    "plist" => {
                        let mut v = to_json(&pl);
                        if let Some(o) = v.as_object_mut() {
                            o.insert(
                                "DeveloperCertificates".into(),
                                json!(format!(
                                    "{} certificates (see inspect)",
                                    p.summary["developer_certificates"]
                                        .as_array()
                                        .map_or(0, Vec::len)
                                )),
                            );
                        }
                        v
                    }
                    other => return Err(FmtError::Args(format!("unknown `what` {other:?}"))),
                };
                Ok(OpResult {
                    summary,
                    outputs: Vec::new(),
                    truncated: false,
                })
            }
            Kind::Pgp => {
                let (parsed, _) = pgp_load(ctx, path, offset + ctx.max_rows)?;
                let tag = args.get("tag").and_then(Value::as_u64);
                let rows: Vec<Value> = parsed
                    .packets
                    .into_iter()
                    .enumerate()
                    .filter(|(_, p)| tag.is_none_or(|t| p["tag"].as_u64() == Some(t)))
                    .skip(offset)
                    .take(ctx.max_rows)
                    .map(|(i, mut p)| {
                        p["index"] = i.into();
                        p
                    })
                    .collect();
                Ok(OpResult {
                    summary: json!({"offset": offset, "packets": rows}),
                    outputs: Vec::new(),
                    truncated: parsed.truncated,
                })
            }
            Kind::Torrent => {
                let bytes = util::read_capped(path)?;
                let mut t = torrent::describe(&bytes).map_err(bad)?;
                if let Some(c) = args.get("contains").and_then(Value::as_str) {
                    let c = c.to_lowercase();
                    t.files.retain(|(p, _)| p.to_lowercase().contains(&c));
                }
                if args.get("sort").and_then(Value::as_str) == Some("size") {
                    t.files.sort_by_key(|f| std::cmp::Reverse(f.1));
                } else {
                    t.files.sort();
                }
                let total = t.files.len();
                let rows: Vec<_> = t
                    .files
                    .iter()
                    .skip(offset)
                    .take(ctx.max_rows)
                    .map(|(p, l)| json!({"path": p, "size": l}))
                    .collect();
                let cut = offset + rows.len() < total;
                Ok(OpResult {
                    summary: json!({"matched": total, "offset": offset, "files": rows}),
                    outputs: Vec::new(),
                    truncated: cut,
                })
            }
            _ => Err(FmtError::Unsupported("query".into())),
        }
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let to = to.to_ascii_lowercase();
        match self.0 {
            Kind::Cert | Kind::Key | Kind::Pkcs7 => convert_bundle(ctx, path, &to, args),
            Kind::Pkcs12 if to == "pem" => {
                let bytes = util::read_capped(path)?;
                let (t, _) = Tlv::parse(&bytes).map_err(bad)?;
                if !pkcs12::sniff(&t) {
                    return Err(bad("not a PKCS#12 PFX"));
                }
                let (_, certs) = pkcs12::walk(
                    &t,
                    args.get("password").and_then(Value::as_str),
                    ctx.max_rows,
                    ctx.deadline,
                );
                if certs.is_empty() {
                    return Err(FmtError::Unsupported(
                        "no certificates visible (encrypted safes need `password`)".into(),
                    ));
                }
                let body: String = certs
                    .iter()
                    .map(|c| pem::encode("CERTIFICATE", c))
                    .collect();
                let out = write_text(ctx, path, "pem", body.as_bytes())?;
                Ok(OpResult {
                    summary: json!({"written": out.path.display().to_string(), "certificates": certs.len(), "private_keys": "never exported"}),
                    outputs: vec![out],
                    truncated: false,
                })
            }
            Kind::Provision if to == "plist" || to == "json" => {
                let bytes = util::read_capped(path)?;
                let p = provision::describe(&bytes, ctx.max_rows).map_err(bad)?;
                let body = if to == "plist" {
                    p.plist
                } else {
                    let pl =
                        plist::Value::from_reader(std::io::Cursor::new(&p.plist)).map_err(bad)?;
                    serde_json::to_vec_pretty(&pl).map_err(bad)?
                };
                let out = write_text(ctx, path, &to, &body)?;
                Ok(OpResult {
                    summary: json!({"written": out.path.display().to_string(), "bytes": body.len()}),
                    outputs: vec![out],
                    truncated: false,
                })
            }
            Kind::Torrent if to == "csv" => {
                let bytes = util::read_capped(path)?;
                let t = torrent::describe(&bytes).map_err(bad)?;
                let mut s = String::from("path,size\n");
                for (p, l) in &t.files {
                    let q = p.replace('"', "\"\"");
                    s.push_str(&format!("\"{q}\",{l}\n"));
                }
                let out = write_text(ctx, path, "csv", s.as_bytes())?;
                Ok(OpResult {
                    summary: json!({"written": out.path.display().to_string(), "rows": t.files.len()}),
                    outputs: vec![out],
                    truncated: false,
                })
            }
            _ => Err(FmtError::Unsupported(format!(
                "convert to {to:?}; supported: {}",
                self.info().convert_to.join(", ")
            ))),
        }
    }
}

fn pgp_load(ctx: &Ctx, path: &Path, max_packets: usize) -> Result<(pgp::Parsed, bool), FmtError> {
    let bytes = util::read_capped(path)?;
    let text = std::str::from_utf8(&bytes)
        .ok()
        .filter(|t| t.contains("-----BEGIN PGP "));
    if let Some(text) = text {
        let blocks = pgp::dearmor(text);
        if blocks.is_empty() {
            return Err(bad("armour found but no block decoded"));
        }
        let mut all = pgp::Parsed {
            packets: Vec::new(),
            keys: Vec::new(),
            kind: "OpenPGP data",
            truncated: false,
        };
        for (kind, bin) in blocks {
            if kind == "SIGNED MESSAGE" {
                all.kind = "cleartext signed message";
                continue;
            }
            let p = pgp::parse(&bin, max_packets, ctx.deadline);
            if all.kind == "OpenPGP data" {
                all.kind = p.kind;
            }
            all.packets.extend(p.packets);
            all.keys.extend(p.keys);
            all.truncated |= p.truncated;
        }
        return Ok((all, true));
    }
    if !pgp::sniff_binary(&bytes) {
        return Err(bad(
            "not OpenPGP data (no armour and no valid first packet)",
        ));
    }
    Ok((pgp::parse(&bytes, max_packets, ctx.deadline), false))
}
