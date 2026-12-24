//! `theuth-netcapd` as a library: the request loop ([`server`]), peer checks ([`auth`]) and this OS's capture
//! backend ([`backend`]). The binary (`main.rs`) only parses arguments and accepts connections.

pub mod auth;
pub mod pcap_sys;
pub mod pipe;
pub mod server;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

use server::{CaptureBackend, NullBackend};

/// This OS's backend, else [`NullBackend`].
pub fn backend() -> Box<dyn CaptureBackend> {
    #[cfg(target_os = "macos")]
    let b = macos::backend();
    #[cfg(target_os = "linux")]
    let b = linux::backend();
    #[cfg(target_os = "windows")]
    let b = windows::backend();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let b: Option<Box<dyn CaptureBackend>> = None;
    b.unwrap_or_else(|| Box::new(NullBackend))
}
