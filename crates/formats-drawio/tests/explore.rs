use formats::{Ctx, Format};
use serde_json::json;
use std::time::Duration;

#[test]
fn explore() {
    let out = std::path::PathBuf::from("/tmp/drawio-explore");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let ctx = Ctx::new(&out, Duration::from_secs(120)).unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut reg = formats::Registry::new();
    formats_drawio::register(&mut reg);
    let mut entries: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| !p.ends_with("SOURCES.md")).collect();
    entries.sort();
    for p in entries {
        let f = match reg.detect(&p) {
            Ok(f) => f,
            Err(e) => {
                println!("== {} DETECT ERR {e}", p.display());
                continue;
            }
        };
        println!("== {} -> {}", p.display(), f.info().id);
        match f.inspect(&ctx, &p, &json!({})) {
            Ok(r) => {
                let s = serde_json::to_string(&r.summary).unwrap();
                println!("inspect: {}", &s[..s.len().min(1500)]);
            }
            Err(e) => println!("inspect ERR {e}"),
        }
        match f.render(&ctx, &p, &json!({})) {
            Ok(r) => println!("render: {:?}", r.outputs.iter().map(|o| o.path.display().to_string()).collect::<Vec<_>>()),
            Err(e) => println!("render ERR {e}"),
        }
    }
}
