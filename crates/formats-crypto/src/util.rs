//! Shared helpers: a bounded BER/DER TLV walker (definite and indefinite lengths), OID names, time formatting,
//! fingerprints and a capped whole-file read.

use formats::FmtError;
use sha2::Digest;
use std::borrow::Cow;
use std::path::Path;
use x509_parser::der_parser::oid::Oid;

/// Largest file any format here reads whole.
pub const MAX_FILE: u64 = 64 << 20;

/// Read `path` whole, refusing anything over `MAX_FILE`.
pub fn read_capped(path: &Path) -> Result<Vec<u8>, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_FILE {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; the limit for this format is {MAX_FILE}"
        )));
    }
    Ok(std::fs::read(path)?)
}

pub const UNIVERSAL: u8 = 0;
pub const CONTEXT: u8 = 2;

pub const T_INT: u32 = 2;
pub const T_BITSTR: u32 = 3;
pub const T_OCTETS: u32 = 4;
pub const T_OID: u32 = 6;
pub const T_SEQ: u32 = 16;
pub const T_SET: u32 = 17;

/// One BER TLV. For an indefinite length, `content` excludes the end-of-contents octets.
#[derive(Clone, Copy, Debug)]
pub struct Tlv<'a> {
    pub class: u8,
    pub constructed: bool,
    pub tag: u32,
    pub content: &'a [u8],
    /// The whole encoding (header + content [+ EOC]); for a lenient parse, what was available.
    pub raw: &'a [u8],
}

const MAX_DEPTH: u32 = 48;

impl<'a> Tlv<'a> {
    /// Parse one TLV from the start of `input`; returns it and the remaining bytes.
    pub fn parse(input: &'a [u8]) -> Result<(Tlv<'a>, &'a [u8]), String> {
        parse_at(input, false, 0)
    }

    /// Like `parse`, but a length running past the input is cut to what is there (for sniffing an 8 KiB head).
    pub fn parse_lenient(input: &'a [u8]) -> Result<(Tlv<'a>, &'a [u8]), String> {
        parse_at(input, true, 0)
    }

    /// Children of a constructed TLV (stops at the first malformed or EOC child).
    pub fn children(&self) -> Children<'a> {
        Children {
            rest: if self.constructed { self.content } else { &[] },
            lenient: false,
        }
    }

    /// Children, tolerating a truncated last child.
    pub fn children_lenient(&self) -> Children<'a> {
        Children {
            rest: if self.constructed { self.content } else { &[] },
            lenient: true,
        }
    }

    pub fn is(&self, class: u8, tag: u32) -> bool {
        self.class == class && self.tag == tag
    }

    pub fn is_seq(&self) -> bool {
        self.is(UNIVERSAL, T_SEQ) && self.constructed
    }

    /// The `n`th child.
    pub fn child(&self, n: usize) -> Option<Tlv<'a>> {
        self.children().nth(n)
    }

    /// Content of an OCTET STRING, concatenating the segments of a constructed (BER) one.
    pub fn octets(&self) -> Cow<'a, [u8]> {
        if !self.constructed {
            return Cow::Borrowed(self.content);
        }
        let mut out = Vec::new();
        collect_octets(self, &mut out, 0);
        Cow::Owned(out)
    }
}

fn collect_octets(t: &Tlv<'_>, out: &mut Vec<u8>, depth: u32) {
    if depth > MAX_DEPTH {
        return;
    }
    for c in t.children() {
        if c.constructed {
            collect_octets(&c, out, depth + 1);
        } else {
            out.extend_from_slice(c.content);
        }
    }
}

pub struct Children<'a> {
    rest: &'a [u8],
    lenient: bool,
}

impl<'a> Iterator for Children<'a> {
    type Item = Tlv<'a>;
    fn next(&mut self) -> Option<Tlv<'a>> {
        if self.rest.len() < 2 || self.rest[0] == 0 && self.rest[1] == 0 {
            return None;
        }
        match parse_at(self.rest, self.lenient, 0) {
            Ok((t, rest)) => {
                self.rest = rest;
                Some(t)
            }
            Err(_) => {
                self.rest = &[];
                None
            }
        }
    }
}

fn parse_at(input: &[u8], lenient: bool, depth: u32) -> Result<(Tlv<'_>, &[u8]), String> {
    if depth > MAX_DEPTH {
        return Err("ASN.1 nesting too deep".into());
    }
    let first = *input.first().ok_or("empty input")?;
    let class = first >> 6;
    let constructed = first & 0x20 != 0;
    let mut i = 1;
    let mut tag = u32::from(first & 0x1f);
    if tag == 0x1f {
        tag = 0;
        loop {
            let b = *input.get(i).ok_or("truncated tag")?;
            i += 1;
            if tag > (u32::MAX >> 7) {
                return Err("tag too large".into());
            }
            tag = (tag << 7) | u32::from(b & 0x7f);
            if b & 0x80 == 0 {
                break;
            }
        }
    }
    let lb = *input.get(i).ok_or("truncated length")?;
    i += 1;
    if lb == 0x80 {
        if !constructed {
            return Err("indefinite length on a primitive".into());
        }
        // Indefinite: walk children until the EOC.
        let start = i;
        let mut pos = i;
        loop {
            if pos + 2 > input.len() {
                if lenient {
                    return Ok((
                        Tlv {
                            class,
                            constructed,
                            tag,
                            content: &input[start..],
                            raw: input,
                        },
                        &[],
                    ));
                }
                return Err("missing end-of-contents".into());
            }
            if input[pos] == 0 && input[pos + 1] == 0 {
                let t = Tlv {
                    class,
                    constructed,
                    tag,
                    content: &input[start..pos],
                    raw: &input[..pos + 2],
                };
                return Ok((t, &input[pos + 2..]));
            }
            match parse_at(&input[pos..], lenient, depth + 1) {
                Ok((_, rest)) => pos = input.len() - rest.len(),
                Err(e) if lenient => {
                    let _ = e;
                    return Ok((
                        Tlv {
                            class,
                            constructed,
                            tag,
                            content: &input[start..],
                            raw: input,
                        },
                        &[],
                    ));
                }
                Err(e) => return Err(e),
            }
        }
    }
    let len = if lb & 0x80 == 0 {
        usize::from(lb)
    } else {
        let n = usize::from(lb & 0x7f);
        if n > 4 {
            return Err("length too large".into());
        }
        let mut l = 0usize;
        for _ in 0..n {
            l = (l << 8) | usize::from(*input.get(i).ok_or("truncated length")?);
            i += 1;
        }
        l
    };
    let end = i.checked_add(len).ok_or("length overflow")?;
    if end > input.len() {
        if lenient {
            return Ok((
                Tlv {
                    class,
                    constructed,
                    tag,
                    content: &input[i..],
                    raw: input,
                },
                &[],
            ));
        }
        return Err(format!("length {len} runs past the end of the data"));
    }
    Ok((
        Tlv {
            class,
            constructed,
            tag,
            content: &input[i..end],
            raw: &input[..end],
        },
        &input[end..],
    ))
}

/// A DER TLV with a short-form tag byte.
pub fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    let n = content.len();
    if n < 0x80 {
        v.push(n as u8);
    } else {
        let bytes = n.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        v.push(0x80 | (bytes.len() - skip) as u8);
        v.extend_from_slice(&bytes[skip..]);
    }
    v.extend_from_slice(content);
    v
}

/// Dotted OID string from DER content bytes.
pub fn oid_str(content: &[u8]) -> String {
    Oid::new(Cow::Borrowed(content)).to_id_string()
}

/// Human name for an OID (our table first, then x509-parser's registry), else the dotted form.
pub fn oid_name(content: &[u8]) -> String {
    let dotted = oid_str(content);
    if let Some(n) = known_oid(&dotted) {
        return n.to_string();
    }
    let oid = Oid::new(Cow::Borrowed(content));
    match x509_parser::objects::oid2sn(&oid, x509_parser::objects::oid_registry()) {
        Ok(n) => n.to_string(),
        Err(_) => dotted,
    }
}

/// Name for a dotted OID, if we know it.
pub fn known_oid(dotted: &str) -> Option<&'static str> {
    Some(match dotted {
        "1.2.840.113549.1.1.1" => "rsaEncryption",
        "1.2.840.10045.2.1" => "ecPublicKey",
        "1.2.840.10040.4.1" => "dsa",
        "1.3.101.110" => "X25519",
        "1.3.101.111" => "X448",
        "1.3.101.112" => "Ed25519",
        "1.3.101.113" => "Ed448",
        "1.2.840.113549.1.1.10" => "RSASSA-PSS",
        "1.2.840.10045.3.1.7" => "P-256 (prime256v1)",
        "1.3.132.0.34" => "P-384 (secp384r1)",
        "1.3.132.0.35" => "P-521 (secp521r1)",
        "1.3.132.0.10" => "secp256k1",
        "1.3.36.3.3.2.8.1.1.7" => "brainpoolP256r1",
        "1.3.36.3.3.2.8.1.1.11" => "brainpoolP384r1",
        "1.3.36.3.3.2.8.1.1.13" => "brainpoolP512r1",
        "1.2.840.113549.1.5.13" => "PBES2",
        "1.2.840.113549.1.5.12" => "PBKDF2",
        "1.2.840.113549.2.7" => "hmacWithSHA1",
        "1.2.840.113549.2.9" => "hmacWithSHA256",
        "1.2.840.113549.2.10" => "hmacWithSHA384",
        "1.2.840.113549.2.11" => "hmacWithSHA512",
        "2.16.840.1.101.3.4.1.2" => "aes-128-cbc",
        "2.16.840.1.101.3.4.1.22" => "aes-192-cbc",
        "2.16.840.1.101.3.4.1.42" => "aes-256-cbc",
        "1.2.840.113549.3.7" => "des-ede3-cbc",
        "1.2.840.113549.1.12.1.3" => "pbeWithSHAAnd3-KeyTripleDES-CBC",
        "1.2.840.113549.1.12.1.6" => "pbeWithSHAAnd40BitRC2-CBC",
        "1.2.840.113549.1.12.1.1" => "pbeWithSHAAnd128BitRC4",
        "1.2.840.113549.1.12.10.1.1" => "keyBag",
        "1.2.840.113549.1.12.10.1.2" => "pkcs8ShroudedKeyBag",
        "1.2.840.113549.1.12.10.1.3" => "certBag",
        "1.2.840.113549.1.12.10.1.4" => "crlBag",
        "1.2.840.113549.1.12.10.1.5" => "secretBag",
        "1.2.840.113549.1.12.10.1.6" => "safeContentsBag",
        "1.2.840.113549.1.9.22.1" => "x509Certificate",
        "1.2.840.113549.1.9.20" => "friendlyName",
        "1.2.840.113549.1.9.21" => "localKeyID",
        "1.2.840.113549.1.7.1" => "data",
        "1.2.840.113549.1.7.2" => "signedData",
        "1.2.840.113549.1.7.3" => "envelopedData",
        "1.2.840.113549.1.7.6" => "encryptedData",
        "1.2.840.113549.1.9.3" => "contentType",
        "1.2.840.113549.1.9.4" => "messageDigest",
        "1.2.840.113549.1.9.5" => "signingTime",
        "1.2.840.113549.1.9.15" => "smimeCapabilities",
        "1.2.840.113549.1.9.16.2.47" => "signingCertificateV2",
        "1.2.840.113549.1.9.16.2.14" => "timeStampToken",
        "1.2.840.113635.100.9.1" => "Apple CMS hash agility",
        "1.2.840.113635.100.9.2" => "Apple CMS hash agility v2",
        "2.16.840.1.101.3.4.2.1" => "sha256",
        "2.16.840.1.101.3.4.2.2" => "sha384",
        "2.16.840.1.101.3.4.2.3" => "sha512",
        "1.3.14.3.2.26" => "sha1",
        "1.2.840.113549.2.5" => "md5",
        _ => return None,
    })
}

/// Bit length of a big-endian unsigned integer (INTEGER content).
pub fn int_bits(content: &[u8]) -> usize {
    let s = strip_zeros(content);
    match s.first() {
        None => 0,
        Some(b) => (s.len() - 1) * 8 + (8 - b.leading_zeros() as usize),
    }
}

pub fn strip_zeros(b: &[u8]) -> &[u8] {
    let n = b.iter().take_while(|x| **x == 0).count();
    &b[n..]
}

/// Small non-negative INTEGER content as u64.
pub fn int_u64(content: &[u8]) -> Option<u64> {
    let s = strip_zeros(content);
    if s.len() > 8 {
        return None;
    }
    Some(s.iter().fold(0u64, |a, b| (a << 8) | u64::from(*b)))
}

/// "AB:CD:…" uppercase hex.
pub fn colon_hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 3);
    for (i, x) in b.iter().enumerate() {
        if i > 0 {
            s.push(':');
        }
        s.push_str(&format!("{x:02X}"));
    }
    s
}

pub fn sha256(b: &[u8]) -> Vec<u8> {
    sha2::Sha256::digest(b).to_vec()
}

pub fn sha1(b: &[u8]) -> Vec<u8> {
    sha1::Sha1::digest(b).to_vec()
}

/// Days from 1970-01-01 to y-m-d (proleptic Gregorian).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// RFC 3339 UTC for a Unix timestamp.
pub fn rfc3339(ts: i64) -> String {
    let days = ts.div_euclid(86400);
    let secs = ts.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// UTCTime / GeneralizedTime content ("YYMMDDHHMMSSZ" / "YYYYMMDDHHMMSSZ") as a Unix timestamp.
pub fn asn1_time(tag: u32, content: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(content).ok()?;
    let s = s.trim_end_matches('Z');
    let (y, rest) = match tag {
        23 => {
            let yy: i64 = s.get(..2)?.parse().ok()?;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, s.get(2..)?)
        }
        24 => (s.get(..4)?.parse().ok()?, s.get(4..)?),
        _ => return None,
    };
    let p = |r: std::ops::Range<usize>| -> Option<u32> { rest.get(r)?.parse().ok() };
    let (mo, d, h, mi) = (p(0..2)?, p(2..4)?, p(4..6)?, p(6..8)?);
    let sec = p(8..10).unwrap_or(0);
    Some(days_from_civil(y, mo, d) * 86400 + i64::from(h * 3600 + mi * 60 + sec))
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Text of an ASN.1 string type (UTF8, Printable, IA5, T61, BMP).
pub fn asn1_string(t: &Tlv<'_>) -> Option<String> {
    match t.tag {
        12 | 19 | 20 | 22 | 26 => Some(String::from_utf8_lossy(t.content).into_owned()),
        30 => Some(utf16_be(t.content)),
        _ => None,
    }
}

pub fn utf16_be(b: &[u8]) -> String {
    let u: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&u)
        .trim_end_matches('\0')
        .to_string()
}

/// `{name, oid, params?}` of an AlgorithmIdentifier SEQUENCE.
pub fn alg_id(t: &Tlv<'_>) -> serde_json::Value {
    let mut it = t.children();
    let Some(oid) = it.next().filter(|o| o.is(UNIVERSAL, T_OID)) else {
        return serde_json::Value::Null;
    };
    let mut v = serde_json::json!({"name": oid_name(oid.content), "oid": oid_str(oid.content)});
    if let Some(p) = it.next()
        && p.is(UNIVERSAL, T_OID)
    {
        v["params"] = oid_name(p.content).into();
    }
    v
}

/// Cut a list at `ctx.max_rows`; returns whether it was cut.
pub fn cap_rows<T>(v: &mut Vec<T>, max: usize) -> bool {
    if v.len() > max {
        v.truncate(max);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_round_trip() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1767323045), "2026-01-02T03:04:05Z");
        assert_eq!(asn1_time(23, b"260102030405Z"), Some(1767323045));
        assert_eq!(asn1_time(24, b"20260102030405Z"), Some(1767323045));
        assert_eq!(rfc3339(951782400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn indefinite_lengths_and_truncation() {
        // SEQ(indef){ INT 5, OCTETS(constructed, indef){ "ab", "c" } } EOC
        let b = [
            0x30, 0x80, 0x02, 0x01, 0x05, 0x24, 0x80, 0x04, 0x02, b'a', b'b', 0x04, 0x01, b'c', 0,
            0, 0, 0, 0xff,
        ];
        let (t, rest) = Tlv::parse(&b).unwrap();
        assert_eq!(rest, &[0xff]);
        let kids: Vec<_> = t.children().collect();
        assert_eq!(kids.len(), 2);
        assert_eq!(&*kids[1].octets(), b"abc");
        assert!(Tlv::parse(&b[..8]).is_err());
        assert!(Tlv::parse_lenient(&b[..8]).is_ok());
        assert!(Tlv::parse(&[0x30, 0x85, 1, 1, 1, 1, 1]).is_err());
    }
}
