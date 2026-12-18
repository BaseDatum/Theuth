//! Test-only MaxMind DB (mmdb v2) writer: builds small country/ASN databases from networks written in the test,
//! so the geo code is tested offline without DB-IP's or MaxMind's data. IPv6 tree, 24-bit records, IPv4 under
//! `::/96`, no data deduplication.

use std::net::IpAddr;

/// A value in the data section.
#[derive(Debug, Clone)]
pub(crate) enum V {
    Str(String),
    U16(u16),
    U32(u32),
    U64(u64),
    Map(Vec<(String, V)>),
    Arr(Vec<V>),
}

#[derive(Debug, Clone, Copy)]
enum Rec {
    Empty,
    Node(u32),
    Data(u32),
}

/// Builder of one database.
pub(crate) struct Writer {
    db_type: String,
    build_epoch: u64,
    nodes: Vec<[Rec; 2]>,
    data: Vec<u8>,
}

fn ctrl(out: &mut Vec<u8>, ty: u8, size: usize) {
    let (first, extra): (u8, Vec<u8>) = match size {
        0..=28 => (size as u8, vec![]),
        29..=284 => (29, vec![(size - 29) as u8]),
        285..=65_820 => (30, ((size - 285) as u16).to_be_bytes().to_vec()),
        _ => (31, ((size - 65_821) as u32).to_be_bytes()[1..].to_vec()),
    };
    if ty <= 7 {
        out.push((ty << 5) | first);
    } else {
        out.push(first);
        out.push(ty - 7);
    }
    out.extend(extra);
}

fn uint(out: &mut Vec<u8>, ty: u8, v: u64) {
    let bytes = v.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count();
    ctrl(out, ty, 8 - skip);
    out.extend(&bytes[skip..]);
}

fn encode(out: &mut Vec<u8>, v: &V) {
    match v {
        V::Str(s) => {
            ctrl(out, 2, s.len());
            out.extend(s.as_bytes());
        }
        V::U16(n) => uint(out, 5, u64::from(*n)),
        V::U32(n) => uint(out, 6, u64::from(*n)),
        V::U64(n) => uint(out, 9, *n),
        V::Map(kv) => {
            ctrl(out, 7, kv.len());
            for (k, v) in kv {
                encode(out, &V::Str(k.clone()));
                encode(out, v);
            }
        }
        V::Arr(items) => {
            ctrl(out, 11, items.len());
            for v in items {
                encode(out, v);
            }
        }
    }
}

/// `{key: value, …}` from string keys.
pub(crate) fn map(kv: &[(&str, V)]) -> V {
    V::Map(
        kv.iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

/// A country record (`country.iso_code`, GeoIP2 / DB-IP Lite layout).
pub(crate) fn country(iso: &str) -> V {
    map(&[("country", map(&[("iso_code", V::Str(iso.into()))]))])
}

/// An ASN record (GeoLite2-ASN / DB-IP ASN Lite layout).
pub(crate) fn asn(n: u32, org: &str) -> V {
    map(&[
        ("autonomous_system_number", V::U32(n)),
        ("autonomous_system_organization", V::Str(org.into())),
    ])
}

impl Writer {
    /// A database of type `db_type` (`DBIP-Country-Lite`, `DBIP-ASN-Lite`) built at `build_epoch`.
    pub(crate) fn new(db_type: &str, build_epoch: u64) -> Self {
        Self {
            db_type: db_type.into(),
            build_epoch,
            nodes: vec![[Rec::Empty; 2]],
            data: Vec::new(),
        }
    }

    /// Map `cidr` (`1.1.1.0/24`, `2606:4700::/32`) to `value`. Insert less specific networks first.
    pub(crate) fn insert(&mut self, cidr: &str, value: &V) -> &mut Self {
        let (ip, len) = cidr.split_once('/').unwrap();
        let ip: IpAddr = ip.parse().unwrap();
        let len: u32 = len.parse().unwrap();
        let (bits, len) = match ip {
            IpAddr::V4(v4) => (u128::from(u32::from(v4)), len + 96),
            IpAddr::V6(v6) => (u128::from(v6), len),
        };
        let offset = self.data.len() as u32;
        encode(&mut self.data, value);
        let mut node = 0usize;
        for i in 0..len {
            let bit = ((bits >> (127 - i)) & 1) as usize;
            if i == len - 1 {
                self.nodes[node][bit] = Rec::Data(offset);
                break;
            }
            node = match self.nodes[node][bit] {
                Rec::Node(n) => n as usize,
                other => {
                    // Empty, or a less specific network being split: both halves keep its record.
                    let keep = if let Rec::Data(_) = other {
                        other
                    } else {
                        Rec::Empty
                    };
                    self.nodes.push([keep; 2]);
                    let n = self.nodes.len() - 1;
                    self.nodes[node][bit] = Rec::Node(n as u32);
                    n
                }
            };
        }
        self
    }

    /// The database bytes.
    pub(crate) fn build(&self) -> Vec<u8> {
        let count = self.nodes.len() as u32;
        let mut out = Vec::new();
        for node in &self.nodes {
            for r in node {
                let v = match *r {
                    Rec::Empty => count,
                    Rec::Node(n) => n,
                    Rec::Data(off) => count + 16 + off,
                };
                out.extend(&v.to_be_bytes()[1..]);
            }
        }
        out.extend([0u8; 16]);
        out.extend(&self.data);
        out.extend(b"\xAB\xCD\xEFMaxMind.com");
        let meta = map(&[
            ("node_count", V::U32(count)),
            ("record_size", V::U16(24)),
            ("ip_version", V::U16(6)),
            ("database_type", V::Str(self.db_type.clone())),
            ("languages", V::Arr(vec![V::Str("en".into())])),
            ("binary_format_major_version", V::U16(2)),
            ("binary_format_minor_version", V::U16(0)),
            ("build_epoch", V::U64(self.build_epoch)),
            (
                "description",
                map(&[("en", V::Str("netmon test database".into()))]),
            ),
        ]);
        encode(&mut out, &meta);
        out
    }
}

/// gzip of `bytes` (what DB-IP serves).
pub(crate) fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(bytes).unwrap();
    e.finish().unwrap()
}

/// A small country database: 1.1.1.0/24 AU, 8.8.8.0/24 US, 2606:4700::/32 US, 81.2.69.0/24 GB.
pub(crate) fn country_db(build_epoch: u64) -> Vec<u8> {
    Writer::new("DBIP-Country-Lite", build_epoch)
        .insert("1.1.1.0/24", &country("AU"))
        .insert("8.8.8.0/24", &country("US"))
        .insert("81.2.69.0/24", &country("GB"))
        .insert("2606:4700::/32", &country("US"))
        .build()
}

/// A small ASN database: 1.1.1.0/24 + 2606:4700::/32 AS13335, 8.8.8.0/24 AS15169.
pub(crate) fn asn_db(build_epoch: u64) -> Vec<u8> {
    Writer::new("DBIP-ASN-Lite (compat=GeoLite2-ASN)", build_epoch)
        .insert("1.1.1.0/24", &asn(13335, "Cloudflare, Inc."))
        .insert("2606:4700::/32", &asn(13335, "Cloudflare, Inc."))
        .insert("8.8.8.0/24", &asn(15169, "Google LLC"))
        .build()
}
