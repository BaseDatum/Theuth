//! base64url (no padding) serde helpers: signed bytes travel as strings so the verifier sees exactly the bytes
//! that were signed (§5.7).

use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

/// Encodes bytes as base64url without padding.
pub fn encode(bytes: &[u8]) -> String {
    BASE64URL_NOPAD.encode(bytes)
}

/// Decodes base64url without padding.
pub fn decode(s: &str) -> Result<Vec<u8>, data_encoding::DecodeError> {
    BASE64URL_NOPAD.decode(s.as_bytes())
}

/// `#[serde(with = "b64::bytes")]` for `Vec<u8>`.
pub mod bytes {
    use super::*;

    /// Serialises as a base64url string.
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(v))
    }

    /// Deserialises from a base64url string.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        decode(&s).map_err(D::Error::custom)
    }
}

/// `#[serde(with = "b64::array")]` for `[u8; N]`.
pub mod array {
    use super::*;

    /// Serialises as a base64url string.
    pub fn serialize<S: Serializer, const N: usize>(v: &[u8; N], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(v))
    }

    /// Deserialises from a base64url string of exactly `N` bytes.
    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        d: D,
    ) -> Result<[u8; N], D::Error> {
        let s = String::deserialize(d)?;
        let v = decode(&s).map_err(D::Error::custom)?;
        v.try_into()
            .map_err(|v: Vec<u8>| D::Error::custom(format!("expected {N} bytes, got {}", v.len())))
    }
}

/// `#[serde(with = "b64::opt_array")]` for `Option<[u8; N]>`.
pub mod opt_array {
    use super::*;

    /// Serialises `Some` as a base64url string, `None` as null (pair with `skip_serializing_if = "Option::is_none"`).
    pub fn serialize<S: Serializer, const N: usize>(
        v: &Option<[u8; N]>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match v {
            Some(a) => s.serialize_str(&encode(a)),
            None => s.serialize_none(),
        }
    }

    /// Deserialises `Option<String>` as `Option<[u8; N]>` of exact length `N`.
    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        d: D,
    ) -> Result<Option<[u8; N]>, D::Error> {
        let Some(s) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        let v = decode(&s).map_err(D::Error::custom)?;
        let arr: [u8; N] = v
            .try_into()
            .map_err(|v: Vec<u8>| D::Error::custom(format!("expected {N} bytes, got {}", v.len())))?;
        Ok(Some(arr))
    }
}
