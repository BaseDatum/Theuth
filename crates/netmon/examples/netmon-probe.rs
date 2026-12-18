//! Run one `net_*` tool directly, without an engine, for proof runs:
//!
//! ```text
//! cargo run -p netmon --example netmon-probe -- [--run-secs N] [--data-dir <dir>] <tool> '<json args>'
//! ```
//!
//! With `--run-secs N` the monitor (this OS's observers, storing into the data dir) runs for N seconds first and
//! keeps running while the tool answers, so `net_usage` / `net_new` show real numbers. Prints the tool's content
//! text, a `---` line, then its structured JSON. Without `--data-dir` a fresh temporary data dir is used (and
//! removed afterwards). Exit status 1 when the tool returned an error.

use std::path::PathBuf;
use std::sync::Arc;

use netmon::tools::{NetmonCtx, TOOL_NAMES, all};
use tools::{ErasedTool, SessionResources, ToolCx};

const USAGE: &str = "usage: netmon-probe [--run-secs N] [--data-dir <dir>] <tool> ['<json args>']";

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut positional = Vec::new();
    let mut data_dir: Option<PathBuf> = None;
    let mut run_secs: Option<u64> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data-dir" => {
                data_dir = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("{USAGE}"))?
                        .into(),
                )
            }
            "--run-secs" => {
                run_secs = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("{USAGE}"))?
                        .parse()?,
                )
            }
            _ => positional.push(a),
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
    let dir = data_dir.unwrap_or_else(|| {
        temp.as_ref()
            .map(|t| t.path().to_path_buf())
            .unwrap_or_default()
    });
    let mut ctx = NetmonCtx::new(dir.clone());
    let actor = match run_secs {
        Some(secs) => {
            let actor = netmon::NetmonActor::with_data_dir(
                netmon::observe::platform(),
                &dir,
                ctx.enrich.clone(),
            );
            let running = actor.spawn()?;
            ctx.handle = Some(running.handle());
            eprintln!(
                "netmon-probe: monitoring for {secs} s into {}",
                dir.display()
            );
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
            Some(running)
        }
        None => None,
    };
    let tool = all(Arc::new(ctx))
        .into_iter()
        .find(|t| t.spec().name == *name)
        .ok_or_else(|| {
            anyhow::anyhow!("unknown tool {name:?}; tools: {}", TOOL_NAMES.join(", "))
        })?;
    let cx = ToolCx {
        session: runtime::SessionId::new(),
        call_id: "netmon-probe".into(),
        quiet: false,
        resources: SessionResources::durable_arc(&dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    };
    let out = ErasedTool::call(&*tool, json, cx).await?;
    if let Some(a) = actor {
        a.stop();
    }
    println!("{}", out.content);
    println!("---");
    println!(
        "{}",
        serde_json::to_string_pretty(&out.structured.unwrap_or_default())?
    );
    if out.is_error {
        drop(temp);
        std::process::exit(1);
    }
    Ok(())
}
