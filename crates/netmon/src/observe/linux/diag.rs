//! sock_diag (`NETLINK_SOCK_DIAG`, `inet_diag`, sock_diag(7)) over a raw netlink socket: every socket of the
//! namespace with its inode, and for TCP the `tcp_info` byte counters (`INET_DIAG_INFO`). Unprivileged.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const NETLINK_SOCK_DIAG: i32 = 4;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLMSG_HDRLEN: usize = 16;
/// `sizeof(struct inet_diag_msg)`.
const DIAG_MSG_LEN: usize = 72;
/// `INET_DIAG_INFO` attribute (a `struct tcp_info`).
const INET_DIAG_INFO: u16 = 2;
/// `offsetof(struct tcp_info, tcpi_bytes_acked)` / `tcpi_bytes_received` (Linux ≥ 4.1 / 4.2).
const TCPI_BYTES_ACKED: usize = 120;
const TCPI_BYTES_RECEIVED: usize = 128;

/// One socket from a dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiagSock {
    pub local: SocketAddr,
    pub remote: SocketAddr,
    /// Kernel `TCP_*` state number.
    pub state: u8,
    pub inode: u64,
    /// `tcpi_bytes_acked` (≈ bytes sent), TCP only.
    pub bytes_acked: Option<u64>,
    /// `tcpi_bytes_received`, TCP only.
    pub bytes_received: Option<u64>,
}

/// `SOCK_DIAG_BY_FAMILY` dump request for `family` (`AF_INET`/`AF_INET6`) and `proto`, all states, asking for
/// `INET_DIAG_INFO`.
pub(super) fn request(family: u8, proto: u8, seq: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(NLMSG_HDRLEN + 56);
    b.extend_from_slice(&((NLMSG_HDRLEN + 56) as u32).to_ne_bytes());
    b.extend_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    b.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    b.extend_from_slice(&seq.to_ne_bytes());
    b.extend_from_slice(&0u32.to_ne_bytes());
    // inet_diag_req_v2: family, protocol, ext, pad, states, id (48 bytes of zeros: any socket).
    b.extend_from_slice(&[family, proto, 1 << (INET_DIAG_INFO - 1), 0]);
    b.extend_from_slice(&u32::MAX.to_ne_bytes());
    b.extend_from_slice(&[0u8; 48]);
    b
}

/// Parse one datagram of netlink messages into `out`; `Ok(true)` once `NLMSG_DONE` arrives.
pub(super) fn parse_messages(mut buf: &[u8], out: &mut Vec<DiagSock>) -> io::Result<bool> {
    while buf.len() >= NLMSG_HDRLEN {
        let len = u32::from_ne_bytes(buf[0..4].try_into().unwrap_or_default()) as usize;
        let kind = u16::from_ne_bytes([buf[4], buf[5]]);
        if len < NLMSG_HDRLEN || len > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated netlink message",
            ));
        }
        let body = &buf[NLMSG_HDRLEN..len];
        match kind {
            NLMSG_DONE => return Ok(true),
            NLMSG_ERROR => {
                let errno = body
                    .get(0..4)
                    .map_or(0, |e| i32::from_ne_bytes(e.try_into().unwrap_or_default()));
                if errno != 0 {
                    return Err(io::Error::from_raw_os_error(-errno));
                }
                return Ok(true);
            }
            SOCK_DIAG_BY_FAMILY => out.extend(parse_diag_msg(body)),
            _ => {}
        }
        buf = &buf[align4(len).min(buf.len())..];
    }
    Ok(false)
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// One `inet_diag_msg` and its attributes.
fn parse_diag_msg(b: &[u8]) -> Option<DiagSock> {
    if b.len() < DIAG_MSG_LEN {
        return None;
    }
    let family = b[0];
    let addr = |at: usize| -> Option<IpAddr> {
        Some(match family as i32 {
            libc::AF_INET => IpAddr::V4(Ipv4Addr::new(b[at], b[at + 1], b[at + 2], b[at + 3])),
            libc::AF_INET6 => {
                let o: [u8; 16] = b[at..at + 16].try_into().ok()?;
                let v6 = Ipv6Addr::from(o);
                v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)
            }
            _ => return None,
        })
    };
    // id: sport(2, BE) dport(2, BE) src(16) dst(16) if(4) cookie(8), at offset 4.
    let local = SocketAddr::new(addr(8)?, u16::from_be_bytes([b[4], b[5]]));
    let remote = SocketAddr::new(addr(24)?, u16::from_be_bytes([b[6], b[7]]));
    let u32_at = |at: usize| u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let mut s = DiagSock {
        local,
        remote,
        state: b[1],
        inode: u32_at(68) as u64,
        bytes_acked: None,
        bytes_received: None,
    };
    let mut attrs = &b[DIAG_MSG_LEN..];
    while attrs.len() >= 4 {
        let len = u16::from_ne_bytes([attrs[0], attrs[1]]) as usize;
        let kind = u16::from_ne_bytes([attrs[2], attrs[3]]);
        if len < 4 || len > attrs.len() {
            break;
        }
        let data = &attrs[4..len];
        if kind == INET_DIAG_INFO && data.len() >= TCPI_BYTES_RECEIVED + 8 {
            let u64_at = |at: usize| data[at..at + 8].try_into().ok().map(u64::from_ne_bytes);
            s.bytes_acked = u64_at(TCPI_BYTES_ACKED);
            s.bytes_received = u64_at(TCPI_BYTES_RECEIVED);
        }
        attrs = &attrs[align4(len).min(attrs.len())..];
    }
    Some(s)
}

/// Dump every `proto` socket of `family` in this network namespace.
pub(super) fn dump(family: u8, proto: u8) -> io::Result<Vec<DiagSock>> {
    // SAFETY: plain socket(2); the result is checked and owned below.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            NETLINK_SOCK_DIAG,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor we own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let req = request(family, proto, 1);
    // SAFETY: zeroed sockaddr_nl is valid; only the family is set (pid 0 = the kernel).
    let mut sa: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    sa.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    // SAFETY: `req` and `sa` are valid for the lengths given.
    let sent = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            req.as_ptr().cast(),
            req.len(),
            0,
            (&raw const sa).cast(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // SAFETY: `buf` is writable for its length.
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 || parse_messages(&buf[..n as usize], &mut out)? {
            return Ok(out);
        }
        if out.len() > crate::observe::MAX_SOCKETS {
            return Ok(out);
        }
    }
}
