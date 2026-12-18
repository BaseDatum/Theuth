//! Interface counters from `sysctl(CTL_NET, PF_ROUTE, 0, 0, NET_RT_IFLIST2, 0)`: `if_msghdr2` records with 64-bit
//! `if_data64` counters (`getifaddrs`' `if_data` is 32-bit and wraps at 4 GiB).

use std::ffi::{CStr, c_char, c_void};

use super::now_ms;
use crate::observe::IfaceSource;
use crate::types::IfaceCounters;

/// `sysctl NET_RT_IFLIST2` interface counters.
pub(super) struct IfList2;

impl IfaceSource for IfList2 {
    fn poll(&mut self) -> anyhow::Result<Vec<IfaceCounters>> {
        let buf = sysctl_iflist2()?;
        Ok(parse_iflist2(&buf, now_ms(), index_name))
    }
}

fn sysctl_iflist2() -> anyhow::Result<Vec<u8>> {
    let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
    for _ in 0..4 {
        let mut len: libc::size_t = 0;
        // SAFETY: size query with a null buffer.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                6,
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut buf = vec![0u8; len + 4096];
        let mut got = buf.len();
        // SAFETY: `buf` is writable for `got` bytes.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                6,
                buf.as_mut_ptr().cast::<c_void>(),
                &mut got,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 {
            buf.truncate(got);
            return Ok(buf);
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOMEM) {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    anyhow::bail!("sysctl NET_RT_IFLIST2 kept growing")
}

/// Walk the routing messages; `RTM_IFINFO2` records become counters named by `name(ifm_index)`.
pub(super) fn parse_iflist2(
    buf: &[u8],
    ts: i64,
    name: impl Fn(u16) -> Option<String>,
) -> Vec<IfaceCounters> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 4 <= buf.len() {
        let len = u16::from_ne_bytes([buf[at], buf[at + 1]]) as usize;
        if len == 0 || at + len > buf.len() {
            break;
        }
        if buf[at + 3] as i32 == libc::RTM_IFINFO2 && len >= size_of::<libc::if_msghdr2>() {
            // SAFETY: at least `size_of::<if_msghdr2>()` bytes remain; read unaligned from the byte buffer.
            let m: libc::if_msghdr2 =
                unsafe { std::ptr::read_unaligned(buf[at..].as_ptr().cast()) };
            let d = &m.ifm_data;
            out.push(IfaceCounters {
                ts,
                name: name(m.ifm_index).unwrap_or_else(|| format!("if{}", m.ifm_index)),
                bytes_in: d.ifi_ibytes,
                bytes_out: d.ifi_obytes,
                packets_in: d.ifi_ipackets,
                packets_out: d.ifi_opackets,
            });
        }
        at += len;
    }
    out
}

fn index_name(index: u16) -> Option<String> {
    let mut buf = [0 as c_char; libc::IF_NAMESIZE];
    // SAFETY: `buf` holds IF_NAMESIZE bytes as `if_indextoname` requires.
    let p = unsafe { libc::if_indextoname(index as u32, buf.as_mut_ptr()) };
    if p.is_null() {
        return None;
    }
    // SAFETY: on success `buf` holds a NUL-terminated name.
    Some(
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}
