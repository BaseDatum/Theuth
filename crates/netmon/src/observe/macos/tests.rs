use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use super::ifaces::{IfList2, parse_iflist2};
use super::nettop::{NettopParser, NettopRow, NettopSource, backoff, to_proc_bytes};
use super::sockets::{LibprocSockets, SOCKET_FDINFO_SIZE, parse_socket_fdinfo, tcp_state};
use crate::observe::{IfaceSource, ProcBytesSource, SocketSource};
use crate::types::{ProcRef, Proto};

/// Real `nettop -P -L 3 -x -J bytes_in,bytes_out -s 1` output recorded on a pty on 333 (macOS 26.7.3).
const NETTOP_PTY: &str = include_str!("../../../tests/fixtures/observe/nettop_macos_pty.txt");

fn samples(text: &str) -> Vec<Vec<NettopRow>> {
    let mut p = NettopParser::default();
    let mut out: Vec<Vec<NettopRow>> = text
        .split_inclusive('\n')
        .filter_map(|l| p.line(l))
        .collect();
    out.extend(p.flush());
    out
}

#[test]
fn nettop_pty_fixture_parses_into_three_samples() {
    let s = samples(NETTOP_PTY);
    assert_eq!(s.len(), 3);
    assert_eq!(s.iter().map(Vec::len).sum::<usize>(), 169);
    let first = &s[0];
    assert_eq!(
        first[0],
        NettopRow {
            name: "launchd".into(),
            pid: 1,
            bytes_in: 0,
            bytes_out: 0
        }
    );
    let apsd = first.iter().find(|r| r.pid == 579).unwrap();
    assert_eq!(
        (apsd.name.as_str(), apsd.bytes_in, apsd.bytes_out),
        ("apsd", 11_318_009, 4_181_747)
    );
    let chrome = first.iter().find(|r| r.pid == 92376).unwrap();
    assert_eq!(
        (chrome.name.as_str(), chrome.bytes_in, chrome.bytes_out),
        ("Google Chrome f", 59_482, 72_096_027)
    );
    // Counters are cumulative: never lower in a later sample.
    for later in &s[1..] {
        for r in later {
            if let Some(e) = first.iter().find(|e| e.pid == r.pid) {
                assert!(
                    r.bytes_in >= e.bytes_in && r.bytes_out >= e.bytes_out,
                    "{r:?} < {e:?}"
                );
            }
        }
    }
}

#[test]
fn nettop_rows_split_from_the_right_and_follow_the_header() {
    let s = samples(
        "noise before any header\n,bytes_out,bytes_in,\r\nweird,name.v2.42,10,20,\r\nnot a row\nx.notapid,1,2,\n,bytes_out,bytes_in,\n",
    );
    assert_eq!(
        s,
        vec![vec![NettopRow {
            name: "weird,name.v2".into(),
            pid: 42,
            bytes_in: 20,
            bytes_out: 10
        }]]
    );
    // A partial sample is only returned by flush.
    let mut p = NettopParser::default();
    assert_eq!(p.line(",bytes_in,bytes_out,"), None);
    assert_eq!(p.line("curl.7,1,2,"), None);
    assert_eq!(p.flush().unwrap().len(), 1);
    assert_eq!(p.flush(), None);
}

#[test]
fn nettop_rows_become_proc_bytes_per_pid() {
    let rows = vec![
        NettopRow {
            name: "b".into(),
            pid: 9,
            bytes_in: 1,
            bytes_out: 2,
        },
        NettopRow {
            name: "a".into(),
            pid: 3,
            bytes_in: 5,
            bytes_out: 6,
        },
        NettopRow {
            name: "b".into(),
            pid: 9,
            bytes_in: 10,
            bytes_out: 20,
        },
    ];
    let got = to_proc_bytes(7, &rows, |pid, n| ProcRef {
        pid,
        name: format!("{n}!"),
        path: None,
        user: None,
    });
    let flat: Vec<_> = got
        .iter()
        .map(|p| {
            (
                p.ts,
                p.proc_.pid,
                p.proc_.name.as_str(),
                p.bytes_in,
                p.bytes_out,
            )
        })
        .collect();
    assert_eq!(flat, vec![(7, 3, "a!", 5, 6), (7, 9, "b!", 11, 22)]);
}

#[test]
fn restart_backoff_doubles_to_a_minute() {
    let secs: Vec<u64> = (0..10).map(|f| backoff(f).as_secs()).collect();
    assert_eq!(secs, vec![1, 1, 2, 4, 8, 16, 32, 60, 60, 60]);
}

/// A synthetic `socket_fdinfo` at the measured offsets.
fn fdinfo(
    family: i32,
    kind: i32,
    proto: i32,
    vflag: u8,
    l: ([u8; 16], u16),
    f: ([u8; 16], u16),
    state: i32,
) -> [u8; 792] {
    let mut b = [0u8; SOCKET_FDINFO_SIZE];
    let put = |b: &mut [u8; 792], at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
    put(&mut b, 24 + 156, &proto.to_ne_bytes());
    put(&mut b, 24 + 160, &family.to_ne_bytes());
    put(&mut b, 24 + 232, &kind.to_ne_bytes());
    let ini = 24 + 240;
    put(&mut b, ini, &f.1.to_be_bytes());
    put(&mut b, ini + 4, &l.1.to_be_bytes());
    b[ini + 24] = vflag;
    put(&mut b, ini + 32, &f.0);
    put(&mut b, ini + 48, &l.0);
    put(&mut b, ini + 80, &state.to_ne_bytes());
    b
}

fn v4(a: [u8; 4]) -> [u8; 16] {
    let mut o = [0u8; 16];
    o[12..].copy_from_slice(&a);
    o
}

#[test]
fn socket_fdinfo_offsets_decode_tcp_udp_and_v6() {
    let tcp = fdinfo(
        2,
        2,
        6,
        1,
        (v4([192, 168, 1, 5]), 50_123),
        (v4([142, 250, 74, 46]), 443),
        4,
    );
    let (proto, local, remote, state) = parse_socket_fdinfo(&tcp).unwrap();
    assert_eq!(proto, Proto::Tcp);
    assert_eq!(local, "192.168.1.5:50123".parse::<SocketAddr>().unwrap());
    assert_eq!(remote, Some("142.250.74.46:443".parse().unwrap()));
    assert_eq!(state, Some("established"));

    let six: [u8; 16] = "2a00:1450:4001:82a::200e"
        .parse::<std::net::Ipv6Addr>()
        .unwrap()
        .octets();
    let tcp6 = fdinfo(30, 2, 6, 2, ([0; 16], 8080), (six, 443), 2);
    let (_, local, remote, state) = parse_socket_fdinfo(&tcp6).unwrap();
    assert_eq!(local, "[::]:8080".parse::<SocketAddr>().unwrap());
    assert_eq!(
        remote,
        Some("[2a00:1450:4001:82a::200e]:443".parse().unwrap())
    );
    assert_eq!(state, Some("syn_sent"));

    // A dual-stack socket talking IPv4 reports plain IPv4 addresses.
    let mapped = fdinfo(
        30,
        2,
        6,
        1,
        (v4([10, 0, 0, 2]), 5000),
        (v4([1, 1, 1, 1]), 853),
        4,
    );
    assert_eq!(
        parse_socket_fdinfo(&mapped).unwrap().2,
        Some("1.1.1.1:853".parse().unwrap())
    );

    let udp = fdinfo(2, 1, 17, 1, ([0; 16], 5353), ([0; 16], 0), 0);
    assert_eq!(
        parse_socket_fdinfo(&udp),
        Some((Proto::Udp, "0.0.0.0:5353".parse().unwrap(), None, None))
    );

    assert_eq!(
        parse_socket_fdinfo(&fdinfo(1, 0, 0, 0, ([0; 16], 0), ([0; 16], 0), 0)),
        None,
        "unix socket"
    );
    assert_eq!(
        parse_socket_fdinfo(&fdinfo(2, 1, 1, 1, ([0; 16], 0), ([0; 16], 0), 0)),
        None,
        "icmp"
    );
    assert_eq!(tcp_state(1), "listen");
    assert_eq!(tcp_state(10), "time_wait");
}

#[test]
fn libproc_snapshot_sees_this_process_tcp_connection() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let mut c = TcpStream::connect(addr).unwrap();
    let (mut s, _) = l.accept().unwrap();
    c.write_all(b"x").unwrap();
    let mut one = [0u8; 1];
    s.read_exact(&mut one).unwrap();

    let mut src = LibprocSockets::default();
    let rows = src.snapshot().unwrap();
    let me = std::process::id();
    let mine: Vec<_> = rows
        .iter()
        .filter(|r| r.proc_.as_ref().is_some_and(|p| p.pid == me))
        .collect();
    let client = mine
        .iter()
        .find(|r| r.remote == Some(addr) && r.local == c.local_addr().unwrap())
        .unwrap_or_else(|| panic!("no client row among {mine:#?}"));
    assert_eq!(client.proto, Proto::Tcp);
    assert_eq!(client.state.as_deref(), Some("established"));
    let p = client.proc_.as_ref().unwrap();
    assert!(
        p.path.as_deref().is_some_and(|x| x.starts_with('/')),
        "{p:?}"
    );
    assert!(
        mine.iter()
            .any(|r| r.local == addr && r.state.as_deref() == Some("listen"))
    );
    // Root daemons (launchd, mDNSResponder) are invisible to a user: they show up only as a blind spot.
    assert!(
        rows.iter()
            .all(|r| r.proc_.as_ref().is_some_and(|p| p.pid != 1))
    );
    assert!(src.blind_spots()[0].contains("other users or root"));
}

#[test]
fn nettop_source_samples_and_its_child_dies_with_it() {
    let mut src = NettopSource::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    let rows = loop {
        let rows = src.poll().unwrap();
        if !rows.is_empty() || Instant::now() > deadline {
            break rows;
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    assert!(
        rows.iter()
            .any(|r| r.proc_.pid == 1 && r.proc_.name == "launchd"),
        "{rows:#?}"
    );
    assert!(src.starts() >= 1);
    // The next one-shot child starts SAMPLE_EVERY after the previous start and lives for tens of milliseconds
    // (`-n`: no name resolution).
    let until = Instant::now() + super::nettop::SAMPLE_EVERY + Duration::from_secs(3);
    while src.child_pid().is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    let pid = src.child_pid().expect("nettop running") as i32;
    drop(src);
    // SAFETY: signal 0 only probes whether the pid exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    assert!(!alive, "nettop {pid} survived the source");
}

#[test]
fn interface_counters_include_loopback() {
    let rows = IfList2.poll().unwrap();
    let lo = rows
        .iter()
        .find(|r| r.name == "lo0")
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(lo.bytes_in > 0 && lo.packets_in > 0, "{lo:?}");
    assert!(parse_iflist2(&[], 0, |_| None).is_empty());
    assert!(
        parse_iflist2(&[4, 0, 5, 0x12, 9, 9], 0, |_| None).is_empty(),
        "truncated record"
    );
}

/// Proof run (owner's 30-second sampler): `NETMON_SAMPLER_SECS=30 NETMON_SAMPLER_OUT=<file> cargo test -p netmon
/// sampler_proof -- --ignored --nocapture`. Writes one JSON line per poll (top 10 processes by bytes since start).
#[test]
#[ignore = "proof run on a real Mac; writes NETMON_SAMPLER_OUT"]
fn sampler_proof() {
    let secs: u64 = std::env::var("NETMON_SAMPLER_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    let out =
        std::env::var("NETMON_SAMPLER_OUT").unwrap_or_else(|_| "/tmp/netmon-sampler.jsonl".into());
    let mut f = std::fs::File::create(&out).unwrap();
    let mut src = NettopSource::default();
    let mut ifs = IfList2;
    let start = Instant::now();
    let mut base: std::collections::HashMap<u32, (u64, u64)> = Default::default();
    let mut polls = 0;
    while start.elapsed() < Duration::from_secs(secs) {
        let rows = src.poll().unwrap();
        let iface = ifs.poll().unwrap();
        if !rows.is_empty() {
            polls += 1;
            let mut d: Vec<_> = rows
                .iter()
                .map(|r| {
                    let b = *base.entry(r.proc_.pid).or_insert((r.bytes_in, r.bytes_out));
                    (
                        r.bytes_in.saturating_sub(b.0) + r.bytes_out.saturating_sub(b.1),
                        r,
                    )
                })
                .collect();
            d.sort_by_key(|x| std::cmp::Reverse(x.0));
            let top: Vec<_> = d
                .iter()
                .take(10)
                .map(|(delta, r)| serde_json::json!({"pid": r.proc_.pid, "name": r.proc_.name, "path": r.proc_.path, "bytes_since_start": delta, "bytes_in": r.bytes_in, "bytes_out": r.bytes_out}))
                .collect();
            let en0 = iface.iter().find(|i| i.name == "en0");
            let line = serde_json::json!({"t_s": start.elapsed().as_secs_f64(), "ts": rows[0].ts, "processes": rows.len(), "top": top, "en0": en0});
            writeln!(f, "{line}").unwrap();
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // SAFETY: getrusage fills a zeroed rusage.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: RUSAGE_CHILDREN of this process into `ru`.
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut ru) };
    let cpu = ru.ru_utime.tv_sec as f64
        + ru.ru_stime.tv_sec as f64
        + (ru.ru_utime.tv_usec + ru.ru_stime.tv_usec) as f64 / 1e6;
    let samples: std::collections::BTreeSet<i64> = std::fs::read_to_string(&out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()?["ts"].as_i64())
        .collect();
    println!(
        "sampler: {polls} polls in {secs}s, {} distinct nettop samples, nettop starts {}, reaped children CPU {cpu:.2}s, blind spots {:?}",
        samples.len(),
        src.starts(),
        src.blind_spots()
    );
    assert!(polls as u64 >= secs / 2, "only {polls} polls");
    assert!(
        samples.len() as u64 >= secs / 6,
        "only {} samples",
        samples.len()
    );
}
