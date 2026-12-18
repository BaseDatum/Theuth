//! Builds the IANA port → service table (`src/enrich/services.rs`) from `data/iana-services.csv`: one sorted
//! static array searched by binary search, so the build stays fast and the binary small (no phf).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

const SOURCE: &str = "data/iana-services.csv";

fn proto_code(p: &str) -> Option<u8> {
    match p {
        "tcp" => Some(0),
        "udp" => Some(1),
        "sctp" => Some(2),
        "dccp" => Some(3),
        _ => None,
    }
}

fn main() {
    println!("cargo:rerun-if-changed={SOURCE}");
    println!("cargo:rerun-if-changed=build.rs");
    let text = std::fs::read_to_string(SOURCE).expect("read data/iana-services.csv");
    // First registration of a (port, proto) wins (IANA lists `http` before `www` / `www-http` on 80).
    let mut table: BTreeMap<(u16, u8), String> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.starts_with('#')).skip(1) {
        let mut cols = line.split(',');
        let (Some(name), Some(port), Some(proto)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        let Some(proto) = proto_code(proto) else {
            continue;
        };
        let (lo, hi) = match port.split_once('-') {
            Some((a, b)) => (a.parse::<u16>(), b.parse::<u16>()),
            None => (port.parse::<u16>(), port.parse::<u16>()),
        };
        let (Ok(lo), Ok(hi)) = (lo, hi) else { continue };
        for p in lo..=hi {
            table.entry((p, proto)).or_insert_with(|| name.to_owned());
        }
    }
    let mut out = format!(
        "/// IANA service names by `(port, proto)` (0 tcp, 1 udp, 2 sctp, 3 dccp), sorted; generated from `{SOURCE}`.\n\
         pub(crate) static SERVICES: [(u16, u8, &str); {}] = [\n",
        table.len()
    );
    for ((port, proto), name) in &table {
        writeln!(out, "    ({port}, {proto}, {name:?}),").unwrap();
    }
    out.push_str("];\n");
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("iana_services.rs");
    std::fs::write(dest, out).unwrap();
}
