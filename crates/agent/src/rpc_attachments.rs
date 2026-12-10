//! Attachment decoding and decoded-size limits shared by agent RPC methods.

use base64::Engine as _;
use jsonrpsee::core::RpcResult;
use rpc_core::failed;

/// Longest accepted file extension (ASCII alphanumeric only; empty allowed for
/// extensionless names like `Makefile` or `LICENSE`).
const MAX_EXT_LEN: usize = 16;

/// Whether `ext` is safe to append to a blob filename: empty (extensionless),
/// or a short ASCII alphanumeric token (no `.`, `..`, `/`, `\`, or whitespace).
pub fn valid_ext(ext: &str) -> bool {
    ext.len() <= MAX_EXT_LEN && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Whether `ext` is an image extension (rendered inline as `![name](attachments/…)`).
pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg"
    )
}

/// Validate `ext`, then decode base64 `bytes` (`put_attachment`,
/// `put_session_attachment`). There is no size cap here, whatever the kind:
/// the transport's body limit (`rpc::MAX_BODY_SIZE`) is the only ceiling.
pub fn decode_attachment(bytes: String, ext: &str) -> RpcResult<Vec<u8>> {
    if !valid_ext(ext) {
        return Err(failed(format!("invalid attachment extension {ext:?}")));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(bytes)
        .map_err(|e| failed(format!("bad base64: {e}")))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::save_blob;

    /// 20 MiB: past the old 5 MiB image and 16 MiB audio caps, under the transport's.
    fn twenty_mib() -> Vec<u8> {
        (0..20 * 1024 * 1024u32)
            .map(|i| ((i * 31) ^ (i >> 8)) as u8)
            .collect()
    }

    /// What `put_attachment` does with its params: decode, then store by hash.
    fn put(raw: &[u8], ext: &str, dir: &std::path::Path) -> RpcResult<std::path::PathBuf> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
        let bytes = decode_attachment(b64, ext)?;
        save_blob(&bytes, ext, dir).map_err(|e| failed(e.to_string()))
    }

    #[test]
    fn no_size_cap_on_any_kind_of_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let raw = twenty_mib();
        for ext in [
            "png", "jpg", "svg", "mp3", "wav", "m4a", "pdf", "docx", "zip", "",
        ] {
            let path = put(&raw, ext, dir.path()).unwrap_or_else(|e| panic!(".{ext}: {e}"));
            assert_eq!(std::fs::read(&path).unwrap(), raw, ".{ext}");
        }
    }

    #[test]
    fn extensions_are_still_checked() {
        let err = decode_attachment("AA==".into(), "../x").unwrap_err();
        assert!(err.message().contains("invalid attachment extension"));
    }
}
