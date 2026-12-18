use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::symlink;

use super::bytes::ByteAccum;
use super::diag::{self, DiagSock};
use super::procnet::{RawSock, parse_addr, parse_proc_net, parse_proc_net_dev, socket_inode};
use super::{ProcNetSockets, SockDiagBytes};
use crate::observe::{ProcBytesSource, SocketSource};
use crate::types::{ProcRef, Proto};

// Recorded in a `rust:bookworm` container on 333 (kernel 7.0.14-linuxkit) with a listener on :8099, a loopback
// connection to it, an HTTP connection to 1.1.1.1:80 and a connected UDP socket to 8.8.8.8:53, all from one
// shell whose fds were 3 → socket:[46345310], 4 → socket:[46345311], 5 → socket:[46345312].
const TCP: &str = include_str!("../../../tests/fixtures/observe/linux_proc_net_tcp.txt");
const UDP: &str = include_str!("../../../tests/fixtures/observe/linux_proc_net_udp.txt");
const UDP6: &str = include_str!("../../../tests/fixtures/observe/linux_proc_net_udp6.txt");
const DEV: &str = include_str!("../../../tests/fixtures/observe/linux_proc_net_dev.txt");
// The container had no IPv6: the header is real, the three rows are written by hand in the kernel's format
// (listener on [::]:8080, a v4-mapped connection, a link-local time_wait).
const TCP6: &str = include_str!("../../../tests/fixtures/observe/linux_proc_net_tcp6.txt");

fn sa(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

#[test]
fn proc_net_tcp_fixture_parses() {
    let rows = parse_proc_net(TCP, Proto::Tcp);
    assert_eq!(
        rows,
        vec![
            RawSock {
                local: sa("0.0.0.0:8099"),
                remote: None,
                state: Some("listen"),
                inode: 46_341_513
            },
            RawSock {
                local: sa("127.0.0.1:33378"),
                remote: Some(sa("127.0.0.1:8099")),
                state: Some("established"),
                inode: 46_345_312
            },
            RawSock {
                local: sa("172.17.0.4:38940"),
                remote: Some(sa("1.1.1.1:80")),
                state: Some("close_wait"),
                inode: 46_345_310
            },
            RawSock {
                local: sa("127.0.0.1:8099"),
                remote: Some(sa("127.0.0.1:33378")),
                state: Some("established"),
                inode: 0
            },
        ]
    );
}

#[test]
fn proc_net_tcp6_udp_and_dev_parse() {
    let six = parse_proc_net(TCP6, Proto::Tcp);
    assert_eq!(six[0].local, sa("[::]:8080"));
    assert_eq!(six[0].state, Some("listen"));
    assert_eq!(
        (six[1].local, six[1].remote),
        (sa("192.168.0.4:50000"), Some(sa("1.1.1.1:443"))),
        "v4-mapped"
    );
    assert_eq!(six[2].local, sa("[fe80::b302:3ff:fea3:c2e1]:54321"));
    assert_eq!(six[2].remote, Some(sa("[2a00:1450:4001:82a::200e]:443")));
    assert_eq!(six[2].state, Some("time_wait"));

    let udp = parse_proc_net(UDP, Proto::Udp);
    assert_eq!(
        udp,
        vec![RawSock {
            local: sa("172.17.0.4:36889"),
            remote: Some(sa("8.8.8.8:53")),
            state: None,
            inode: 46_345_311
        }]
    );
    assert!(parse_proc_net(UDP6, Proto::Udp).is_empty());
    assert_eq!(parse_addr("0100007F:0035"), Some(sa("127.0.0.1:53")));
    assert_eq!(parse_addr("zz:0035"), None);
    assert_eq!(socket_inode("socket:[42]"), Some(42));
    assert_eq!(socket_inode("pipe:[42]"), None);

    let dev = parse_proc_net_dev(DEV, 5);
    assert_eq!(dev.len(), 11);
    let eth0 = dev.iter().find(|d| d.name == "eth0").unwrap();
    assert_eq!(
        (
            eth0.bytes_in,
            eth0.packets_in,
            eth0.bytes_out,
            eth0.packets_out,
            eth0.ts
        ),
        (1465, 16, 591, 10, 5)
    );
}

/// A `/proc`-shaped tree: the fixture tables under `net/`, and pid 4242 (`bash`) holding the shell's three sockets.
fn fake_proc() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    std::fs::create_dir_all(root.join("net")).unwrap();
    for (f, t) in [("tcp", TCP), ("tcp6", TCP6), ("udp", UDP), ("udp6", UDP6)] {
        std::fs::write(root.join("net").join(f), t).unwrap();
    }
    let p = root.join("4242");
    std::fs::create_dir_all(p.join("fd")).unwrap();
    std::fs::write(p.join("comm"), "bash\n").unwrap();
    symlink("/usr/bin/bash", p.join("exe")).unwrap();
    symlink("/dev/null", p.join("fd/0")).unwrap();
    symlink("pipe:[46344277]", p.join("fd/1")).unwrap();
    for (fd, inode) in [(3, 46_345_310), (4, 46_345_311), (5, 46_345_312)] {
        symlink(format!("socket:[{inode}]"), p.join(format!("fd/{fd}"))).unwrap();
    }
    // A process without sockets, and a non-pid entry.
    std::fs::create_dir_all(root.join("1/fd")).unwrap();
    std::fs::create_dir_all(root.join("self")).unwrap();
    d
}

#[test]
fn inode_join_attributes_the_users_sockets_only() {
    let d = fake_proc();
    let mut src = ProcNetSockets::default();
    let rows = src.snapshot_at(d.path(), false);
    assert_eq!(rows.len(), 8);
    assert_eq!(src.name(), "proc_net");
    let owned: Vec<_> = rows.iter().filter(|r| r.proc_.is_some()).collect();
    assert_eq!(owned.len(), 3);
    for r in &owned {
        let p = r.proc_.as_ref().unwrap();
        assert_eq!(
            (p.pid, p.name.as_str(), p.path.as_deref()),
            (4242, "bash", Some("/usr/bin/bash"))
        );
    }
    let http = owned
        .iter()
        .find(|r| r.remote == Some(sa("1.1.1.1:80")))
        .unwrap();
    assert_eq!(
        (http.proto, http.state.as_deref(), http.bytes_in),
        (Proto::Tcp, Some("close_wait"), None)
    );
    assert!(
        owned
            .iter()
            .any(|r| r.proto == Proto::Udp && r.remote == Some(sa("8.8.8.8:53")))
    );
    assert!(
        src.blind_spots()[0].starts_with("the process of 5 sockets"),
        "{:?}",
        src.blind_spots()
    );
}

fn p(pid: u32, name: &str) -> ProcRef {
    ProcRef {
        pid,
        name: name.into(),
        path: None,
        user: None,
    }
}

#[test]
fn byte_accumulator_counts_growth_since_the_first_poll() {
    let owners: HashMap<u64, ProcRef> =
        [(1, p(10, "curl")), (2, p(10, "curl")), (3, p(20, "ssh"))].into();
    let owner = |i: u64| owners.get(&i).cloned();
    let mut a = ByteAccum::default();
    let poll = |a: &mut ByteAccum, c: &[(u64, (u64, u64))]| {
        let m: HashMap<u64, (u64, u64)> = c.iter().copied().collect();
        a.update(&m, owner, 0)
            .into_iter()
            .map(|b| (b.proc_.pid, b.bytes_in, b.bytes_out))
            .collect::<Vec<_>>()
    };
    // Baseline: bytes before the source started are not counted.
    assert_eq!(
        poll(&mut a, &[(1, (500, 50)), (9, (7, 7))]),
        vec![(10, 0, 0)]
    );
    // Growth of socket 1, socket 2 new (counts whole), socket 3 new for another pid.
    assert_eq!(
        poll(&mut a, &[(1, (600, 60)), (2, (30, 3)), (3, (1, 2))]),
        vec![(10, 130, 13), (20, 1, 2)]
    );
    // Socket 1 closed (its last growth stays counted), socket 2 reused with lower counters: counts as new.
    assert_eq!(
        poll(&mut a, &[(2, (5, 1)), (3, (1, 2))]),
        vec![(10, 135, 14), (20, 1, 2)]
    );
    // pid 20 now runs another program: its total starts over.
    let mut b = ByteAccum::default();
    let m1: HashMap<u64, (u64, u64)> = [(3, (0, 0))].into();
    b.update(&m1, |_| Some(p(20, "ssh")), 0);
    let m2: HashMap<u64, (u64, u64)> = [(3, (9, 9))].into();
    let got = b.update(&m2, |_| Some(p(20, "nc")), 0);
    assert_eq!((got[0].proc_.name.as_str(), got[0].bytes_in), ("nc", 9));
}

#[test]
fn sock_diag_request_and_reply_encoding() {
    let r = diag::request(libc::AF_INET6 as u8, libc::IPPROTO_TCP as u8, 7);
    assert_eq!(r.len(), 72);
    assert_eq!(u32::from_ne_bytes(r[0..4].try_into().unwrap()), 72);
    assert_eq!(u16::from_ne_bytes([r[4], r[5]]), 20, "SOCK_DIAG_BY_FAMILY");
    assert_eq!(u16::from_ne_bytes([r[6], r[7]]), 0x301, "REQUEST|DUMP");
    assert_eq!(&r[16..20], &[libc::AF_INET6 as u8, 6, 2, 0]);
    assert_eq!(&r[20..24], &[0xff; 4], "all states");

    // One inet_diag_msg (10.0.0.2:50000 → 93.184.216.34:443, established, inode 777) with a tcp_info attribute.
    let mut msg = vec![0u8; 72];
    msg[0] = libc::AF_INET as u8;
    msg[1] = 1;
    msg[4..6].copy_from_slice(&50_000u16.to_be_bytes());
    msg[6..8].copy_from_slice(&443u16.to_be_bytes());
    msg[8..12].copy_from_slice(&[10, 0, 0, 2]);
    msg[24..28].copy_from_slice(&[93, 184, 216, 34]);
    msg[68..72].copy_from_slice(&777u32.to_ne_bytes());
    let mut info = vec![0u8; 232];
    info[120..128].copy_from_slice(&1000u64.to_ne_bytes());
    info[128..136].copy_from_slice(&2000u64.to_ne_bytes());
    msg.extend_from_slice(&((4 + info.len()) as u16).to_ne_bytes());
    msg.extend_from_slice(&2u16.to_ne_bytes());
    msg.extend_from_slice(&info);
    let nl = |kind: u16, body: &[u8]| {
        let mut b = ((16 + body.len()) as u32).to_ne_bytes().to_vec();
        b.extend_from_slice(&kind.to_ne_bytes());
        b.extend_from_slice(&[0; 10]);
        b.extend_from_slice(body);
        b
    };
    let mut dgram = nl(20, &msg);
    dgram.extend(nl(3, &[0; 4]));
    let mut out = Vec::new();
    assert!(diag::parse_messages(&dgram, &mut out).unwrap());
    assert_eq!(
        out,
        vec![DiagSock {
            local: sa("10.0.0.2:50000"),
            remote: sa("93.184.216.34:443"),
            state: 1,
            inode: 777,
            bytes_acked: Some(1000),
            bytes_received: Some(2000),
        }]
    );
    let err = nl(2, &(-libc::EPERM).to_ne_bytes());
    assert_eq!(
        diag::parse_messages(&err, &mut out)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EPERM)
    );
    assert!(
        diag::parse_messages(&dgram[..20], &mut out).is_err(),
        "truncated"
    );
}

#[test]
fn live_sock_diag_sees_this_process_connection_and_bytes() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let mut c = TcpStream::connect(addr).unwrap();
    let (mut s, _) = l.accept().unwrap();
    let mut bytes = SockDiagBytes::default();
    let me = std::process::id();
    let before = bytes.poll().unwrap();
    assert!(
        before
            .iter()
            .filter(|b| b.proc_.pid == me)
            .all(|b| b.bytes_out == 0),
        "baseline"
    );
    c.write_all(&[7u8; 4000]).unwrap();
    let mut got = vec![0u8; 4000];
    s.read_exact(&mut got).unwrap();
    let after = bytes.poll().unwrap();
    let mine = after
        .iter()
        .find(|b| b.proc_.pid == me)
        .unwrap_or_else(|| panic!("{after:#?}"));
    assert!(mine.bytes_out >= 4000 && mine.bytes_in >= 4000, "{mine:?}");

    let mut src = ProcNetSockets::default();
    let rows = src.snapshot().unwrap();
    assert_eq!(src.name(), "sock_diag", "{:?}", src.blind_spots());
    let row = rows
        .iter()
        .find(|r| r.remote == Some(addr) && r.proc_.as_ref().is_some_and(|p| p.pid == me))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert_eq!(row.state.as_deref(), Some("established"));
    assert!(row.bytes_out.unwrap() >= 4000, "{row:?}");
}
