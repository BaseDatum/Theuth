//! Gzip the guest bundle into `$OUT_DIR/guest.html.gz` (`backend::GUEST_HTML_GZ`): `t` carries the
//! 10.7 MB page as ~3 MB, `/c/` sends the gzip as is to browsers that take it, and
//! `backend::guest_html` inflates it once for the rest.

use std::io::Write as _;
use std::path::PathBuf;

fn main() {
    let src = "assets/guest.html";
    println!("cargo:rerun-if-changed={src}");
    let html = std::fs::read(src).expect("read assets/guest.html");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&html).expect("gzip guest.html");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(
        out.join("guest.html.gz"),
        gz.finish().expect("gzip guest.html"),
    )
    .expect("write guest.html.gz");
}
