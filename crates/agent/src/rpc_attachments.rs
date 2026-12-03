//! Attachment decoding and decoded-size limits shared by agent RPC methods.

use base64::Engine as _;
use jsonrpsee::core::RpcResult;
use rpc_core::failed;

/// Largest decoded image `put_attachment` accepts (17 §1: Anthropic's 5 MB); an
/// `.svg` (a saved diagram) shares the cap.
pub const MAX_IMAGE: usize = 5 * 1024 * 1024;

/// Largest decoded PDF / document `put_attachment` accepts (20 §2.5: 32 MiB,
/// shared with `tools::doc::MAX_BYTES`).
pub const MAX_PDF: usize = tools::doc::MAX_BYTES;

/// Largest decoded audio note `put_attachment` accepts (45 §7.1).
pub const MAX_AUDIO: usize = 16 * 1024 * 1024;

/// Largest decoded generic attachment `put_attachment` accepts (same cap as documents).
pub const MAX_GENERIC: usize = tools::doc::MAX_BYTES;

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

/// Decoded byte cap for an attachment with extension `ext` (UI parity: images/svg 5 MiB,
/// audio 16 MiB, documents (`tools::doc::extensions()`) and generic files `tools::doc::MAX_BYTES`).
pub fn cap_for_ext(ext: &str) -> usize {
    let lower = ext.to_ascii_lowercase();
    if is_image_ext(&lower) {
        MAX_IMAGE
    } else if tools::doc::extensions().contains(&lower.as_str()) {
        tools::doc::MAX_BYTES
    } else {
        match lower.as_str() {
            "m4a" | "mp4" | "webm" | "ogg" | "opus" | "mp3" | "wav" => MAX_AUDIO,
            _ => MAX_GENERIC,
        }
    }
}

/// Validate `ext` and check that `len` bytes fit within its UI size cap.
pub fn validate_attachment(len: usize, ext: &str) -> Result<(), String> {
    if !valid_ext(ext) {
        return Err(format!("invalid attachment extension {ext:?}"));
    }
    let cap = cap_for_ext(ext);
    if len > cap {
        return Err(if ext.is_empty() {
            format!("attachment is {len} bytes; the cap is {cap}")
        } else {
            format!("attachment is {len} bytes; the cap for .{ext} is {cap}")
        });
    }
    Ok(())
}

/// Validate `ext` and the size cap for its kind, then decode base64 `bytes`
/// (`put_attachment`, `put_session_attachment`).
pub fn decode_attachment(bytes: String, ext: &str) -> RpcResult<Vec<u8>> {
    if !valid_ext(ext) {
        return Err(failed(format!("invalid attachment extension {ext:?}")));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(bytes)
        .map_err(|e| failed(format!("bad base64: {e}")))?;
    validate_attachment(bytes.len(), ext).map_err(failed)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_and_email_extensions_share_tools_doc_max_bytes() {
        for ext in tools::doc::extensions() {
            assert_eq!(
                cap_for_ext(ext),
                tools::doc::MAX_BYTES,
                "extension .{ext} must share tools::doc::MAX_BYTES"
            );
            assert!(validate_attachment(tools::doc::MAX_BYTES, ext).is_ok());
            assert!(validate_attachment(tools::doc::MAX_BYTES + 1, ext).is_err());
        }
        assert_eq!(cap_for_ext("eml"), tools::doc::MAX_BYTES);
        assert_eq!(cap_for_ext("mbox"), tools::doc::MAX_BYTES);
        assert_eq!(cap_for_ext("msg"), tools::doc::MAX_BYTES);
        assert_eq!(cap_for_ext("png"), MAX_IMAGE);
        assert_eq!(cap_for_ext("mp3"), MAX_AUDIO);
    }
}
