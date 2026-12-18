//! Reverse DNS through the OS resolver (`getnameinfo` via `dns-lookup`), on a small worker pool with a TTL
//! cache, plus forward resolution with a deadline and address scope classification (RFC 6890 special-purpose
//! registries).
//!
//! rDNS sends a PTR query to the user's configured resolver (what Sniffnet does); `resolve: false` / `rdns:
//! false` in the tools skips it. Addresses that cannot have a meaningful public PTR (loopback, multicast,
//! bogons) are never asked.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::types::AddrScope;

/// Worker threads doing blocking `getnameinfo` calls.
pub const WORKERS: usize = 4;
/// How long a found name is kept.
pub const POSITIVE_TTL: Duration = Duration::from_secs(3600);
/// How long "no PTR" is kept.
pub const NEGATIVE_TTL: Duration = Duration::from_secs(300);
/// Most cached addresses; past it expired entries go, then everything.
pub const MAX_CACHE: usize = 65_536;

/// The scope of `ip` per the IANA IPv4/IPv6 special-purpose address registries (RFC 6890 and updates).
/// IPv4-mapped and NAT64 well-known-prefix addresses are classified by their embedded IPv4 address.
pub fn scope(ip: IpAddr) -> AddrScope {
    match ip {
        IpAddr::V4(v4) => scope_v4(v4),
        IpAddr::V6(v6) => scope_v6(v6),
    }
}

fn in4(ip: u32, net: [u8; 4], len: u32) -> bool {
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    ip & mask == u32::from_be_bytes(net) & mask
}

fn scope_v4(v4: Ipv4Addr) -> AddrScope {
    use AddrScope::*;
    let ip = u32::from(v4);
    const TABLE: &[([u8; 4], u32, AddrScope)] = &[
        ([255, 255, 255, 255], 32, Multicast), // limited broadcast
        ([0, 0, 0, 0], 8, Bogon),              // "this network"
        ([10, 0, 0, 0], 8, Private),
        ([100, 64, 0, 0], 10, Private), // shared address space (CGN), RFC 6598
        ([127, 0, 0, 0], 8, Loopback),
        ([169, 254, 0, 0], 16, LinkLocal),
        ([172, 16, 0, 0], 12, Private),
        ([192, 0, 0, 0], 24, Bogon),   // IETF protocol assignments
        ([192, 0, 2, 0], 24, Bogon),   // TEST-NET-1
        ([192, 88, 99, 0], 24, Bogon), // deprecated 6to4 relay anycast
        ([192, 168, 0, 0], 16, Private),
        ([198, 18, 0, 0], 15, Bogon),   // benchmarking
        ([198, 51, 100, 0], 24, Bogon), // TEST-NET-2
        ([203, 0, 113, 0], 24, Bogon),  // TEST-NET-3
        ([224, 0, 0, 0], 4, Multicast), // multicast
        ([240, 0, 0, 0], 4, Bogon),     // reserved
    ];
    TABLE
        .iter()
        .find(|(net, len, _)| in4(ip, *net, *len))
        .map_or(Public, |t| t.2)
}

fn in6(ip: u128, net: [u16; 8], len: u32) -> bool {
    let mut n = 0u128;
    for s in net {
        n = (n << 16) | u128::from(s);
    }
    let mask = if len == 0 {
        0
    } else {
        u128::MAX << (128 - len)
    };
    ip & mask == n & mask
}

fn scope_v6(v6: Ipv6Addr) -> AddrScope {
    use AddrScope::*;
    let ip = u128::from(v6);
    if let Some(v4) = v6.to_ipv4_mapped() {
        return scope_v4(v4);
    }
    if in6(ip, [0x64, 0xff9b, 0, 0, 0, 0, 0, 0], 96) {
        return scope_v4(Ipv4Addr::from(ip as u32));
    }
    const TABLE: &[([u16; 8], u32, AddrScope)] = &[
        ([0, 0, 0, 0, 0, 0, 0, 1], 128, Loopback),
        ([0, 0, 0, 0, 0, 0, 0, 0], 96, Bogon), // unspecified and deprecated IPv4-compatible
        ([0x64, 0xff9b, 1, 0, 0, 0, 0, 0], 48, Private), // local-use NAT64, RFC 8215
        ([0x100, 0, 0, 0, 0, 0, 0, 0], 64, Bogon), // discard-only
        ([0x2001, 0x2, 0, 0, 0, 0, 0, 0], 48, Bogon), // benchmarking
        ([0x2001, 0x10, 0, 0, 0, 0, 0, 0], 28, Bogon), // deprecated ORCHID
        ([0x2001, 0xdb8, 0, 0, 0, 0, 0, 0], 32, Bogon), // documentation
        ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20, Bogon), // documentation, RFC 9637
        ([0x2000, 0, 0, 0, 0, 0, 0, 0], 3, Public), // global unicast
        ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7, Private), // unique local
        ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10, LinkLocal),
        ([0xff00, 0, 0, 0, 0, 0, 0, 0], 8, Multicast),
    ];
    // Anything else (unallocated space, deprecated site-local fec0::/10) is not routable.
    TABLE
        .iter()
        .find(|(net, len, _)| in6(ip, *net, *len))
        .map_or(Bogon, |t| t.2)
}

/// Whether a PTR lookup for `ip` makes sense (public, private or link-local unicast).
pub fn wants_ptr(ip: IpAddr) -> bool {
    matches!(
        scope(ip),
        AddrScope::Public | AddrScope::Private | AddrScope::LinkLocal
    )
}

/// Forward A/AAAA resolution of `name` through the OS resolver, waiting at most `deadline`. Addresses come
/// back deduplicated in the resolver's order. `Err` on resolver failure or timeout.
pub fn forward(name: &str, deadline: Duration) -> Result<Vec<IpAddr>, String> {
    let (tx, rx) = channel();
    let owned = name.to_owned();
    std::thread::Builder::new()
        .name("netmon-resolve".into())
        .spawn(move || {
            let r = dns_lookup::lookup_host(&owned)
                .map(|it| it.collect::<Vec<_>>())
                .map_err(|e| e.to_string());
            let _ = tx.send(r);
        })
        .map_err(|e| e.to_string())?;
    let ips = rx
        .recv_timeout(deadline)
        .map_err(|_| format!("resolver did not answer within {deadline:?}"))??;
    let mut seen = HashSet::new();
    Ok(ips.into_iter().filter(|ip| seen.insert(*ip)).collect())
}

type Resolver = dyn Fn(IpAddr) -> Option<String> + Send + Sync;

enum Entry {
    Pending,
    Done { name: Option<String>, at: Instant },
}

struct Inner {
    cache: Mutex<HashMap<IpAddr, Entry>>,
    done: Condvar,
    resolver: Arc<Resolver>,
    queue: OnceLock<Mutex<Sender<IpAddr>>>,
}

/// Reverse-DNS cache in front of a worker pool. Cheap to clone.
#[derive(Clone)]
pub struct Rdns {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Rdns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rdns").finish_non_exhaustive()
    }
}

impl Default for Rdns {
    fn default() -> Self {
        Self::with_resolver(|ip| {
            dns_lookup::lookup_addr(&ip)
                .ok()
                .filter(|n| n.parse::<IpAddr>().is_err())
        })
    }
}

impl Rdns {
    /// A cache over `resolver` (the OS resolver in [`Rdns::default`]; tests inject one).
    pub fn with_resolver(
        resolver: impl Fn(IpAddr) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                cache: Mutex::new(HashMap::new()),
                done: Condvar::new(),
                resolver: Arc::new(resolver),
                queue: OnceLock::new(),
            }),
        }
    }

    fn sender(&self) -> &Mutex<Sender<IpAddr>> {
        self.inner.queue.get_or_init(|| {
            let (tx, rx) = channel::<IpAddr>();
            let rx = Arc::new(Mutex::new(rx));
            for i in 0..WORKERS {
                let rx: Arc<Mutex<Receiver<IpAddr>>> = rx.clone();
                // The pool holds only a weak handle: dropping the last `Rdns` ends the workers.
                let weak = Arc::downgrade(&self.inner);
                let _ = std::thread::Builder::new()
                    .name(format!("netmon-rdns-{i}"))
                    .spawn(move || {
                        loop {
                            let next = rx.lock().map(|r| r.recv());
                            let Ok(Ok(ip)) = next else { return };
                            let Some(inner) = weak.upgrade() else { return };
                            let name = (inner.resolver)(ip);
                            if let Ok(mut c) = inner.cache.lock() {
                                c.insert(
                                    ip,
                                    Entry::Done {
                                        name,
                                        at: Instant::now(),
                                    },
                                );
                            }
                            inner.done.notify_all();
                        }
                    });
            }
            Mutex::new(tx)
        })
    }

    /// Cached answer for `ip`: `Some(name)` / `Some(None)` (no PTR) when fresh, `None` when unknown or stale.
    pub fn cached(&self, ip: IpAddr) -> Option<Option<String>> {
        let c = self.inner.cache.lock().ok()?;
        match c.get(&ip) {
            Some(Entry::Done { name, at }) if fresh(name, *at) => Some(name.clone()),
            _ => None,
        }
    }

    /// Queue `ip` for a background lookup unless it is fresh in the cache or already queued.
    pub fn request(&self, ip: IpAddr) {
        if !wants_ptr(ip) {
            return;
        }
        {
            let Ok(mut c) = self.inner.cache.lock() else {
                return;
            };
            match c.get(&ip) {
                Some(Entry::Pending) => return,
                Some(Entry::Done { name, at }) if fresh(name, *at) => return,
                _ => {}
            }
            if c.len() >= MAX_CACHE {
                c.retain(|_, e| match e {
                    Entry::Pending => true,
                    Entry::Done { name, at } => fresh(name, *at),
                });
                if c.len() >= MAX_CACHE {
                    c.retain(|_, e| matches!(e, Entry::Pending));
                }
            }
            c.insert(ip, Entry::Pending);
        }
        if let Ok(tx) = self.sender().lock() {
            let _ = tx.send(ip);
        }
    }

    /// Names for `ips` (in order), queueing every unknown one and waiting until `deadline` for the answers;
    /// still unknown ones come back `None`.
    pub fn resolve(&self, ips: &[IpAddr], deadline: Duration) -> Vec<Option<String>> {
        for ip in ips {
            self.request(*ip);
        }
        let until = Instant::now() + deadline;
        let Ok(mut c) = self.inner.cache.lock() else {
            return vec![None; ips.len()];
        };
        loop {
            let pending = ips
                .iter()
                .any(|ip| matches!(c.get(ip), Some(Entry::Pending)));
            let now = Instant::now();
            if !pending || now >= until {
                break;
            }
            match self.inner.done.wait_timeout(c, until - now) {
                Ok((g, _)) => c = g,
                Err(_) => return vec![None; ips.len()],
            }
        }
        ips.iter()
            .map(|ip| match c.get(ip) {
                Some(Entry::Done { name, .. }) => name.clone(),
                _ => None,
            })
            .collect()
    }
}

fn fresh(name: &Option<String>, at: Instant) -> bool {
    at.elapsed()
        < if name.is_some() {
            POSITIVE_TTL
        } else {
            NEGATIVE_TTL
        }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn s(ip: &str) -> AddrScope {
        scope(ip.parse().unwrap())
    }

    #[test]
    fn scope_follows_the_special_purpose_registries() {
        use AddrScope::*;
        for (ip, want) in [
            ("1.1.1.1", Public),
            ("8.8.8.8", Public),
            ("10.1.2.3", Private),
            ("172.31.255.255", Private),
            ("172.32.0.1", Public),
            ("192.168.1.1", Private),
            ("100.64.0.1", Private),
            ("100.128.0.1", Public),
            ("127.0.0.53", Loopback),
            ("169.254.10.1", LinkLocal),
            ("224.0.0.251", Multicast),
            ("255.255.255.255", Multicast),
            ("0.0.0.0", Bogon),
            ("192.0.0.8", Bogon),
            ("192.0.2.1", Bogon),
            ("198.18.5.5", Bogon),
            ("198.19.255.1", Bogon),
            ("198.20.0.1", Public),
            ("198.51.100.7", Bogon),
            ("203.0.113.9", Bogon),
            ("240.0.0.1", Bogon),
            ("::1", Loopback),
            ("::", Bogon),
            ("::ffff:10.0.0.1", Private),
            ("::ffff:1.1.1.1", Public),
            ("64:ff9b::808:808", Public),
            ("64:ff9b::a00:1", Private),
            ("64:ff9b:1::1", Private),
            ("100::1", Bogon),
            ("2001:db8::1", Bogon),
            ("3fff::1", Bogon),
            ("2606:4700:4700::1111", Public),
            ("2001:4860:4860::8888", Public),
            ("fd00::1", Private),
            ("fe80::1", LinkLocal),
            ("fec0::1", Bogon),
            ("ff02::fb", Multicast),
            ("4000::1", Bogon),
        ] {
            assert_eq!(s(ip), want, "{ip}");
        }
    }

    #[test]
    fn rdns_caches_and_skips_non_unicast() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let r = Rdns::with_resolver(move |ip| {
            c.fetch_add(1, Ordering::SeqCst);
            (ip == "1.1.1.1".parse::<IpAddr>().unwrap()).then(|| "one.one.one.one".to_owned())
        });
        let ips: Vec<IpAddr> = ["1.1.1.1", "9.9.9.9", "127.0.0.1", "224.0.0.1"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let got = r.resolve(&ips, Duration::from_secs(5));
        assert_eq!(
            got,
            vec![Some("one.one.one.one".to_owned()), None, None, None]
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "loopback and multicast are never asked"
        );
        assert_eq!(r.cached(ips[0]), Some(Some("one.one.one.one".to_owned())));
        assert_eq!(r.cached(ips[1]), Some(None), "no PTR is cached too");
        let again = r.resolve(&ips[..2], Duration::from_secs(5));
        assert_eq!(again[0].as_deref(), Some("one.one.one.one"));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "second resolve is served from the cache"
        );
    }

    #[test]
    fn resolve_returns_at_the_deadline() {
        let r = Rdns::with_resolver(|_| {
            std::thread::sleep(Duration::from_secs(3));
            Some("slow".into())
        });
        let t = Instant::now();
        let got = r.resolve(&["8.8.4.4".parse().unwrap()], Duration::from_millis(200));
        assert_eq!(got, vec![None]);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn forward_resolves_localhost() {
        let ips = forward("localhost", Duration::from_secs(5)).unwrap();
        assert!(ips.iter().any(IpAddr::is_loopback), "{ips:?}");
    }
}
