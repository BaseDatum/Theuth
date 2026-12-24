//! `just models` pipes models.dev `api.json` through this: keep [`models::ROUTABLE`]
//! providers and re-emit them via the crate's own serde types, so the projection IS the
//! Rust structs (design doc 02 §1) and cannot drift from what the catalog reads. The
//! upstream fields the structs do not mirror verbatim are `modalities`, folded into
//! [`models::Model::image`] (design doc 13 §3), and `provider.npm` /
//! `canonical_model_id`, mapped to [`models::Model::protocol`] / `canonical` (85 §0.3)
//! with the Zen doc overrides ([`models::zen_override`]) applied to `opencode`.

use std::io::{Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut raw = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut raw) {
        eprintln!("trim: read stdin: {e}");
        return ExitCode::FAILURE;
    }
    let kept = match models::catalog_live::trim_models_dev(&raw) {
        Ok(kept) => kept,
        Err(e) => {
            eprintln!("trim: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut out = serde_json::to_string_pretty(&kept).expect("catalog serializes");
    out.push('\n');
    if let Err(e) = std::io::stdout().write_all(out.as_bytes()) {
        eprintln!("trim: write stdout: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
