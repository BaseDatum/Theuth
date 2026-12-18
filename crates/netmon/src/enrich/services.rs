//! IANA port → service names (Service Name and Transport Protocol Port Number Registry, `data/iana-services.csv`,
//! turned into a sorted table by `build.rs`), and the service guess for a connection: Sniffnet's scoring (Part B
//! §1.2) — a registered service on a well-known port (< 1024) beats one on a high port, and the port on the
//! server side of the connection (the remote port of an outgoing connection) gets a bonus.

use crate::types::Proto;

include!(concat!(env!("OUT_DIR"), "/iana_services.rs"));

fn proto_code(proto: Proto) -> Option<u8> {
    match proto {
        Proto::Tcp => Some(0),
        Proto::Udp => Some(1),
        Proto::Other(132) => Some(2),
        Proto::Other(33) => Some(3),
        Proto::Icmp | Proto::Other(_) => None,
    }
}

/// The IANA service name registered for `port` over `proto`, if any.
pub fn name(port: u16, proto: Proto) -> Option<&'static str> {
    let code = proto_code(proto)?;
    SERVICES
        .binary_search_by(|(p, c, _)| (*p, *c).cmp(&(port, code)))
        .ok()
        .map(|i| SERVICES[i].2)
}

/// Number of `(port, proto)` entries in the table.
pub fn len() -> usize {
    SERVICES.len()
}

/// Best service guess for a connection between `local` and `remote` ports. `outgoing`: `Some(true)` when this
/// host opened the connection (the remote port is the server's), `Some(false)` for an accepted one, `None`
/// when unknown. Ties go to the remote port.
pub fn guess(
    local: u16,
    remote: u16,
    proto: Proto,
    outgoing: Option<bool>,
) -> Option<&'static str> {
    let score = |port: u16, server_side: bool| {
        name(port, proto).map(|n| (if port < 1024 { 3 } else { 1 } + u8::from(server_side), n))
    };
    let r = score(remote, outgoing == Some(true));
    let l = score(local, outgoing == Some(false));
    match (r, l) {
        (Some(r), Some(l)) => Some(if l.0 > r.0 { l.1 } else { r.1 }),
        (r, l) => r.or(l).map(|(_, n)| n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn well_known_ports_have_their_iana_names() {
        assert_eq!(name(443, Proto::Tcp), Some("https"));
        assert_eq!(name(53, Proto::Udp), Some("domain"));
        assert_eq!(name(22, Proto::Tcp), Some("ssh"));
        assert_eq!(
            name(80, Proto::Tcp),
            Some("http"),
            "first registration wins over www / www-http"
        );
        assert_eq!(name(5353, Proto::Udp), Some("mdns"));
        assert_eq!(name(443, Proto::Other(132)), Some("https"), "sctp");
        assert_eq!(name(443, Proto::Icmp), None);
        assert_eq!(
            name(0, Proto::Tcp),
            None,
            "reserved rows have no service name"
        );
        // A range row (x11 6000-6063) is expanded.
        assert_eq!(name(6010, Proto::Tcp), Some("x11"));
        assert!(len() > 10_000, "{}", len());
    }

    #[test]
    fn table_is_sorted_and_unique() {
        assert!(
            SERVICES
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
    }

    #[test]
    fn guess_prefers_well_known_server_side_port() {
        // Outgoing HTTPS from an ephemeral port.
        assert_eq!(guess(51234, 443, Proto::Tcp, Some(true)), Some("https"));
        // Incoming SSH: the local port is the server's.
        assert_eq!(guess(22, 60000, Proto::Tcp, Some(false)), Some("ssh"));
        // Direction unknown: well-known beats high port.
        assert_eq!(guess(3306, 53, Proto::Udp, None), Some("domain"));
        // Both well-known, outgoing: remote (server side) wins.
        assert_eq!(guess(80, 443, Proto::Tcp, Some(true)), Some("https"));
        // Accepted connection: the local well-known port wins over a well-known remote port.
        assert_eq!(guess(80, 443, Proto::Tcp, Some(false)), Some("http"));
        // Neither registered.
        assert_eq!(guess(65000, 65001, Proto::Tcp, None), None);
    }
}
