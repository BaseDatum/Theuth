//! Existing-access capture backend (first path, design 251 Part C D2-2, lane `L2-capture-tools`):
//! uses BPF devices the user can already read (macOS ChmodBPF / `access_bpf`), Linux `CAP_NET_RAW`,
//! or user-installed Windows Npcap (`wpcap.dll`) without requiring `theuth-netcapd`.

use std::net::IpAddr;

use netcap_proto::Iface;

use super::pcap_dl::PcapLib;

/// Probe whether this unprivileged process can open a capture device via existing OS access.
/// Returns `Some("bpf" | "libpcap" | "npcap")` when usable, else `None`.
pub fn probe_existing_access() -> Option<&'static str> {
    #[cfg(target_os = "ios")]
    {
        None
    }

    #[cfg(target_os = "macos")]
    {
        if macos_bpf_accessible() && PcapLib::load().is_ok() {
            Some("bpf")
        } else {
            None
        }
    }

    #[cfg(target_os = "windows")]
    {
        if PcapLib::load().is_ok() {
            Some("npcap")
        } else {
            None
        }
    }

    #[cfg(target_os = "linux")]
    {
        if linux_has_cap_net_raw()
            && PcapLib::load()
                .and_then(|lib| lib.list_ifaces())
                .is_ok_and(|ifaces| !ifaces.is_empty())
        {
            Some("libpcap")
        } else {
            None
        }
    }

    #[cfg(not(any(
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    )))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_bpf_accessible() -> bool {
    const EBUSY: i32 = 16;
    for idx in 0..=15 {
        let path = format!("/dev/bpf{idx}");
        match std::fs::File::open(&path) {
            Ok(_) => return true,
            Err(e)
                if e.kind() != std::io::ErrorKind::PermissionDenied
                    && e.raw_os_error() == Some(EBUSY) =>
            {
                return true;
            }
            Err(_) => {}
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn linux_has_cap_net_raw() -> bool {
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return false;
    };
    const CAP_NET_RAW_MASK: u64 = 1u64 << 13;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("CapEff:")
            && let Ok(bits) = u64::from_str_radix(rest.trim(), 16)
        {
            return (bits & CAP_NET_RAW_MASK) != 0;
        }
    }
    false
}

/// List interfaces visible to the existing-access backend.
pub fn list_ifaces() -> Result<(String, Vec<Iface>), String> {
    let backend = probe_existing_access()
        .ok_or_else(|| "existing packet capture access is not available".to_owned())?;
    let lib = PcapLib::load()?;
    let ifaces = lib.list_ifaces()?;
    Ok((backend.to_owned(), ifaces))
}

fn is_loopback_name(name: &str) -> bool {
    matches!(name, "lo" | "lo0") || name.to_ascii_lowercase().contains("loopback")
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn has_non_link_local_addr(iface: &Iface) -> bool {
    iface.addrs.iter().any(|raw| {
        let cleaned = raw
            .split('/')
            .next()
            .unwrap_or(raw)
            .split('%')
            .next()
            .unwrap_or(raw)
            .trim();
        cleaned
            .parse::<IpAddr>()
            .ok()
            .is_some_and(|ip| !ip.is_loopback() && !ip.is_unspecified() && !is_link_local(ip))
    })
}

/// Local source address the kernel would use for internet traffic: a connected UDP socket sends nothing,
/// it only resolves the route. `None` offline or without any default route.
fn default_route_local_ip() -> Option<IpAddr> {
    let probe = |bind: &str, peer: &str| {
        let sock = std::net::UdpSocket::bind(bind).ok()?;
        sock.connect(peer).ok()?;
        let ip = sock.local_addr().ok()?.ip();
        (!ip.is_unspecified()).then_some(ip)
    };
    probe("0.0.0.0:0", "1.1.1.1:53").or_else(|| probe("[::]:0", "[2606:4700:4700::1111]:53"))
}

fn iface_has_ip(iface: &Iface, ip: IpAddr) -> bool {
    iface.addrs.iter().any(|raw| {
        let cleaned = raw.split(['/', '%']).next().unwrap_or(raw).trim();
        cleaned.parse::<IpAddr>().ok() == Some(ip)
    })
}

/// Pick the best default interface when `iface` is `None` or `"auto"`: the one carrying the default
/// route (a Mac on Ethernet `en14` with Wi-Fi `en0` also up captures on `en14`), else by name heuristics.
pub fn pick_default_iface(ifaces: &[Iface]) -> Option<String> {
    pick_default_iface_with(ifaces, default_route_local_ip())
}

/// [`pick_default_iface`] with the default route's local address given (`None`: name heuristics only).
pub fn pick_default_iface_with(ifaces: &[Iface], route_ip: Option<IpAddr>) -> Option<String> {
    if let Some(ip) = route_ip
        && let Some(found) = ifaces.iter().find(|i| i.up && iface_has_ip(i, ip))
    {
        return Some(found.name.clone());
    }
    const PREFERRED: &[&str] = &["en0", "eth0", "wlan0"];
    for wanted in PREFERRED {
        if let Some(found) = ifaces.iter().find(|i| {
            i.name == *wanted && i.up && !is_loopback_name(&i.name) && has_non_link_local_addr(i)
        }) {
            return Some(found.name.clone());
        }
    }
    if let Some(found) = ifaces
        .iter()
        .find(|i| i.up && !is_loopback_name(&i.name) && has_non_link_local_addr(i))
    {
        return Some(found.name.clone());
    }
    if let Some(found) = ifaces.iter().find(|i| i.up && !is_loopback_name(&i.name)) {
        return Some(found.name.clone());
    }
    if let Some(found) = ifaces.iter().find(|i| i.up) {
        return Some(found.name.clone());
    }
    ifaces.first().map(|i| i.name.clone())
}
