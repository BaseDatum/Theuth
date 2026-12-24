//! Apple `DLT_PKTAP` (258) header parser and decoder (design 251 Part C FC1, lane `L1-formats-live`).
//!
//! Frozen contract: lane `L1-formats-live` owns this file and replaces every `todo!()` body while
//! keeping all public items and signatures unchanged.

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

/// Parse the leading Apple `DLT_PKTAP` header from `data`.
///
/// Layout (little-endian, Darwin `net/pktap.h` `pktap_header`):
/// - `0..4`: `pth_length: u32` (must be `>= PKTAP_MIN_HEADER` and `<= data.len()`)
/// - `4..8`: `pth_type_next: u32` (`1` = packet, `0` = no inner packet)
/// - `8..12`: `pth_dlt: u32` (outer DLT, typically `258` or inner DLT in older builds — see `44..48`)
/// - `12..36`: `pth_ifname: [u8; 24]` (NUL-terminated interface name)
/// - `36..40`: `pth_flags: u32`
/// - `40..44`: `pth_protocol_family: u32`
/// - `44..48`: `pth_frame_pre_length: u32` (or inner DLT depending on `pth_dlt`; lane L1 handles standard Darwin layout cleanly and documents exact byte offsets in tests)
/// - `52..56`: `pth_pid: i32` (`-1` or `0` = unknown)
/// - `56..76`: `pth_comm: [u8; 20]` (NUL-terminated process name)
/// - `84..88`: `pth_epid: i32` (effective pid, optional when `header_len >= 108`)
/// - `88..108`: `pth_ecomm: [u8; 20]` (effective comm, optional when `header_len >= 108`)
pub fn parse_pktap_header(_data: &[u8]) -> Result<PktapHeader, String> {
    todo!("lane L1-formats-live")
}

/// Decode one `DLT_PKTAP` frame: parse the PKTAP metadata header, decode the inner frame with
/// `crate::decode::decode`, prepend `"pktap"` to `Decoded.stack`, and attach `pid` and `comm`.
pub fn decode_pktap(_data: &[u8], _orig_len: u32) -> Decoded {
    todo!("lane L1-formats-live")
}
