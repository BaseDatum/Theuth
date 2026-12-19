//! Gzip the json-render MCP App bundle into `$OUT_DIR/json-render.html.gz`
//! (`catalog::json_render_html`): `t` carries the 2.4 MB page as ~0.7 MB.

use std::io::Write as _;
use std::path::PathBuf;

fn main() {
    let src = "assets/json-render.html";
    println!("cargo:rerun-if-changed={src}");
    let html = std::fs::read(src).expect("read assets/json-render.html");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&html).expect("gzip json-render.html");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(
        out.join("json-render.html.gz"),
        gz.finish().expect("gzip json-render.html"),
    )
    .expect("write json-render.html.gz");
}
