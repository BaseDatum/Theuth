//! The two `tokenizers` calls every model here makes: load a `tokenizer.json` (legacy `1.0`
//! files are upgraded in memory by the `convert` feature) and turn one text into its ids.

use std::path::Path;

use tokenizers::EncodeOptions;
pub use tokenizers::Tokenizer;

/// The `tokenizer.json` at `path`.
pub fn load(path: impl AsRef<Path>) -> tokenizers::Result<Tokenizer> {
    tokenizers::from_file(path)
}

/// A `tokenizer.json` held in memory.
pub fn from_bytes(json: impl AsRef<[u8]>) -> tokenizers::Result<Tokenizer> {
    tokenizers::from_bytes(json)
}

/// The ids of `text`, with the post-processor's special tokens when `specials`; the
/// tokenizer's own padding and truncation apply.
pub fn ids(tok: &Tokenizer, text: &str, specials: bool) -> tokenizers::Result<Vec<u32>> {
    let options = EncodeOptions::default().with_add_special_tokens(specials);
    let mut encodings = tok.encode(text, &options).wait()?;
    Ok(encodings
        .pop()
        .map(|e| e.ids().to_vec())
        .unwrap_or_default())
}
