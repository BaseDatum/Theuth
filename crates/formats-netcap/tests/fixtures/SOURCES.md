# Test fixtures

All captures below come from the Wireshark source tree, `test/captures/`
(<https://gitlab.com/wireshark/wireshark/-/tree/master/test/captures>), fetched 2026-12-17 from
`https://gitlab.com/wireshark/wireshark/-/raw/master/test/captures/<name>`. They ship with Wireshark's test suite
under its licence, GPL-2.0-or-later, which is compatible with this crate's AGPL-3.0-or-later.

| File | Upstream name | Covers |
|------|---------------|--------|
| `arp-dup-storm.pcap` | `arp-dup-storm.pcap` | ARP over Ethernet (duplicate-address storm) |
| `comments.pcapng` | `comments.pcapng` | pcapng section and packet comments, DNS |
| `dhcp.pcap` | `dhcp.pcap` | DHCP Discover/Offer/Request/ACK |
| `dns-mdns.pcap` | `dns-mdns.pcap` | DNS and mDNS queries/answers, IPv4 + IPv6 |
| `dns_port.pcap` | `dns_port.pcap` | DNS on a non-standard flow |
| `http-ooo.pcap` | `http-ooo.pcap` | HTTP/1.1 over TCP with out-of-order segments |
| `many_interfaces.pcapng` | `many_interfaces.pcapng.1` | pcapng with several interfaces (names, filters, OS) and a section comment |
| `mbtcp_coverage.pcapng` | `mbtcp_coverage.pcapng.gz` (gunzipped) | Modbus/TCP function codes and exceptions |
| `tls12-dsb.pcapng` | `tls12-dsb.pcapng` | TLS 1.2 ClientHello with SNI + ALPN, pcapng decryption-secrets block |
| `tls13-rfc8446.pcap` | `tls13-rfc8446.pcap` | TLS 1.3 handshake (RFC 8446 example) |

The synthetic capture used by several tests is generated at test time with `etherparse::PacketBuilder` (see
`tests/netcap.rs`, `synthetic_capture`).
