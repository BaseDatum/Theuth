//! Runs one op from the command line: `cargo run -p formats-mech --example mech -- <op> <file> [out_dir] [args-json] [file_b|to]`.
use std::path::Path;
use std::time::Duration;

use formats::{Ctx, Registry};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (op, file) = (a.first().ok_or("op")?, Path::new(a.get(1).ok_or("file")?));
    let out = a.get(2).map(String::as_str).unwrap_or("/tmp/mech-out");
    let args: serde_json::Value =
        serde_json::from_str(a.get(3).map(String::as_str).unwrap_or("{}"))?;
    let mut reg = Registry::new();
    formats_mech::register(&mut reg);
    let f = reg.detect(file)?;
    let ctx = Ctx::new(out, Duration::from_secs(300))?;
    let r = match op.as_str() {
        "inspect" => f.inspect(&ctx, file, &args)?,
        "query" => f.query(&ctx, file, &args)?,
        "render" => f.render(&ctx, file, &args)?,
        "convert" => f.convert(&ctx, file, a.get(4).ok_or("to")?, &args)?,
        "diff" => f.diff(&ctx, file, Path::new(a.get(4).ok_or("file_b")?), &args)?,
        other => return Err(format!("unknown op {other}").into()),
    };
    println!("{}", serde_json::to_string_pretty(&r)?);
    Ok(())
}
