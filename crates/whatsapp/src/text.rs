//! Outbound text shaping for WhatsApp (`*bold*`, `_italic_`, `~strike~`, ```` ```mono``` ````)
//! and chunking.

pub use markdown::chunks as chunk_text;

/// Maximum characters per outbound WhatsApp message.
pub const MAX_CHUNK_CHARS: usize = 4000;

/// Converts Markdown to WhatsApp-formatted text.
#[must_use]
pub fn markdown_to_whatsapp(md: &str) -> String {
    markdown::plain(md)
}
