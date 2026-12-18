//! Consistent IP/MAC remapping with checksum fix-up (RFC 1624 incremental update, so truncated frames stay valid).

use crate::decode::{Decoded, L4};
use pcap_file::DataLink;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Default)]
pub struct Anon {
    v4: HashMap<Ipv4Addr, Ipv4Addr>,
    v6: HashMap<Ipv6Addr, Ipv6Addr>,
    mac: HashMap<[u8; 6], [u8; 6]>,
}

impl Anon {
    pub fn hosts_mapped(&self) -> usize {
        self.v4.len() + self.v6.len()
    }
    pub fn macs_mapped(&self) -> usize {
        self.mac.len()
    }

    pub fn map_v4(&mut self, a: Ipv4Addr) -> Ipv4Addr {
        if a.is_unspecified() || a.is_broadcast() || a.is_multicast() || a.is_loopback() {
            return a;
        }
        let n = self.v4.len() as u32;
        *self.v4.entry(a).or_insert_with(|| {
            Ipv4Addr::new(
                10,
                (n / 250 / 256) as u8,
                ((n / 250) % 256) as u8,
                (1 + n % 250) as u8,
            )
        })
    }

    pub fn map_v6(&mut self, a: Ipv6Addr) -> Ipv6Addr {
        if a.is_unspecified() || a.is_loopback() || a.is_multicast() {
            return a;
        }
        let n = self.v6.len() as u128 + 1;
        let link_local = a.segments()[0] & 0xffc0 == 0xfe80;
        *self.v6.entry(a).or_insert_with(|| {
            let base: u128 = if link_local {
                0xfe80u128 << 112
            } else {
                0xfd00u128 << 112
            };
            Ipv6Addr::from(base | n)
        })
    }

    pub fn map_mac(&mut self, m: [u8; 6]) -> [u8; 6] {
        if m[0] & 1 == 1 || m == [0; 6] {
            return m; // broadcast / multicast / zero
        }
        let n = self.mac.len() as u32 + 1;
        *self
            .mac
            .entry(m)
            .or_insert_with(|| [0x02, 0, 0, (n >> 16) as u8, (n >> 8) as u8, n as u8])
    }

    /// Remap addresses in `buf` (a copy of the frame) using offsets from `d`; fixes IPv4 header and TCP/UDP/ICMPv6
    /// checksums incrementally.
    pub fn rewrite(&mut self, dl: DataLink, buf: &mut [u8], d: &Decoded) {
        match dl {
            DataLink::ETHERNET => {
                for off in [0usize, 6] {
                    if let Some(s) = buf.get_mut(off..off + 6) {
                        let m: [u8; 6] = s.try_into().unwrap_or_default();
                        s.copy_from_slice(&self.map_mac(m));
                    }
                }
            }
            DataLink::LINUX_SLL if buf.len() >= 12 && buf[4..6] == [0, 6] => {
                let m: [u8; 6] = buf[6..12].try_into().unwrap_or_default();
                let n = self.map_mac(m);
                buf[6..12].copy_from_slice(&n);
            }
            _ => {}
        }
        if let Some(a) = &d.arp {
            let o = a.off;
            if buf.len() >= o + 28 {
                let sm = self.map_mac(a.sender_mac);
                let si = self.map_v4(a.sender_ip);
                let tm = self.map_mac(a.target_mac);
                let ti = self.map_v4(a.target_ip);
                buf[o + 8..o + 14].copy_from_slice(&sm);
                buf[o + 14..o + 18].copy_from_slice(&si.octets());
                buf[o + 18..o + 24].copy_from_slice(&tm);
                buf[o + 24..o + 28].copy_from_slice(&ti.octets());
            }
        }
        let Some(ip) = d.ip_off else { return };
        // (old bytes, new bytes) of every address rewritten, for the pseudo-header checksum.
        let mut changes: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        match (d.src, d.dst) {
            (Some(IpAddr::V4(s)), Some(IpAddr::V4(t))) => {
                let (ns, nt) = (self.map_v4(s), self.map_v4(t));
                for (off, old, new) in [(12, s, ns), (16, t, nt)] {
                    if let Some(x) = buf.get_mut(ip + off..ip + off + 4) {
                        x.copy_from_slice(&new.octets());
                        changes.push((old.octets().to_vec(), new.octets().to_vec()));
                    }
                }
                if let Some(c) = buf.get(ip + 10..ip + 12) {
                    let hc = u16::from_be_bytes([c[0], c[1]]);
                    let nc = update(hc, &changes);
                    buf[ip + 10..ip + 12].copy_from_slice(&nc.to_be_bytes());
                }
            }
            (Some(IpAddr::V6(s)), Some(IpAddr::V6(t))) => {
                let (ns, nt) = (self.map_v6(s), self.map_v6(t));
                for (off, old, new) in [(8, s, ns), (24, t, nt)] {
                    if let Some(x) = buf.get_mut(ip + off..ip + off + 16) {
                        x.copy_from_slice(&new.octets());
                        changes.push((old.octets().to_vec(), new.octets().to_vec()));
                    }
                }
            }
            _ => return,
        }
        let Some(l4) = d.l4_off else { return };
        let (csum_off, udp) = match d.l4 {
            L4::Tcp { .. } => (16, false),
            L4::Udp { .. } => (6, true),
            L4::Icmp { v6: true, .. } => (2, false),
            _ => return,
        };
        if let Some(c) = buf.get(l4 + csum_off..l4 + csum_off + 2) {
            let hc = u16::from_be_bytes([c[0], c[1]]);
            if udp && hc == 0 {
                return; // no checksum
            }
            let mut nc = update(hc, &changes);
            if udp && nc == 0 {
                nc = 0xffff;
            }
            buf[l4 + csum_off..l4 + csum_off + 2].copy_from_slice(&nc.to_be_bytes());
        }
    }
}

/// RFC 1624 eqn. 3: HC' = ~(~HC + ~m + m') over every changed 16-bit word.
fn update(hc: u16, changes: &[(Vec<u8>, Vec<u8>)]) -> u16 {
    let mut sum: u32 = u32::from(!hc);
    for (old, new) in changes {
        for (o, n) in old.chunks(2).zip(new.chunks(2)) {
            let o = u16::from_be_bytes([o[0], *o.get(1).unwrap_or(&0)]);
            let n = u16::from_be_bytes([n[0], *n.get(1).unwrap_or(&0)]);
            sum += u32::from(!o) + u32::from(n);
        }
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Captured length after keeping at most `keep` bytes of transport payload. Frames that did not decode down to a
/// transport keep only the link + network headers (or the Ethernet header).
pub fn truncate_len(d: &Decoded, data_len: usize, keep: usize) -> usize {
    if d.arp.is_some() {
        return data_len;
    }
    if d.l4_off.is_some() || d.payload_off > 0 {
        return (d.payload_off + keep).min(data_len);
    }
    if let Some(ip) = d.ip_off {
        return (ip + 40).min(data_len);
    }
    data_len.min(14)
}
