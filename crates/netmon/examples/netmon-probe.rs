//! Run one `net_*` tool body directly, without an engine, for proof runs:
//!
//! ```text
//! cargo run -p netmon --example netmon-probe -- <tool> '<json args>' [--data-dir <dir>]
//! ```
//!
//! Prints the tool's content text, a `---` line, then its structured JSON. Without `--data-dir` a fresh temporary
//! data dir is used (and removed afterwards). Exit status 1 when the tool returned an error.

use std::path::PathBuf;
use std::sync::Arc;

use netmon::tools::{NetmonCtx, TOOL_NAMES, all};
use tools::{ErasedTool, SessionResources, ToolCx};

const USAGE: &str = "usage: netmon-probe <tool> ['<json args>'] [--data-dir <dir>]";

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut data_dir: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        if a == "--data-dir" {
            data_dir = Some(args.next().ok_or_else(|| anyhow::anyhow!("{USAGE}"))?.into());
        } else {
            positional.push(a);
        }
    }
    let Some(name) = positional.first() else {
        anyhow::bail!("{USAGE}\ntools: {}", TOOL_NAMES.join(", "));
    };
    let json: serde_json::Value = match positional.get(1) {
        Some(s) => serde_json::from_str(s)?,
        None => serde_json::json!({}),
    };
    let temp = match data_dir {
        Some(_) => None,
        None => Some(tempfile::tempdir()?),
    };
    let dir = data_dir.unwrap_or_else(|| temp.as_ref().map(|t| t.path().to_path_buf()).unwrap_or_default());
    let tool = all(Arc::new(NetmonCtx { data_dir: dir.clone() }))
        .into_iter()
        .find(|t| t.spec().name == *name)
        .ok_or_else(|| anyhow::anyhow!("unknown tool {name:?}; tools: {}", TOOL_NAMES.join(", ")))?;
    let cx = ToolCx {
        session: runtime::SessionId::new(),
        call_id: "netmon-probe".into(),
        quiet: false,
        resources: SessionResources::durable_arc(&dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    };
    let out = ErasedTool::call(&*tool, json, cx).await?;
    println!("{}", out.content);
    println!("---");
    println!("{}", serde_json::to_string_pretty(&out.structured.unwrap_or_default())?);
    if out.is_error {
        drop(temp);
        std::process::exit(1);
    }
    Ok(())
}
