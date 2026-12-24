//! Apple `DLT_PKTAP` (258) header parser and decoder (design 251 Part C FC1, lane `L1-formats-live`).
//!
//! Frozen contract: lane `L1-formats-live` owns this file and replaces every `todo!()` body while
//! keeping all public items and signatures unchanged.

use pcap_file::DataLink;

use crate::decode::Decoded;

/// Link type of macOS PKTAP frames (`LINKTYPE_PKTAP`).
pub const DLT_PKTAP: u32 = 258;

/// Minimum length in bytes of a valid Apple PKTAP v1 header.
pub const PKTAP_MIN_HEADER: usize = 108;

/// Parsed metadata from an Apple `DLT_PKTAP` header preceding the inner link-layer frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PktapHeader {
    /// Total byte length of the PKTAP header (offset where the inner link-layer frame starts).
    pub header_len: usize,
    /// Inner link type (`DataLink` numeric value, e.g. `1` for Ethernet, `0` for BSD loopback, `12` for raw IP).
    pub inner_dlt: u32,
    /// Interface name carried in the PKTAP header (e.g. `"en0"`).
    pub iface: String,
    /// Process id (`pid`, falling back to effective `e_pid` when `pid <= 0`).
    pub pid: Option<u32>,
    /// Process command name (`comm`, falling back to effective `e_comm` when `comm` is empty).
    pub comm: Option<String>,
}

fn read_u32_le(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn read_i32_le(data: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn cstr_trimmed(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// Parse the leading Apple `DLT_PKTAP` header from `data`.
///
/// Layout (little-endian, Darwin `net/pktap.h` `pktap_header`):
/// - `0..4`: `pth_length: u32` (must be `>= PKTAP_MIN_HEADER` and `<= data.len()`)
/// - `4..8`: `pth_type_next: u32` (`1` = packet, `0` = no inner packet)
/// - `8..12`: `pth_dlt: u32` (inner link type: `1` Ethernet, `0` NULL, `12` RAW, etc.)
/// - `12..36`: `pth_ifname: [u8; 24]` (NUL-terminated interface name)
/// - `36..40`: `pth_flags: u32`
/// - `40..44`: `pth_protocol_family: u32`
/// - `44..48`: `pth_frame_pre_length: u32`
/// - `52..56`: `pth_pid: i32` (`-1` or `0` = unknown)
/// - `56..76`: `pth_comm: [u8; 20]` (NUL-terminated process name)
/// - `84..88`: `pth_epid: i32` (effective pid, fallback when `pth_pid <= 0`)
/// - `88..108`: `pth_ecomm: [u8; 20]` (effective comm, fallback when `pth_comm` is empty)
pub fn parse_pktap_header(data: &[u8]) -> Result<PktapHeader, String> {
    if data.len() < 4 {
        return Err("pktap header truncated (< 4 bytes)".into());
    }
    let header_len = read_u32_le(data, 0) as usize;
    if header_len < PKTAP_MIN_HEADER {
        return Err(format!(
            "pktap header length {header_len} smaller than minimum {PKTAP_MIN_HEADER}"
        ));
    }
    if header_len > data.len() {
        return Err(format!(
            "pktap header length {header_len} exceeds captured length {}",
            data.len()
        ));
    }

    let inner_dlt = read_u32_le(data, 8);
    let iface = cstr_trimmed(&data[12..36]);

    let raw_pid = read_i32_le(data, 52);
    let mut pid = (raw_pid > 0).then_some(raw_pid as u32);
    if pid.is_none() {
        let raw_epid = read_i32_le(data, 84);
        if raw_epid > 0 {
            pid = Some(raw_epid as u32);
        }
    }

    let raw_comm = cstr_trimmed(&data[56..76]);
    let mut comm = (!raw_comm.is_empty()).then_some(raw_comm);
    if comm.is_none() {
        let raw_ecomm = cstr_trimmed(&data[88..108]);
        if !raw_ecomm.is_empty() {
            comm = Some(raw_ecomm);
        }
    }

    Ok(PktapHeader {
        header_len,
        inner_dlt,
        iface,
        pid,
        comm,
    })
}

/// Decode one `DLT_PKTAP` frame: parse the PKTAP metadata header, decode the inner frame with
/// `crate::decode::decode`, prepend `"pktap"` to `Decoded.stack`, and attach `pid` and `comm`.
pub fn decode_pktap(data: &[u8], orig_len: u32) -> Decoded {
    let hdr = match parse_pktap_header(data) {
        Ok(h) => h,
        Err(err) => {
            return Decoded {
                stack: vec!["pktap"],
                malformed: Some(err),
                ..Default::default()
            };
        }
    };

    if hdr.inner_dlt == DLT_PKTAP {
        return Decoded {
            stack: vec!["pktap"],
            malformed: Some("nested pktap header".into()),
            pid: hdr.pid,
            comm: hdr.comm,
            ..Default::default()
        };
    }

    let inner = &data[hdr.header_len..];
    let inner_orig_len = orig_len.saturating_sub(hdr.header_len as u32);
    if inner.is_empty() {
        return Decoded {
            stack: vec!["pktap"],
            pid: hdr.pid,
            comm: hdr.comm,
            ..Default::default()
        };
    }

    let inner_dl = DataLink::from(hdr.inner_dlt);
    let mut d = crate::decode::decode(inner_dl, inner, inner_orig_len);
    d.payload_off += hdr.header_len;
    d.ip_off = d.ip_off.map(|o| o + hdr.header_len);
    d.l4_off = d.l4_off.map(|o| o + hdr.header_len);
    if let Some(arp) = &mut d.arp {
        arp.off += hdr.header_len;
    }
    d.stack.insert(0, "pktap");
    d.pid = hdr.pid;
    d.comm = hdr.comm;
    d
}
