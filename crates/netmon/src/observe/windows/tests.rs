use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};

use windows_sys::Win32::NetworkManagement::IpHelper::{
    MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
};

use super::ifaces::wanted;
use super::proc::{ProcTable, short_name};
use super::sockets::{IpHelperSockets, remote, tcp_state, tcp4_row, tcp6_row, v4};
use crate::observe::{IfaceSource, SocketSource};
use crate::types::Proto;

/// Network-order port as the tables store it (low 16 bits).
fn port(p: u16) -> u32 {
    u32::from(p.to_be())
}

/// Network-order IPv4 address as the tables store it.
fn addr(ip: [u8; 4]) -> u32 {
    u32::from_ne_bytes(ip)
}

#[test]
fn tcp_states_map_to_names() {
    let names: Vec<_> = (1..=12).map(tcp_state).collect();
    assert_eq!(
        names,
        [
            "closed",
            "listen",
            "syn_sent",
            "syn_received",
            "established",
            "fin_wait_1",
            "fin_wait_2",
            "close_wait",
            "closing",
            "last_ack",
            "time_wait",
            "delete_tcb"
        ]
    );
    assert_eq!(tcp_state(0), "unknown");
    assert_eq!(tcp_state(99), "unknown");
}

#[test]
fn table_addresses_decode() {
    assert_eq!(
        v4(addr([192, 168, 8, 53]), port(443)),
        "192.168.8.53:443".parse::<SocketAddr>().unwrap()
    );
    // Only the low 16 bits are the port.
    assert_eq!(
        v4(addr([10, 0, 0, 1]), port(80) | 0xabcd_0000),
        "10.0.0.1:80".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(remote(v4(0, 0)), None);
    assert!(remote(v4(addr([1, 1, 1, 1]), port(53))).is_some());
}

#[test]
fn rows_convert() {
    let r = MIB_TCPROW_OWNER_PID {
        dwState: 5,
        dwLocalAddr: addr([127, 0, 0, 1]),
        dwLocalPort: port(5000),
        dwRemoteAddr: addr([93, 184, 215, 14]),
        dwRemotePort: port(443),
        dwOwningPid: 1234,
    };
    let (row, pid) = tcp4_row(&r);
    assert_eq!(pid, 1234);
    assert_eq!(row.proto, Proto::Tcp);
    assert_eq!(row.state.as_deref(), Some("established"));
    assert_eq!(row.remote, Some("93.184.215.14:443".parse().unwrap()));
    assert_eq!((row.bytes_in, row.bytes_out), (None, None));

    let mut local = [0u8; 16];
    local[15] = 1;
    let r6 = MIB_TCP6ROW_OWNER_PID {
        ucLocalAddr: local,
        dwLocalScopeId: 0,
        dwLocalPort: port(8080),
        ucRemoteAddr: [0; 16],
        dwRemoteScopeId: 0,
        dwRemotePort: 0,
        dwState: 2,
        dwOwningPid: 4,
    };
    let (row, _) = tcp6_row(&r6);
    assert_eq!(row.local, "[::1]:8080".parse().unwrap());
    assert_eq!(row.remote, None);
    assert_eq!(row.state.as_deref(), Some("listen"));
}

#[test]
fn filter_interfaces_and_down_ones_are_skipped() {
    assert!(wanted(0b1, true));
    assert!(!wanted(0b11, true), "filter interface");
    assert!(!wanted(0b1, false), "not up");
}

#[test]
fn live_table_has_this_process_sockets() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let laddr = listener.local_addr().unwrap();
    let client = TcpStream::connect(laddr).unwrap();
    let caddr = client.local_addr().unwrap();
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let uaddr = udp.local_addr().unwrap();
    let me = std::process::id();

    let mut src = IpHelperSockets::new();
    let rows = src.snapshot().unwrap();
    let mine: Vec<_> = rows
        .iter()
        .filter(|r| r.proc_.as_ref().is_some_and(|p| p.pid == me))
        .collect();

    let listen = mine
        .iter()
        .find(|r| r.local == laddr && r.proto == Proto::Tcp)
        .expect("listener row");
    assert_eq!(listen.state.as_deref(), Some("listen"));
    assert_eq!(listen.remote, None);
    let conn = mine.iter().find(|r| r.local == caddr).expect("client row");
    assert_eq!(conn.state.as_deref(), Some("established"));
    assert_eq!(conn.remote, Some(laddr));
    let u = mine.iter().find(|r| r.local == uaddr).expect("udp row");
    assert_eq!(
        (u.proto, u.state.as_deref(), u.remote),
        (Proto::Udp, None, None)
    );

    let p = listen.proc_.as_ref().unwrap();
    let exe = std::env::current_exe().unwrap();
    assert_eq!(p.name, exe.file_stem().unwrap().to_string_lossy());
    assert!(
        p.path
            .as_deref()
            .is_some_and(|path| path.eq_ignore_ascii_case(&exe.to_string_lossy())),
        "{p:?}"
    );
    assert!(p.user.as_deref().is_some_and(|u| u.contains('\\')), "{p:?}");
    assert!(
        src.blind_spots()
            .iter()
            .any(|b| b.contains("bytes per socket"))
    );
    assert!(rows.iter().any(|r| {
        r.remote
            .is_some_and(|a| a.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST))
    }));
    drop((listener, client, udp));
}

#[test]
fn processes_resolve_by_pid() {
    let mut t = ProcTable::new();
    t.refresh();
    assert_eq!(t.get(0), None);
    let system = t.get(4).expect("System");
    assert_eq!(system.name, "System");
    let me = t.get(std::process::id()).unwrap();
    assert!(me.path.is_some());
    assert_eq!(short_name("firefox.EXE"), "firefox");
    assert_eq!(short_name("Registry"), "Registry");
    assert_eq!(short_name(".exe"), ".exe");
}

#[test]
fn live_interfaces_report_counters() {
    let rows = super::ifaces::IfTable.poll().unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|r| !r.name.is_empty() && r.ts > 0));
    assert!(!rows.iter().any(|r| r.name.contains("Filter-")), "{rows:?}");
}

#[test]
fn platform_has_the_windows_sources() {
    let o = crate::observe::platform();
    let names = o.names();
    assert!(names.iter().any(|n| n == "iphlpapi"), "{names:?}");
    assert!(names.iter().any(|n| n == "dns_client_log"), "{names:?}");
    assert_eq!(o.ifaces.len(), 1);
}

/// P50 proof run (`cargo test -p netmon --lib windows_proof -- --ignored --nocapture`): what the Windows sources
/// see right now, as JSON, until the `net_*` tools of the other lanes are merged.
#[test]
#[ignore = "proof run on a real Windows machine; prints live data"]
fn windows_proof() {
    let mut o = crate::observe::platform();
    println!("sources: {}", serde_json::to_string(&o.names()).unwrap());
    let rows = o.sockets[0].snapshot().unwrap();
    let mut by_proc: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    for r in &rows {
        let name = r
            .proc_
            .as_ref()
            .map_or("(none)".to_owned(), |p| p.name.clone());
        let e = by_proc.entry(name).or_default();
        e.0 += 1;
        if r.remote.is_some() {
            e.1 += 1;
        }
    }
    println!(
        "sockets: {} rows; per process (sockets, with remote): {}",
        rows.len(),
        serde_json::to_string(&by_proc).unwrap()
    );
    let browser: Vec<_> = rows
        .iter()
        .filter(|r| {
            r.proc_
                .as_ref()
                .is_some_and(|p| p.name.starts_with("firefox") || p.name.starts_with("msedge"))
        })
        .take(15)
        .collect();
    println!(
        "browser rows (first 15): {}",
        serde_json::to_string_pretty(&browser).unwrap()
    );
    let ifaces = o.ifaces[0].poll().unwrap();
    println!(
        "interfaces: {}",
        serde_json::to_string_pretty(&ifaces).unwrap()
    );
    for d in &mut o.dns {
        let first = d.poll();
        println!(
            "dns source {}: first poll {:?}",
            d.name(),
            first.map(|v| v.len())
        );
    }
    println!(
        "blind_spots: {}",
        serde_json::to_string_pretty(&o.blind_spots()).unwrap()
    );
}
