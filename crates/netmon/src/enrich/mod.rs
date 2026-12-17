//! Enrichment of remote addresses (251 C3, C7): rDNS cache, DB-IP Lite / GeoLite2 mmdb country + ASN
//! (`geo.rs`), threat and user lists (`lists.rs`), IANA port → service (`services.rs`). Lane `enrich`.

use std::net::IpAddr;

use crate::types::{Enrichment, ListHit};

/// What the tools and the actor ask about an address or a domain. Cheap and synchronous: lookups that need the
/// network (rDNS, RDAP) are cached and filled in the background.
pub trait Enrich: Send + Sync {
    /// Everything known about `ip`.
    fn enrich(&self, ip: IpAddr) -> Enrichment;
    /// Enabled-list hits for a domain name.
    fn lookup_domain(&self, name: &str) -> Vec<ListHit>;
}

/// No databases, no lists: only the address scope.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullEnrich;

impl Enrich for NullEnrich {
    fn enrich(&self, ip: IpAddr) -> Enrichment {
        Enrichment::bare(ip)
    }

    fn lookup_domain(&self, _name: &str) -> Vec<ListHit> {
        Vec::new()
    }
}
