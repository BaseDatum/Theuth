//! Deterministic host, URL, and filesystem path access-rule matcher (design doc 232 §4, §19.2).
//!
//! Leaf crate with no workspace dependencies, shared by `environments`, `tools`, and `guard`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use globset::{GlobBuilder, GlobMatcher};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use url::Url;

/// Enforcement fence level for an environment (design doc 232 §20.2, §23.1, §23.3).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Fence {
    /// Files: allow-default minus denied credential paths; network: unrestricted.
    #[default]
    Open,
    /// Files: allow-default minus denied credential paths; network: public internet allowed,
    /// private/LAN/tailnet denied unless listed, cloud metadata always denied.
    Standard,
    /// Files: allow-list only; network: host rules only (default deny).
    Strict,
}

impl Fence {
    /// Canonical snake_case string form (`"open"`, `"standard"`, `"strict"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Standard => "standard",
            Self::Strict => "strict",
        }
    }
}

impl fmt::Display for Fence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Fence {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "standard" => Ok(Self::Standard),
            "strict" => Ok(Self::Strict),
            other => Err(format!(
                "invalid fence `{other}` (expected `open`, `standard`, or `strict`)"
            )),
        }
    }
}

/// Outcome of an access-rule evaluation (`check_path`, `check_host`, `check_url`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    /// `true` when access is permitted, `false` when denied.
    pub allow: bool,
    /// Matching rule string when a specific rule decided the outcome.
    pub rule: Option<String>,
    /// Human-readable reason explaining the decision.
    pub reason: String,
}

impl Decision {
    /// Construct an allow decision.
    #[must_use]
    pub fn allow(rule: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            allow: true,
            rule,
            reason: reason.into(),
        }
    }

    /// Construct a deny decision.
    #[must_use]
    pub fn deny(rule: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            allow: false,
            rule,
            reason: reason.into(),
        }
    }
}

/// One filesystem glob grant (`read` or `readwrite`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathGrant {
    /// Absolute or `~`-prefixed glob pattern.
    pub glob: String,
    /// `true` for read-write access, `false` for read-only.
    pub write: bool,
}

/// Trait implemented by path-grant types (`PathGrant`, `(String, bool)`, `(&str, bool)`,
/// and `tools::spawn_wrap::GuardPathGrant`).
pub trait PathGrantLike {
    /// Absolute or `~`-prefixed glob pattern.
    fn glob(&self) -> &str;
    /// `true` for read-write access, `false` for read-only.
    fn write(&self) -> bool;
}

impl PathGrantLike for PathGrant {
    fn glob(&self) -> &str {
        &self.glob
    }

    fn write(&self) -> bool {
        self.write
    }
}

impl PathGrantLike for (String, bool) {
    fn glob(&self) -> &str {
        &self.0
    }

    fn write(&self) -> bool {
        self.1
    }
}

impl PathGrantLike for (&str, bool) {
    fn glob(&self) -> &str {
        self.0
    }

    fn write(&self) -> bool {
        self.1
    }
}

impl<T: PathGrantLike + ?Sized> PathGrantLike for &T {
    fn glob(&self) -> &str {
        (**self).glob()
    }

    fn write(&self) -> bool {
        (**self).write()
    }
}

/// Built-in preset path grants `(glob, write)` (design doc 232 §17.2 B1).
///
/// Consumed by `environments` (for `SessionOverlay::path_grants`) and `guard`
/// (for OS sandbox capability compilation). Unknown preset names return an empty list.
#[must_use]
pub fn preset_paths(name: &str) -> Vec<(String, bool)> {
    match name {
        "toolchain-caches" => {
            let mut out = vec![
                ("~/.cache/**".to_owned(), true),
                ("~/Library/Caches/**".to_owned(), true),
                ("~/.npm/**".to_owned(), true),
                ("~/.bun/install/cache/**".to_owned(), true),
                ("~/.cargo/registry/**".to_owned(), true),
                ("~/.cargo/git/**".to_owned(), true),
                ("~/.rustup/**".to_owned(), false),
                ("~/go/pkg/mod/**".to_owned(), true),
                ("~/.terraform.d/plugin-cache/**".to_owned(), true),
                ("~/.local/share/uv/**".to_owned(), true),
                ("~/.cache/uv/**".to_owned(), true),
                ("~/.gradle/caches/**".to_owned(), true),
                ("~/.m2/repository/**".to_owned(), true),
            ];
            let tmp = std::env::var_os("TMPDIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let tmp_str = path_to_forward_slash(&lexically_normalize(&tmp));
            if tmp_str == "/" {
                out.push(("/**".to_owned(), true));
            } else {
                out.push((format!("{tmp_str}/**"), true));
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Known workstation credential locations in `~/` form across macOS and Linux
/// (design doc 232 §23.3, derived from the Environments skill location catalog).
///
/// Used by `environments` (to derive default `deny_paths` in `open`/`standard` fences)
/// and `guard` (for credential isolation).
#[must_use]
pub fn credential_paths() -> Vec<String> {
    [
        // AWS
        "~/.aws/credentials",
        "~/.aws/config",
        "~/.aws/sso/cache",
        "~/.aws/cli/cache",
        // GCP / gcloud
        "~/.config/gcloud",
        // Azure
        "~/.azure",
        // Kubernetes
        "~/.kube/config",
        // SSH private keys (keeps ~/.ssh/config and ~/.ssh/known_hosts usable)
        "~/.ssh/id_rsa",
        "~/.ssh/id_ed25519",
        "~/.ssh/id_ecdsa",
        "~/.ssh/id_dsa",
        "~/.ssh/id_ed25519_sk",
        "~/.ssh/id_ecdsa_sk",
        "~/.ssh/id_*",
        // Docker & Podman
        "~/.docker/config.json",
        "~/.config/containers/auth.json",
        // Git hosts & credentials
        "~/.config/gh/hosts.yml",
        "~/.config/glab-cli/config.yml",
        "~/.git-credentials",
        "~/.config/git/credentials",
        // .netrc
        "~/.netrc",
        // Package registries (npm, pypi, pip, uv, cargo, helm)
        "~/.npmrc",
        "~/.pypirc",
        "~/.config/pip/pip.conf",
        "~/.pip/pip.conf",
        "~/Library/Application Support/pip/pip.conf",
        "~/.config/uv/uv.toml",
        "~/Library/Application Support/uv/uv.toml",
        "~/.cargo/credentials.toml",
        "~/.cargo/credentials",
        "~/.config/helm/registry/config.json",
        "~/Library/Preferences/helm/registry/config.json",
        // Terraform, OpenTofu, Pulumi
        "~/.terraform.d/credentials.tfrc.json",
        "~/.terraformrc",
        "~/.tofurc",
        "~/.pulumi/credentials.json",
        // Databases (Postgres, MySQL)
        "~/.pgpass",
        "~/.my.cnf",
        "~/.mylogin.cnf",
        // Vault / OpenBao & 1Password
        "~/.vault-token",
        "~/.config/op",
        // Cloudflare wrangler (macOS + Linux)
        "~/Library/Preferences/.wrangler/config/default.toml",
        "~/.config/.wrangler/config/default.toml",
        // Vercel (macOS + Linux)
        "~/Library/Application Support/com.vercel.cli/auth.json",
        "~/.local/share/com.vercel.cli/auth.json",
        // Fly.io
        "~/.fly/config.yml",
        // DigitalOcean doctl (macOS + Linux)
        "~/Library/Application Support/doctl/config.yaml",
        "~/.config/doctl/config.yaml",
        // Hetzner hcloud (macOS + Linux)
        "~/Library/Application Support/hcloud/cli.toml",
        "~/.config/hcloud/cli.toml",
        // ArgoCD
        "~/.config/argocd/config",
        // Object storage (rclone, s3cmd, MinIO mc, boto)
        "~/.config/rclone/rclone.conf",
        "~/.s3cfg",
        "~/.mc/config.json",
        "~/.boto",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

// ---------------------------------------------------------------------------
// Host matching (§4)
// ---------------------------------------------------------------------------

/// Parsed form of a host rule (`[!]<wildcard|host[:port]|cidr[:port]>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHostRule {
    /// Original raw rule string as written in YAML.
    pub raw: String,
    /// True when prefixed with `!`.
    pub negated: bool,
    /// Optional exact port constraint (`None` matches any port).
    pub port: Option<u16>,
    /// Host / wildcard / CIDR matcher.
    pub matcher: HostMatcher,
}

/// Host matching strategy inside a [`ParsedHostRule`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMatcher {
    /// `*` — matches any public hostname (never private/loopback/link-local/metadata).
    AnyPublic,
    /// Exact IPv4 or IPv6 address (may explicitly opt in a private IP).
    ExactIp(IpAddr),
    /// IPv4 or IPv6 CIDR range (may explicitly opt in a private range).
    Cidr(IpNet),
    /// Exact hostname without wildcards (may explicitly opt in `localhost` or a `.localhost` name).
    ExactHost(String),
    /// Leading `*.` wildcard (`*.example.com` or `*.a.*.example.com`): matches ≥ 1 leading labels.
    /// Stores the suffix labels after the leading `*`.
    LeadingSubdomain(Vec<LabelPat>),
    /// Label-by-label pattern with at least one mid-label `*` (`a.*.example.com`):
    /// every `*` matches exactly one DNS label.
    ExactDepth(Vec<LabelPat>),
}

/// One DNS label in a wildcard pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LabelPat {
    /// `*` — matches exactly one non-empty DNS label.
    AnyOne,
    /// Exact lowercase DNS label.
    Literal(String),
}

/// Parsed target host/IP and optional port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHostTarget {
    /// Lowercase normalized host (without surrounding brackets or trailing dot).
    pub host: String,
    /// Parsed IP address when `host` is an IP literal.
    pub ip: Option<IpAddr>,
    /// Optional port number.
    pub port: Option<u16>,
}

/// Extract an embedded IPv4 address from IPv6 transition/translation formats:
/// - IPv4-mapped IPv6 (`::ffff:0:0/96`)
/// - IPv4-compatible IPv6 (`::/96`, excluding `::` unspecified and `::1` loopback)
/// - NAT64 well-known prefix (`64:ff9b::/96`, RFC 6052)
#[must_use]
pub fn embedded_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    let segs = v6.segments();
    let is_v4_compat =
        segs[0..6] == [0, 0, 0, 0, 0, 0] && !v6.is_unspecified() && !v6.is_loopback();
    let is_nat64 = segs[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0];
    if is_v4_compat || is_nat64 {
        let [a, b] = segs[6].to_be_bytes();
        let [c, d] = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    None
}

/// Normalize IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) to their IPv4 form so
/// private/metadata checks and IPv4 CIDRs cannot be bypassed via IPv6 mapping.
#[must_use]
pub fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
    }
}

/// True when a DNS label is an all-decimal/octal number (`2852039166`, `0177`, `1`) or
/// `0x`-prefixed hexadecimal number (`0x7f`, `0x7f000001`).
///
/// Per RFC 1123 / WHATWG URL / POSIX `inet_aton`, a valid DNS hostname cannot end in a
/// numeric/hex label; such forms are legacy IPv4 encodings and must never be accepted as
/// ordinary hostnames.
fn is_numeric_ipv4_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if label.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
    {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Parse legacy POSIX `inet_aton` / WHATWG numeric IPv4 encodings (1–4 dot-separated parts
/// in decimal, octal `0...`, or hex `0x...`, e.g. `2852039166`, `127.1`, `0x7f.1`, `0177.0.0.1`).
fn parse_non_canonical_ipv4(host: &str) -> Option<Ipv4Addr> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut vals = Vec::with_capacity(parts.len());
    for part in parts {
        if part.is_empty() {
            return None;
        }
        let v = if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u64::from_str_radix(hex, 16).ok()?
        } else if part.len() > 1 && part.starts_with('0') {
            if !part.bytes().all(|b| matches!(b, b'0'..=b'7')) {
                return None;
            }
            u64::from_str_radix(part, 8).ok()?
        } else {
            if !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse::<u64>().ok()?
        };
        vals.push(v);
    }
    let raw: u32 = match vals.as_slice() {
        [a] if *a <= u64::from(u32::MAX) => *a as u32,
        [a, b] if *a <= 0xff && *b <= 0x00ff_ffff => ((*a as u32) << 24) | (*b as u32),
        [a, b, c] if *a <= 0xff && *b <= 0xff && *c <= 0xffff => {
            ((*a as u32) << 24) | ((*b as u32) << 16) | (*c as u32)
        }
        [a, b, c, d] if *a <= 0xff && *b <= 0xff && *c <= 0xff && *d <= 0xff => {
            ((*a as u32) << 24) | ((*b as u32) << 16) | ((*c as u32) << 8) | (*d as u32)
        }
        _ => return None,
    };
    Some(Ipv4Addr::from(raw))
}

/// True when `normalized` is NOT a canonical `IpAddr` literal yet ends in a numeric/octal/hex
/// label (e.g. `2852039166`, `127.1`, `0x7f.1`, `0177.0.0.1`, `169.254.43518`).
fn is_non_canonical_ipv4_host(normalized: &str) -> bool {
    if normalized.parse::<IpAddr>().is_ok() {
        return false;
    }
    normalized
        .split('.')
        .next_back()
        .is_some_and(is_numeric_ipv4_label)
}

/// Normalize a hostname (strip surrounding `[...]` brackets, trim whitespace and trailing dot,
/// lowercase ASCII).
#[must_use]
pub fn normalize_host(host: &str) -> String {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.trim_end_matches('.').to_ascii_lowercase()
}

/// True when a normalized hostname is `localhost` or `*.localhost`.
#[must_use]
pub fn is_localhost_name(norm_host: &str) -> bool {
    let h = norm_host.trim_end_matches('.').to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost")
}

/// True when `ip` (including IPv4-mapped, `::/96` IPv4-compatible, and `64:ff9b::/96` NAT64)
/// is loopback (`127.0.0.0/8` or `::1`).
#[must_use]
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match canonicalize_ip(ip) {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || embedded_ipv4(v6).is_some_and(|v4| v4.is_loopback()),
    }
}

/// True when `ip` is a cloud instance metadata endpoint (`169.254.169.254` or `fd00:ec2::254`,
/// including IPv4-mapped `::ffff:169.254.169.254`, IPv4-compatible `::169.254.169.254`, and
/// NAT64 `64:ff9b::169.254.169.254`).
#[must_use]
pub fn is_metadata_ip(ip: IpAddr) -> bool {
    const AWS_V6_IMDS: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
    const V4_IMDS: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);
    match canonicalize_ip(ip) {
        IpAddr::V4(v4) => v4 == V4_IMDS,
        IpAddr::V6(v6) => v6 == AWS_V6_IMDS || embedded_ipv4(v6) == Some(V4_IMDS),
    }
}

/// True when `(host, ip)` targets a cloud metadata endpoint (IP literal `169.254.169.254`,
/// `fd00:ec2::254`, non-canonical numeric IPv4 forms like `2852039166`, or well-known metadata
/// DNS aliases such as `metadata.google.internal`).
#[must_use]
pub fn is_metadata_host(host: &str, ip: Option<IpAddr>) -> bool {
    if let Some(addr) = ip {
        return is_metadata_ip(addr);
    }
    let h = normalize_host(host);
    if let Ok(addr) = h.parse::<IpAddr>() {
        return is_metadata_ip(addr);
    }
    if let Some(v4) = parse_non_canonical_ipv4(&h) {
        return is_metadata_ip(IpAddr::V4(v4));
    }
    h == "metadata.google.internal" || h == "metadata.goog"
}

/// Return the canonical CIDR/range name if `ip` falls in an implicit private/LAN/tailnet/metadata
/// set, or `None` for public routable addresses.
#[must_use]
pub fn private_ip_range_label(ip: IpAddr) -> Option<&'static str> {
    match canonicalize_ip(ip) {
        IpAddr::V4(v4) => private_v4_range_label(v4),
        IpAddr::V6(v6) => private_v6_range_label(v6),
    }
}

fn private_v4_range_label(v4: Ipv4Addr) -> Option<&'static str> {
    let [a, b, _, _] = v4.octets();
    if a == 127 {
        Some("127.0.0.0/8")
    } else if a == 10 {
        Some("10.0.0.0/8")
    } else if a == 172 && (16..=31).contains(&b) {
        Some("172.16.0.0/12")
    } else if a == 192 && b == 168 {
        Some("192.168.0.0/16")
    } else if a == 169 && b == 254 {
        Some("169.254.0.0/16")
    } else if a == 100 && (64..=127).contains(&b) {
        // RFC 6598 CGNAT / Tailscale IPv4 (§17.2 B6)
        Some("100.64.0.0/10")
    } else if a == 0 {
        Some("0.0.0.0/8")
    } else {
        None
    }
}

fn private_v6_range_label(v6: Ipv6Addr) -> Option<&'static str> {
    if v6.is_loopback() {
        return Some("::1/128");
    }
    if v6.is_unspecified() {
        return Some("::/128");
    }
    // Classify ::/96 IPv4-compatible and 64:ff9b::/96 NAT64 by their embedded IPv4 (B6).
    if let Some(v4) = embedded_ipv4(v6) {
        return private_v4_range_label(v4);
    }
    let segs = v6.segments();
    // Tailscale IPv6 ULA prefix (§17.2 B6; subset of fc00::/7, checked first for explicit naming)
    if segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0 {
        return Some("fd7a:115c:a1e0::/48");
    }
    // fc00::/7 (unique local — includes AWS IPv6 IMDS fd00:ec2::254)
    if (segs[0] & 0xfe00) == 0xfc00 {
        return Some("fc00::/7");
    }
    // fe80::/10 (link-local)
    if (segs[0] & 0xffc0) == 0xfe80 {
        return Some("fe80::/10");
    }
    None
}

/// Return the implicit private/LAN/tailnet/metadata label for `(host, ip)`, if any.
#[must_use]
pub fn private_host_range_label(host: &str, ip: Option<IpAddr>) -> Option<&'static str> {
    if let Some(addr) = ip {
        return private_ip_range_label(addr);
    }
    let h = normalize_host(host);
    if is_localhost_name(&h) {
        return Some("localhost");
    }
    if let Ok(addr) = h.parse::<IpAddr>() {
        return private_ip_range_label(addr);
    }
    if let Some(v4) = parse_non_canonical_ipv4(&h) {
        return private_v4_range_label(v4);
    }
    None
}

/// Return `true` when `ip` is private, loopback, link-local, metadata (`169.254.169.254`),
/// CGNAT/Tailscale (`100.64.0.0/10`), unspecified (`0.0.0.0/8`, `::/128`), or IPv6 ULA (`fc00::/7`).
#[must_use]
pub fn is_private_ip(ip: IpAddr) -> bool {
    private_ip_range_label(ip).is_some()
}

/// Return `true` when `host` is `localhost`, `*.localhost`, or a private/metadata IP literal.
#[must_use]
pub fn is_private_host(host: &str, ip: Option<IpAddr>) -> bool {
    private_host_range_label(host, ip).is_some()
}

/// Split `<host_or_cidr>[:<port>]` supporting bracketed IPv6 (`[::1]:443`, `[fd00::/8]:443`),
/// bare IPv6 (`::1`, `fd00::/8`), IPv4/CIDR (`10.40.0.0/16:443`), and hostnames (`*.ex.com:443`).
fn split_host_port(input: &str) -> Result<(&str, Option<u16>), String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("host cannot be empty".to_owned());
    }
    if s.contains("://") || s.contains(char::is_whitespace) {
        return Err(format!(
            "invalid host `{input}`: expected host[:port] or CIDR without scheme or whitespace"
        ));
    }
    if let Some(rest) = s.strip_prefix('[') {
        let Some((inside, tail)) = rest.split_once(']') else {
            return Err(format!("invalid bracketed IPv6 `{input}`: missing `]`"));
        };
        if inside.is_empty() {
            return Err(format!("invalid bracketed IPv6 `{input}`: empty address"));
        }
        if tail.is_empty() {
            return Ok((inside, None));
        }
        let Some(port_str) = tail.strip_prefix(':') else {
            return Err(format!(
                "invalid host `{input}`: unexpected suffix `{tail}`"
            ));
        };
        let port = parse_port(port_str, input)?;
        return Ok((inside, Some(port)));
    }

    // Count colons: 0 -> no port; 1 -> host:port; >=2 -> bare IPv6 (no port without brackets)
    let colons = s.bytes().filter(|&b| b == b':').count();
    match colons {
        0 => Ok((s, None)),
        1 => {
            let (host, port_str) = s.split_once(':').expect("one colon");
            let port = parse_port(port_str, input)?;
            Ok((host, Some(port)))
        }
        _ => Ok((s, None)),
    }
}

fn parse_port(port_str: &str, full: &str) -> Result<u16, String> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid port `{port_str}` in `{full}`"));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("port out of range in `{full}`"))?;
    if port == 0 {
        return Err(format!("port 0 is invalid in `{full}`"));
    }
    Ok(port)
}

fn valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parse and validate a host rule string (`[!]<wildcard|host[:port]|cidr[:port]>`).
pub fn parse_host_rule(raw: &str) -> Result<ParsedHostRule, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("host rule cannot be empty".to_owned());
    }
    let (negated, body) = match trimmed.strip_prefix('!') {
        Some(rest) => (true, rest.trim()),
        None => (false, trimmed),
    };
    if body.is_empty() {
        return Err(format!("host rule `{raw}` has nothing after `!`"));
    }
    if body.starts_with('!') {
        return Err(format!("host rule `{raw}` cannot have double `!`"));
    }

    let (host_part, port) = split_host_port(body)?;
    if host_part.is_empty() {
        return Err(format!("host rule `{raw}` is missing a host"));
    }

    // 1. Wildcard `*`
    if host_part == "*" {
        return Ok(ParsedHostRule {
            raw: raw.to_owned(),
            negated,
            port,
            matcher: HostMatcher::AnyPublic,
        });
    }

    // 2. CIDR (contains `/`)
    if host_part.contains('/') {
        let net: IpNet = host_part
            .parse()
            .map_err(|e| format!("invalid CIDR `{host_part}` in host rule `{raw}`: {e}"))?;
        return Ok(ParsedHostRule {
            raw: raw.to_owned(),
            negated,
            port,
            matcher: HostMatcher::Cidr(net),
        });
    }

    // 3. Exact IP address
    if let Ok(ip) = host_part.parse::<IpAddr>() {
        return Ok(ParsedHostRule {
            raw: raw.to_owned(),
            negated,
            port,
            matcher: HostMatcher::ExactIp(canonicalize_ip(ip)),
        });
    }

    // Reject path separators or illegal chars in hostnames
    if host_part.contains('/') || host_part.contains('?') || host_part.contains('#') {
        return Err(format!(
            "invalid host rule `{raw}`: paths/queries are not allowed"
        ));
    }

    // 4. DNS hostname or label wildcard
    let normalized = host_part
        .strip_suffix('.')
        .unwrap_or(host_part)
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(format!("invalid host rule `{raw}`"));
    }
    if is_non_canonical_ipv4_host(&normalized) {
        return Err(format!(
            "invalid host rule `{raw}`: numeric/non-canonical IPv4 forms are not allowed as hostnames"
        ));
    }
    let labels: Vec<&str> = normalized.split('.').collect();
    let mut has_wildcard = false;
    let mut parsed_labels = Vec::with_capacity(labels.len());
    for label in &labels {
        if *label == "*" {
            has_wildcard = true;
            parsed_labels.push(LabelPat::AnyOne);
        } else if label.contains('*') {
            return Err(format!(
                "invalid wildcard label `{label}` in `{raw}`: `*` must occupy an entire DNS label"
            ));
        } else if valid_dns_label(label) {
            parsed_labels.push(LabelPat::Literal((*label).to_owned()));
        } else {
            return Err(format!("invalid DNS label `{label}` in host rule `{raw}`"));
        }
    }

    let matcher = if !has_wildcard {
        HostMatcher::ExactHost(normalized)
    } else if parsed_labels.len() >= 2 && parsed_labels[0] == LabelPat::AnyOne {
        HostMatcher::LeadingSubdomain(parsed_labels[1..].to_vec())
    } else {
        HostMatcher::ExactDepth(parsed_labels)
    };

    Ok(ParsedHostRule {
        raw: raw.to_owned(),
        negated,
        port,
        matcher,
    })
}

/// Validate a host rule string without keeping the parsed value.
pub fn validate_host_rule(raw: &str) -> Result<(), String> {
    parse_host_rule(raw).map(|_| ())
}

/// Parse a target string (`host`, `host:port`, IP, `[ipv6]:port`).
pub fn parse_host_target(raw: &str) -> Result<ParsedHostTarget, String> {
    let (host_part, port) = split_host_port(raw)?;
    if host_part.is_empty() || host_part.contains('*') || host_part.contains('/') {
        return Err(format!("invalid host target `{raw}`"));
    }
    if let Ok(ip) = host_part.parse::<IpAddr>() {
        let canonical = canonicalize_ip(ip);
        return Ok(ParsedHostTarget {
            host: canonical.to_string(),
            ip: Some(canonical),
            port,
        });
    }
    let normalized = host_part
        .strip_suffix('.')
        .unwrap_or(host_part)
        .to_ascii_lowercase();
    if normalized.is_empty() || !normalized.split('.').all(valid_dns_label) {
        return Err(format!("invalid host target `{raw}`"));
    }
    if is_non_canonical_ipv4_host(&normalized) {
        return Err(format!(
            "invalid host target `{raw}`: numeric/non-canonical IPv4 forms are not allowed"
        ));
    }
    Ok(ParsedHostTarget {
        host: normalized,
        ip: None,
        port,
    })
}

impl ParsedHostRule {
    fn port_matches(&self, target_port: Option<u16>) -> bool {
        match self.port {
            None => true,
            Some(p) => target_port == Some(p),
        }
    }

    /// True if this rule is an explicit positive CIDR or exact host/IP rule
    /// capable of opting in a private/loopback/link-local/metadata target.
    #[must_use]
    pub fn is_explicit_private_opt_in(&self) -> bool {
        !self.negated
            && matches!(
                self.matcher,
                HostMatcher::Cidr(_) | HostMatcher::ExactIp(_) | HostMatcher::ExactHost(_)
            )
    }

    /// True if this rule matches `target` (ignoring negation polarity and implicit private rules).
    #[must_use]
    pub fn matches_target(&self, target: &ParsedHostTarget) -> bool {
        if !self.port_matches(target.port) {
            return false;
        }
        match &self.matcher {
            HostMatcher::AnyPublic => true,
            HostMatcher::ExactIp(rule_ip) => target.ip.is_some_and(|ip| {
                ip == *rule_ip
                    || (self.negated
                        && matches!(ip, IpAddr::V6(v6) if embedded_ipv4(v6).map(IpAddr::V4) == Some(*rule_ip)))
            }),
            HostMatcher::Cidr(net) => target.ip.is_some_and(|ip| {
                cidr_contains(*net, ip)
                    || (self.negated
                        && matches!(ip, IpAddr::V6(v6) if embedded_ipv4(v6).is_some_and(|v4| cidr_contains(*net, IpAddr::V4(v4)))))
            }),
            HostMatcher::ExactHost(h) => target.ip.is_none() && target.host == *h,
            HostMatcher::LeadingSubdomain(suffix) => {
                if target.ip.is_some() {
                    return false;
                }
                let tlabels: Vec<&str> = target.host.split('.').collect();
                if tlabels.len() <= suffix.len() {
                    return false;
                }
                let start = tlabels.len() - suffix.len();
                labels_match(suffix, &tlabels[start..])
            }
            HostMatcher::ExactDepth(pats) => {
                if target.ip.is_some() {
                    return false;
                }
                let tlabels: Vec<&str> = target.host.split('.').collect();
                tlabels.len() == pats.len() && labels_match(pats, &tlabels)
            }
        }
    }

    /// True if this rule matches a resolved IP address (used for CIDR / exact IP checks).
    #[must_use]
    pub fn matches_ip(&self, ip: IpAddr, port: Option<u16>) -> bool {
        if !self.port_matches(port) {
            return false;
        }
        let ip = canonicalize_ip(ip);
        match &self.matcher {
            HostMatcher::ExactIp(rule_ip) => {
                ip == *rule_ip
                    || (self.negated
                        && matches!(ip, IpAddr::V6(v6) if embedded_ipv4(v6).map(IpAddr::V4) == Some(*rule_ip)))
            }
            HostMatcher::Cidr(net) => {
                cidr_contains(*net, ip)
                    || (self.negated
                        && matches!(ip, IpAddr::V6(v6) if embedded_ipv4(v6).is_some_and(|v4| cidr_contains(*net, IpAddr::V4(v4)))))
            }
            _ => false,
        }
    }

    /// True when this rule's matcher is a CIDR whose addresses are all loopback
    /// (`127.0.0.0/8` or `::1/128`).
    #[must_use]
    pub fn is_loopback_cidr(&self) -> bool {
        match self.matcher {
            HostMatcher::Cidr(IpNet::V4(n4)) => {
                n4.prefix_len() >= 8 && n4.network().octets()[0] == 127
            }
            HostMatcher::Cidr(IpNet::V6(n6)) => {
                n6.prefix_len() == 128 && n6.network().is_loopback()
            }
            _ => false,
        }
    }

    /// True when this rule is `*` or a CIDR supernet covering `other`'s CIDR on `port`.
    #[must_use]
    pub fn covers_cidr(&self, other: &Self, port: Option<u16>) -> bool {
        if !self.port_matches(port) {
            return false;
        }
        let HostMatcher::Cidr(other_net) = other.matcher else {
            return false;
        };
        match self.matcher {
            HostMatcher::AnyPublic => true,
            HostMatcher::Cidr(self_net) => match (self_net, other_net) {
                (IpNet::V4(a), IpNet::V4(b)) => {
                    a.prefix_len() <= b.prefix_len() && a.contains(&b.network())
                }
                (IpNet::V6(a), IpNet::V6(b)) => {
                    a.prefix_len() <= b.prefix_len() && a.contains(&b.network())
                }
                _ => false,
            },
            _ => false,
        }
    }
}

fn cidr_contains(net: IpNet, ip: IpAddr) -> bool {
    match (net, canonicalize_ip(ip)) {
        (IpNet::V4(n4), IpAddr::V4(v4)) => n4.contains(&v4),
        (IpNet::V6(n6), IpAddr::V6(v6)) => n6.contains(&v6),
        _ => false,
    }
}

fn labels_match(pats: &[LabelPat], target: &[&str]) -> bool {
    pats.iter().zip(target.iter()).all(|(p, t)| match p {
        LabelPat::AnyOne => !t.is_empty(),
        LabelPat::Literal(lit) => *t == lit.as_str(),
    })
}

/// Evaluate raw host rule strings against a target string (`host`, `host:port`, `[ipv6]:port`)
/// and optional resolved IPs (used by `explain()`, in-daemon tools, and the guard session proxy).
#[must_use]
pub fn explain_host_rules(
    raw_rules: &[&str],
    target_raw: &str,
    resolved_ips: &[IpAddr],
) -> Decision {
    let target = match parse_host_target(target_raw) {
        Ok(t) => t,
        Err(e) => return Decision::deny(None, e),
    };

    let parsed: Vec<ParsedHostRule> = raw_rules
        .iter()
        .filter_map(|r| parse_host_rule(r).ok())
        .collect();

    // 1. Any `!rule` matching the target host/port (or any resolved IP) -> Deny
    for rule in parsed.iter().filter(|r| r.negated) {
        if rule.matches_target(&target)
            || resolved_ips
                .iter()
                .any(|ip| rule.matches_ip(*ip, target.port))
        {
            return Decision::deny(
                Some(rule.raw.clone()),
                format!("denied by rule {}", rule.raw),
            );
        }
    }

    // 2. Implicit private/metadata deny for target itself and any resolved private IPs.
    let target_is_private = is_private_host(&target.host, target.ip);
    if target_is_private {
        // Must match an explicit positive CIDR or exact host/IP rule.
        if let Some(rule) = parsed
            .iter()
            .find(|r| r.is_explicit_private_opt_in() && r.matches_target(&target))
        {
            return Decision::allow(
                Some(rule.raw.clone()),
                format!("allowed by explicit rule {}", rule.raw),
            );
        }
        return Decision::deny(None, "implicit private/metadata deny");
    }

    // DNS-rebinding defense: if a public hostname resolved to any private/metadata IP,
    // every resolved private IP MUST be explicitly opted in by a positive CIDR or exact IP rule.
    for ip in resolved_ips {
        let canonical = canonicalize_ip(*ip);
        if is_private_ip(canonical) {
            let ip_opted_in = parsed.iter().any(|r| {
                !r.negated
                    && matches!(r.matcher, HostMatcher::Cidr(_) | HostMatcher::ExactIp(_))
                    && r.matches_ip(canonical, target.port)
            });
            if !ip_opted_in {
                return Decision::deny(None, "implicit private/metadata deny");
            }
        }
    }

    // 3. Any positive host/wildcard/CIDR rule matches -> Allow
    if let Some(rule) = parsed
        .iter()
        .find(|r| !r.negated && r.matches_target(&target))
    {
        return Decision::allow(
            Some(rule.raw.clone()),
            format!("allowed by rule {}", rule.raw),
        );
    }

    // 4. Default deny
    Decision::deny(None, "default deny")
}

/// Evaluate `host` (and optional `port`) against raw host `rules` (§19.2).
#[must_use]
pub fn check_host(rules: &[String], host: &str, port: Option<u16>) -> Decision {
    check_host_with_ips(rules, host, port, &[])
}

/// Evaluate `host` (and optional `port` + resolved IPs) against raw host `rules`.
#[must_use]
pub fn check_host_with_ips(
    rules: &[String],
    host: &str,
    port: Option<u16>,
    resolved_ips: &[IpAddr],
) -> Decision {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let target = match port {
        Some(p) if unbracketed.contains(':') => format!("[{unbracketed}]:{p}"),
        Some(p) => format!("{unbracketed}:{p}"),
        None => unbracketed.to_owned(),
    };
    let refs: Vec<&str> = rules.iter().map(String::as_str).collect();
    explain_host_rules(&refs, &target, resolved_ips)
}

/// Evaluate a URL string against raw host `rules` (§19.2).
///
/// Only `http`, `https`, `ws`, and `wss` URLs with a host are accepted; anything else is denied.
#[must_use]
pub fn check_url(rules: &[String], url: &str) -> Decision {
    check_url_fenced(Fence::Strict, rules, url)
}

/// Evaluate `(host, port)` under `fence` and raw host `rules` (§20.2, §23.3):
/// - [`Fence::Open`]: allow all hosts/ports.
/// - [`Fence::Standard`]: public internet allowed, private/LAN/tailnet (`100.64.0.0/10`,
///   `fd7a:115c:a1e0::/48`, RFC 1918, loopback, link-local, ULA) denied unless explicitly
///   listed, cloud metadata (`169.254.169.254`, `fd00:ec2::254`) always denied, `!rule`
///   negations always win.
/// - [`Fence::Strict`]: rules only (same as [`check_host`]).
#[must_use]
pub fn check_host_fenced(
    fence: Fence,
    rules: &[String],
    host: &str,
    port: Option<u16>,
) -> Decision {
    check_host_fenced_with_ips(fence, rules, host, port, &[])
}

/// Evaluate `(host, port)` plus optional resolved IPs under `fence` and raw host `rules`
/// (§20.2, §23.3).
#[must_use]
pub fn check_host_fenced_with_ips(
    fence: Fence,
    rules: &[String],
    host: &str,
    port: Option<u16>,
    resolved_ips: &[IpAddr],
) -> Decision {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let target_str = match port {
        Some(p) if unbracketed.contains(':') => format!("[{unbracketed}]:{p}"),
        Some(p) => format!("{unbracketed}:{p}"),
        None => unbracketed.to_owned(),
    };

    match fence {
        Fence::Open => match parse_host_target(&target_str) {
            Ok(_) => Decision::allow(None, "allowed by open fence"),
            Err(e) => Decision::deny(None, e),
        },
        Fence::Strict => {
            let refs: Vec<&str> = rules.iter().map(String::as_str).collect();
            explain_host_rules(&refs, &target_str, resolved_ips)
        }
        Fence::Standard => {
            let refs: Vec<&str> = rules.iter().map(String::as_str).collect();
            explain_host_rules_standard(&refs, &target_str, resolved_ips)
        }
    }
}

/// Evaluate raw host rules in [`Fence::Standard`] mode:
/// - Cloud metadata (`169.254.169.254`, `fd00:ec2::254`) is ALWAYS denied (even if listed).
/// - Any matching `!rule` denies.
/// - Private / LAN / loopback / link-local / Tailscale targets and resolved IPs are denied
///   unless explicitly opted in by a positive CIDR / exact IP / exact `localhost` rule.
/// - Public hosts are allowed even without a positive rule.
#[must_use]
pub fn explain_host_rules_standard(
    raw_rules: &[&str],
    target_raw: &str,
    resolved_ips: &[IpAddr],
) -> Decision {
    let target = match parse_host_target(target_raw) {
        Ok(t) => t,
        Err(e) => return Decision::deny(None, e),
    };

    // 0. Cloud metadata is ALWAYS denied in standard fence (even if listed or inside a CIDR).
    if is_metadata_host(&target.host, target.ip) {
        return Decision::deny(
            None,
            format!(
                "cloud metadata endpoint {} is always denied in standard fence",
                target.host
            ),
        );
    }
    for &raw_ip in resolved_ips {
        let ip = canonicalize_ip(raw_ip);
        if is_metadata_ip(ip) {
            return Decision::deny(
                None,
                format!(
                    "cloud metadata endpoint {ip} (resolved from {}) is always denied in standard fence",
                    target.host
                ),
            );
        }
    }

    let parsed: Vec<ParsedHostRule> = raw_rules
        .iter()
        .filter_map(|r| parse_host_rule(r).ok())
        .collect();

    // 1. Any `!rule` matching the target host/port (or any resolved IP) -> Deny
    for rule in parsed.iter().filter(|r| r.negated) {
        if rule.matches_target(&target)
            || resolved_ips
                .iter()
                .any(|ip| rule.matches_ip(*ip, target.port))
        {
            return Decision::deny(
                Some(rule.raw.clone()),
                format!("denied by rule {}", rule.raw),
            );
        }
    }

    // 2. Private / LAN / loopback / tailnet target check.
    let target_is_localhost = target.ip.is_none() && is_localhost_name(&target.host);
    if let Some(range) = private_host_range_label(&target.host, target.ip) {
        let matched_opt_in = parsed
            .iter()
            .find(|r| r.is_explicit_private_opt_in() && r.matches_target(&target));
        let Some(rule) = matched_opt_in else {
            return Decision::deny(None, format!("implicit private/metadata deny ({range})"));
        };
        // Also validate every resolved IP (if provided) so localhost cannot rebind elsewhere.
        for &raw_ip in resolved_ips {
            let ip = canonicalize_ip(raw_ip);
            if let Some(ip_range) = private_ip_range_label(ip) {
                let ip_opted_in = parsed.iter().any(|r| {
                    !r.negated
                        && matches!(r.matcher, HostMatcher::Cidr(_) | HostMatcher::ExactIp(_))
                        && r.matches_ip(ip, target.port)
                });
                let localhost_loopback_ok = target_is_localhost && is_loopback_ip(ip);
                if !ip_opted_in && !localhost_loopback_ok {
                    return Decision::deny(
                        None,
                        format!(
                            "implicit private/metadata deny (DNS resolved {} to {ip} in {ip_range})",
                            target.host
                        ),
                    );
                }
            }
        }
        return Decision::allow(
            Some(rule.raw.clone()),
            format!("allowed by explicit rule {}", rule.raw),
        );
    }

    // 3. DNS-rebinding defense for public hostnames resolving to private/LAN/tailnet IPs.
    for &raw_ip in resolved_ips {
        let ip = canonicalize_ip(raw_ip);
        if let Some(ip_range) = private_ip_range_label(ip) {
            let ip_opted_in = parsed.iter().any(|r| {
                !r.negated
                    && matches!(r.matcher, HostMatcher::Cidr(_) | HostMatcher::ExactIp(_))
                    && r.matches_ip(ip, target.port)
            });
            if !ip_opted_in {
                return Decision::deny(
                    None,
                    format!(
                        "implicit private/metadata deny (DNS resolved {} to {ip} in {ip_range})",
                        target.host
                    ),
                );
            }
        }
    }

    // 4. Public target: attribute an explicit positive rule if present, else allow by standard fence.
    if let Some(rule) = parsed
        .iter()
        .find(|r| !r.negated && r.matches_target(&target))
    {
        return Decision::allow(
            Some(rule.raw.clone()),
            format!("allowed by rule {}", rule.raw),
        );
    }

    Decision::allow(None, "allowed public host by standard fence")
}

/// Evaluate a URL string under `fence` and raw host `rules` (§20.2, §23.3).
///
/// Only `http`, `https`, `ws`, and `wss` URLs with a host are accepted; anything else is denied.
#[must_use]
pub fn check_url_fenced(fence: Fence, rules: &[String], url: &str) -> Decision {
    let parsed = match Url::parse(url.trim()) {
        Ok(u) => u,
        Err(e) => return Decision::deny(None, format!("invalid URL `{url}`: {e}")),
    };
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https" | "ws" | "wss") {
        return Decision::deny(
            None,
            format!("unsupported URL scheme `{scheme}` (expected http/https/ws/wss)"),
        );
    }
    let Some(host) = parsed.host_str() else {
        return Decision::deny(None, format!("URL `{url}` has no host"));
    };
    let port = parsed.port_or_known_default();
    check_host_fenced(fence, rules, host, port)
}

// ---------------------------------------------------------------------------
// Path matching (§4, §19.2)
// ---------------------------------------------------------------------------

/// Expand leading `~` or `~/` using `home` (or `dirs::home_dir()` when `None`) and
/// lexically normalize `.` and `..` segments.
pub fn normalize_path_with_home(raw: &str, home: Option<&Path>) -> Result<String, String> {
    let expanded = expand_tilde_path(raw, home)?;
    let normalized = lexically_normalize(&expanded);
    Ok(path_to_forward_slash(&normalized))
}

fn expand_tilde_path(raw: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("path cannot be empty".to_owned());
    }

    if trimmed == "~" {
        resolve_home(home)
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        Ok(resolve_home(home)?.join(rest))
    } else if trimmed.starts_with('~') {
        Err(format!(
            "unsupported tilde user expansion in `{raw}`; use `~/...` or an absolute path"
        ))
    } else {
        let p = PathBuf::from(trimmed);
        if !p.is_absolute() {
            return Err(format!("path `{raw}` must be absolute or start with `~/`"));
        }
        Ok(p)
    }
}

fn resolve_home(home: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(h) = home {
        return Ok(h.to_path_buf());
    }
    dirs::home_dir().ok_or_else(|| "cannot resolve user home directory for `~`".to_owned())
}

fn lexically_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Never pop past root
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

fn path_to_forward_slash(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.len() > 1 {
        s.trim_end_matches('/').to_owned()
    } else {
        s
    }
}

/// Resolve symlinks along `path` (after `~` expansion) even when trailing components do not yet
/// exist on disk, preventing symlink and `..` escapes.
pub fn resolve_realpath(path: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    let raw = path.to_string_lossy();
    let expanded = expand_tilde_path(&raw, home)?;

    // Fast path: full path exists on disk -> let OS realpath resolve everything atomically.
    if let Ok(canon) = std::fs::canonicalize(&expanded) {
        return Ok(canon);
    }

    // Component-by-component walk resolving any existing symlink prefix before applying `..`.
    let mut cur = PathBuf::new();
    let mut symlink_hops = 0u32;
    let mut pending: Vec<Component<'_>> = expanded.components().collect();
    pending.reverse();

    // Owned extra components when expanding a dangling symlink target.
    let mut extra_owned: Vec<PathBuf> = Vec::new();

    while let Some(comp) = pending.pop() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => {
                cur.clear();
                cur.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if let Ok(canon) = std::fs::canonicalize(&cur) {
                    cur = canon;
                }
                if matches!(cur.components().next_back(), Some(Component::Normal(_))) {
                    cur.pop();
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        symlink_hops += 1;
                        if symlink_hops > 40 {
                            return Err(format!("symlink loop resolving `{raw}`"));
                        }
                        if let Ok(canon) = std::fs::canonicalize(&cur) {
                            cur = canon;
                        } else if let Ok(target) = std::fs::read_link(&cur) {
                            let resolved = if target.is_absolute() {
                                target
                            } else {
                                cur.parent().unwrap_or(Path::new("/")).join(target)
                            };
                            // Resolve the symlink target recursively (bounded by symlink_hops)
                            let base = lexically_normalize(&resolved);
                            if let Ok(canon) = std::fs::canonicalize(&base) {
                                cur = canon;
                            } else {
                                extra_owned.push(base);
                                cur = extra_owned.last().expect("pushed").clone();
                            }
                        }
                    } else if let Ok(canon) = std::fs::canonicalize(&cur) {
                        cur = canon;
                    }
                }
            }
        }
    }

    Ok(lexically_normalize(&cur))
}

/// Canonicalize the literal directory prefix of a normalized glob pattern (before the first
/// wildcard metacharacter) — resolving symlinks along its existing ancestor prefix even when
/// trailing directories do not exist yet — so macOS `/var` -> `/private/var`, `/tmp` ->
/// `/private/tmp`, and symlinked grant roots match canonicalized target paths.
fn canonicalize_glob_prefix(normalized_glob: &str, home: Option<&Path>) -> Option<String> {
    let mut lit_parts: Vec<&str> = Vec::new();
    let mut wild_parts: Vec<&str> = Vec::new();
    let mut seen_wild = false;

    for part in normalized_glob.split('/') {
        if !seen_wild && !part.contains(['*', '?', '[', '{']) {
            lit_parts.push(part);
        } else {
            seen_wild = true;
            wild_parts.push(part);
        }
    }

    if lit_parts.is_empty() {
        return None;
    }

    let lit_str = lit_parts.join("/");
    let lit_path = if lit_str.is_empty() {
        Path::new("/")
    } else {
        Path::new(&lit_str)
    };
    let canon_prefix = resolve_realpath(lit_path, home).ok()?;
    let canon_str = path_to_forward_slash(&canon_prefix);
    let rebuilt = if wild_parts.is_empty() {
        canon_str
    } else if canon_str == "/" {
        format!("/{}", wild_parts.join("/"))
    } else {
        format!("{canon_str}/{}", wild_parts.join("/"))
    };
    (rebuilt != normalized_glob).then_some(rebuilt)
}

/// Validate a `path` primitive glob (`~` or absolute, valid `globset` syntax).
pub fn validate_path_glob(raw: &str) -> Result<(), String> {
    let normalized = normalize_path_with_home(raw, Some(Path::new("/home/user")))?;
    build_path_matcher(&normalized).map(|_| ())
}

fn build_path_matcher(normalized_glob: &str) -> Result<GlobMatcher, String> {
    GlobBuilder::new(normalized_glob)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("invalid path glob `{normalized_glob}`: {e}"))
}

fn path_glob_matches(normalized_glob: &str, normalized_target: &str) -> Result<bool, String> {
    let matcher = build_path_matcher(normalized_glob)?;
    if matcher.is_match(normalized_target) {
        return Ok(true);
    }
    // `foo/**` means zero or more segments under `foo`, so match `foo` itself too.
    if let Some(prefix) = normalized_glob.strip_suffix("/**")
        && normalized_target == prefix
    {
        return Ok(true);
    }
    Ok(false)
}

/// Check whether `path` is allowed for read (`write == false`) or write (`write == true`)
/// under `grants` (§19.2). Resolves `~` and symlinks (`realpath`) before matching.
#[must_use]
pub fn check_path<G: PathGrantLike>(grants: &[G], path: &Path, write: bool) -> Decision {
    check_path_with_home(grants, path, write, None, false)
}

/// Variant of [`check_path`] accepting an explicit `home` directory (for deterministic tests)
/// and `read_only` policy cap (denies all write queries even when a readwrite grant matches).
#[must_use]
pub fn check_path_with_home<G: PathGrantLike>(
    grants: &[G],
    path: &Path,
    write: bool,
    home: Option<&Path>,
    read_only: bool,
) -> Decision {
    let target_canon = match resolve_realpath(path, home) {
        Ok(p) => path_to_forward_slash(&p),
        Err(e) => return Decision::deny(None, e),
    };

    let mut matched_rw: Option<String> = None;
    let mut matched_ro: Option<String> = None;

    for grant in grants {
        let raw_glob = grant.glob();
        let Ok(norm_glob) = normalize_path_with_home(raw_glob, home) else {
            continue;
        };
        let matched = path_glob_matches(&norm_glob, &target_canon).unwrap_or(false)
            || canonicalize_glob_prefix(&norm_glob, home)
                .is_some_and(|cg| path_glob_matches(&cg, &target_canon).unwrap_or(false));
        if matched {
            if grant.write() {
                if matched_rw.is_none() {
                    matched_rw = Some(raw_glob.to_owned());
                }
            } else if matched_ro.is_none() {
                matched_ro = Some(raw_glob.to_owned());
            }
        }
    }

    if write {
        if read_only {
            return Decision::deny(matched_rw.or(matched_ro), "environment policy is read_only");
        }
        if let Some(rule) = matched_rw {
            return Decision::allow(
                Some(rule.clone()),
                format!("allowed readwrite by rule {rule}"),
            );
        }
        if let Some(rule) = matched_ro {
            return Decision::deny(
                Some(rule.clone()),
                format!("read-only grant ({rule}) denies write"),
            );
        }
        Decision::deny(None, "default deny")
    } else if let Some(rule) = matched_rw.or(matched_ro) {
        Decision::allow(Some(rule.clone()), format!("allowed read by rule {rule}"))
    } else {
        Decision::deny(None, "default deny")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_wildcard_star_public_only() {
        let rules = ["*"];
        // Public hosts match on any port
        assert!(explain_host_rules(&rules, "api.github.com:443", &[]).allow);
        assert!(explain_host_rules(&rules, "example.com:80", &[]).allow);
        assert!(explain_host_rules(&rules, "1.1.1.1:443", &[]).allow);

        // Private / link-local / loopback / metadata / Tailscale are denied even under `*`
        for denied in [
            "127.0.0.1:8080",
            "127.255.255.254:80",
            "10.0.0.1:443",
            "100.64.0.1:443",
            "100.127.255.254:443",
            "172.16.0.1:443",
            "172.31.255.255:443",
            "192.168.1.1:443",
            "169.254.169.254:80",
            "0.0.0.1:80",
            "[::1]:8080",
            "[fc00::1]:443",
            "[fd12:3456::1]:443",
            "[fd7a:115c:a1e0::1]:443",
            "[fe80::1]:443",
            "[::ffff:169.254.169.254]:80",
            "[::ffff:127.0.0.1]:80",
            "localhost:3000",
            "sub.localhost:3000",
        ] {
            let res = explain_host_rules(&rules, denied, &[]);
            assert!(
                !res.allow,
                "expected `{denied}` to be denied under `*`, got {res:?}"
            );
            assert_eq!(res.reason, "implicit private/metadata deny", "{denied}");
        }
    }

    #[test]
    fn host_leading_subdomain_depth_and_boundaries() {
        let rules = ["*.example.com"];
        for allowed in [
            "a.example.com",
            "a.example.com:443",
            "a.b.c.example.com:8443",
            "A.B.EXAMPLE.COM:443",
        ] {
            assert!(explain_host_rules(&rules, allowed, &[]).allow, "{allowed}");
        }
        for denied in ["example.com", "evil-example.com", "a.evil-example.com"] {
            assert!(!explain_host_rules(&rules, denied, &[]).allow, "{denied}");
        }
    }

    #[test]
    fn host_mid_label_wildcard_matches_exactly_one_label() {
        let rules = ["a.*.example.com:443"];
        assert!(explain_host_rules(&rules, "a.foo.example.com:443", &[]).allow);
        // Wrong depth
        assert!(!explain_host_rules(&rules, "a.foo.bar.example.com:443", &[]).allow);
        assert!(!explain_host_rules(&rules, "a.example.com:443", &[]).allow);
        // Wrong port
        assert!(!explain_host_rules(&rules, "a.foo.example.com:80", &[]).allow);
        assert!(!explain_host_rules(&rules, "a.foo.example.com", &[]).allow);
    }

    #[test]
    fn host_cidr_and_exact_opt_in_private_ranges() {
        let rules = [
            "10.40.0.0/16",
            "192.168.50.0/24:8443",
            "[fd00:abcd::/32]:443",
            "localhost:5432",
            "169.254.169.254:80",
        ];
        assert!(explain_host_rules(&rules, "10.40.12.34:443", &[]).allow);
        assert!(!explain_host_rules(&rules, "10.41.0.1:443", &[]).allow);
        assert!(explain_host_rules(&rules, "192.168.50.10:8443", &[]).allow);
        assert!(!explain_host_rules(&rules, "192.168.50.10:80", &[]).allow);
        assert!(explain_host_rules(&rules, "[fd00:abcd::1]:443", &[]).allow);
        assert!(explain_host_rules(&rules, "localhost:5432", &[]).allow);
        assert!(!explain_host_rules(&rules, "localhost:5433", &[]).allow);
        assert!(explain_host_rules(&rules, "169.254.169.254:80", &[]).allow);
    }

    #[test]
    fn host_negation_always_wins() {
        let rules = vec![
            "*.amazonaws.com:443".to_owned(),
            "!sts.gov-east-1.amazonaws.com".to_owned(),
        ];
        let allowed = check_host(&rules, "s3.us-east-1.amazonaws.com", Some(443));
        assert!(allowed.allow);
        assert_eq!(allowed.rule.as_deref(), Some("*.amazonaws.com:443"));

        let denied = check_host(&rules, "sts.gov-east-1.amazonaws.com", Some(443));
        assert!(!denied.allow);
        assert_eq!(
            denied.rule.as_deref(),
            Some("!sts.gov-east-1.amazonaws.com")
        );
    }

    #[test]
    fn host_dns_rebinding_blocks_public_name_resolving_to_private_ip() {
        let rules = ["*.eks.acme.internal:443"];
        let rebind_ip: IpAddr = "169.254.169.254".parse().unwrap();
        let res = explain_host_rules(&rules, "core.eks.acme.internal:443", &[rebind_ip]);
        assert!(!res.allow);
        assert_eq!(res.reason, "implicit private/metadata deny");

        // When the private CIDR is also explicitly allowed, it passes.
        let rules_with_cidr = ["*.eks.acme.internal:443", "10.40.0.0/16"];
        let corp_ip: IpAddr = "10.40.5.9".parse().unwrap();
        let res_ok = explain_host_rules(&rules_with_cidr, "core.eks.acme.internal:443", &[corp_ip]);
        assert!(res_ok.allow);
    }

    #[test]
    fn host_rule_validation_rejects_bad_inputs() {
        for bad in [
            "",
            "!",
            "!!example.com",
            "https://example.com",
            "example.com/path",
            "foo*.example.com",
            "example.com:0",
            "example.com:99999",
            "10.0.0.0/99",
            "[::1",
        ] {
            assert!(
                validate_host_rule(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn check_url_enforces_host_and_port_and_scheme() {
        let rules = vec!["api.example.com:443".to_owned(), "*.allowed.org".to_owned()];
        assert!(check_url(&rules, "https://api.example.com/v1/items").allow);
        assert!(!check_url(&rules, "http://api.example.com/v1/items").allow);
        assert!(check_url(&rules, "http://sub.allowed.org/foo").allow);
        assert!(!check_url(&rules, "https://evil.org/").allow);
        assert!(!check_url(&rules, "file:///etc/passwd").allow);
        assert!(!check_url(&rules, "http://169.254.169.254/latest/meta-data/").allow);
    }

    #[test]
    fn path_matching_tilde_wildcards_traversal_and_readonly() {
        let home = Path::new("/Users/alice");
        let grants = vec![
            PathGrant {
                glob: "~/.aws/sso/cache/*".to_owned(),
                write: false,
            },
            PathGrant {
                glob: "~/work/acme-infra/**".to_owned(),
                write: true,
            },
        ];

        assert!(
            check_path_with_home(
                &grants,
                Path::new("~/.aws/sso/cache/tok.json"),
                false,
                Some(home),
                false,
            )
            .allow
        );
        assert!(
            !check_path_with_home(
                &grants,
                Path::new("~/.aws/sso/cache/sub/tok.json"),
                false,
                Some(home),
                false,
            )
            .allow
        );
        assert!(
            !check_path_with_home(
                &grants,
                Path::new("/Users/alice/.aws/sso/cache/tok.json"),
                true,
                Some(home),
                false,
            )
            .allow
        );
        assert!(
            check_path_with_home(
                &grants,
                Path::new("~/work/acme-infra/terraform/prod/main.tf"),
                true,
                Some(home),
                false,
            )
            .allow
        );
        assert!(
            !check_path_with_home(
                &grants,
                Path::new("~/work/acme-infra/../../.ssh/id_ed25519"),
                false,
                Some(home),
                false,
            )
            .allow
        );
        let capped = check_path_with_home(
            &grants,
            Path::new("~/work/acme-infra/main.tf"),
            true,
            Some(home),
            true,
        );
        assert!(!capped.allow);
        assert_eq!(capped.reason, "environment policy is read_only");
    }

    #[cfg(unix)]
    #[test]
    fn path_symlink_escape_is_denied() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let allowed = tmp.path().join("allowed");
        let secret = tmp.path().join("secret");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&secret).unwrap();
        let secret_file = secret.join("creds");
        std::fs::write(&secret_file, "nope").unwrap();
        let escape_link = allowed.join("escape");
        symlink(&secret_file, &escape_link).unwrap();

        let grants = vec![PathGrant {
            glob: format!("{}/**", allowed.display()),
            write: true,
        }];
        let ok_file = allowed.join("ok.txt");
        std::fs::write(&ok_file, "ok").unwrap();
        assert!(check_path(&grants, &ok_file, false).allow);
        assert!(!check_path(&grants, &escape_link, false).allow);
    }

    #[test]
    fn path_validation_rejects_relative_paths() {
        assert!(validate_path_glob("relative/path/**").is_err());
        assert!(validate_path_glob("./local").is_err());
        assert!(validate_path_glob("~/ok/**").is_ok());
        assert!(validate_path_glob("/etc/hosts").is_ok());
    }

    #[test]
    fn toolchain_caches_preset_includes_expected_paths() {
        let paths = preset_paths("toolchain-caches");
        assert!(paths.iter().any(|(g, w)| g == "~/.cargo/registry/**" && *w));
        assert!(paths.iter().any(|(g, w)| g == "~/.rustup/**" && !*w));
        assert!(paths.iter().any(|(g, w)| g == "~/.npm/**" && *w));
        assert!(preset_paths("unknown-preset").is_empty());
    }

    #[test]
    fn credential_paths_cover_all_catalog_entries_in_tilde_form() {
        let paths = credential_paths();
        assert!(!paths.is_empty());
        for p in &paths {
            assert!(p.starts_with("~/"), "expected ~/ form, got `{p}`");
        }
        // Every category required by §23.3 (macOS + Linux variants)
        for required in [
            "~/.aws/credentials",
            "~/.config/gcloud",
            "~/.azure",
            "~/.kube/config",
            "~/.ssh/id_ed25519",
            "~/.ssh/id_rsa",
            "~/.docker/config.json",
            "~/.config/gh/hosts.yml",
            "~/.git-credentials",
            "~/.netrc",
            "~/.npmrc",
            "~/.pypirc",
            "~/.cargo/credentials.toml",
            "~/.terraform.d/credentials.tfrc.json",
            "~/.pulumi/credentials.json",
            "~/.pgpass",
            "~/.my.cnf",
            "~/.vault-token",
            "~/.config/op",
            "~/Library/Preferences/.wrangler/config/default.toml",
            "~/.config/.wrangler/config/default.toml",
            "~/Library/Application Support/com.vercel.cli/auth.json",
            "~/.local/share/com.vercel.cli/auth.json",
            "~/.fly/config.yml",
            "~/Library/Application Support/doctl/config.yaml",
            "~/.config/doctl/config.yaml",
            "~/Library/Application Support/hcloud/cli.toml",
            "~/.config/hcloud/cli.toml",
            "~/.config/argocd/config",
            "~/.config/rclone/rclone.conf",
            "~/.s3cfg",
            "~/.mc/config.json",
        ] {
            assert!(
                paths.iter().any(|p| p == required),
                "credential_paths() missing `{required}`"
            );
        }
    }

    #[test]
    fn fence_ordering_and_parsing() {
        assert_eq!(Fence::default(), Fence::Open);
        assert!(Fence::Open < Fence::Standard);
        assert!(Fence::Standard < Fence::Strict);
        assert_eq!("open".parse::<Fence>(), Ok(Fence::Open));
        assert_eq!("STANDARD".parse::<Fence>(), Ok(Fence::Standard));
        assert_eq!(" strict ".parse::<Fence>(), Ok(Fence::Strict));
        assert!("bogus".parse::<Fence>().is_err());
    }

    #[test]
    fn check_host_fenced_open_allows_everything() {
        let empty: Vec<String> = Vec::new();
        assert!(check_host_fenced(Fence::Open, &empty, "api.github.com", Some(443)).allow);
        assert!(check_host_fenced(Fence::Open, &empty, "192.168.1.10", Some(80)).allow);
        assert!(check_host_fenced(Fence::Open, &empty, "100.64.0.1", Some(443)).allow);
        assert!(check_host_fenced(Fence::Open, &empty, "169.254.169.254", Some(80)).allow);
        assert!(check_host_fenced(Fence::Open, &empty, "fd00:ec2::254", Some(80)).allow);
        assert!(check_host_fenced(Fence::Open, &empty, "localhost", Some(3000)).allow);
    }

    #[test]
    fn check_host_fenced_standard_allows_public_denies_private_and_always_denies_metadata() {
        let empty: Vec<String> = Vec::new();
        // Public internet allowed with empty rules
        assert!(check_host_fenced(Fence::Standard, &empty, "api.github.com", Some(443)).allow);
        assert!(check_host_fenced(Fence::Standard, &empty, "1.1.1.1", Some(443)).allow);
        assert!(check_host_fenced(Fence::Standard, &empty, "100.63.255.255", Some(443)).allow);
        assert!(check_host_fenced(Fence::Standard, &empty, "100.128.0.1", Some(443)).allow);

        // Private / LAN / loopback / Tailscale denied unless listed
        for denied in [
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "127.0.0.1",
            "localhost",
            "100.64.0.1",
            "100.127.255.254",
            "fd7a:115c:a1e0::1",
            "fc00::1",
            "fe80::1",
            "::1",
        ] {
            let d = check_host_fenced(Fence::Standard, &empty, denied, Some(443));
            assert!(
                !d.allow,
                "expected `{denied}` denied in standard, got {d:?}"
            );
        }

        // Listed private/LAN/Tailscale allowed in standard
        let listed = vec![
            "10.40.0.0/16".to_owned(),
            "100.64.0.0/10:443".to_owned(),
            "[fd7a:115c:a1e0::/48]:443".to_owned(),
            "localhost:5432".to_owned(),
            "!evil.example.com".to_owned(),
        ];
        assert!(check_host_fenced(Fence::Standard, &listed, "10.40.1.5", Some(5432)).allow);
        assert!(check_host_fenced(Fence::Standard, &listed, "100.100.100.100", Some(443)).allow);
        assert!(!check_host_fenced(Fence::Standard, &listed, "100.100.100.100", Some(80)).allow);
        assert!(check_host_fenced(Fence::Standard, &listed, "fd7a:115c:a1e0::42", Some(443)).allow);
        assert!(check_host_fenced(Fence::Standard, &listed, "localhost", Some(5432)).allow);
        assert!(!check_host_fenced(Fence::Standard, &listed, "evil.example.com", Some(443)).allow);

        // Metadata (169.254.169.254, ::ffff:169.254.169.254, fd00:ec2::254) ALWAYS denied
        // in standard even when explicitly listed or covered by a CIDR!
        let metadata_rules = vec![
            "169.254.169.254".to_owned(),
            "169.254.169.254:80".to_owned(),
            "169.254.0.0/16".to_owned(),
            "[fd00:ec2::254]:80".to_owned(),
            "fd00::/8".to_owned(),
        ];
        for meta in [
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "fd00:ec2::254",
            "metadata.google.internal",
        ] {
            let d = check_host_fenced(Fence::Standard, &metadata_rules, meta, Some(80));
            assert!(
                !d.allow,
                "metadata `{meta}` must ALWAYS be denied in standard"
            );
            assert!(
                d.reason.contains("metadata"),
                "expected metadata reason, got: {}",
                d.reason
            );
        }

        // DNS rebinding to private or metadata IP in standard
        let rebind_priv = check_host_fenced_with_ips(
            Fence::Standard,
            &empty,
            "public.example.com",
            Some(443),
            &["10.0.0.5".parse().unwrap()],
        );
        assert!(!rebind_priv.allow);

        let rebind_meta = check_host_fenced_with_ips(
            Fence::Standard,
            &metadata_rules,
            "public.example.com",
            Some(80),
            &["fd00:ec2::254".parse().unwrap()],
        );
        assert!(!rebind_meta.allow);
        assert!(rebind_meta.reason.contains("metadata"));
    }

    #[test]
    fn check_host_fenced_strict_requires_explicit_rule() {
        let rules = vec!["api.github.com:443".to_owned()];
        assert!(check_host_fenced(Fence::Strict, &rules, "api.github.com", Some(443)).allow);
        assert!(!check_host_fenced(Fence::Strict, &rules, "example.org", Some(443)).allow);
        assert!(check_url_fenced(Fence::Standard, &[], "https://example.org/").allow);
        assert!(!check_url_fenced(Fence::Standard, &[], "http://169.254.169.254/latest").allow);
        assert!(!check_url_fenced(Fence::Strict, &rules, "https://example.org/").allow);
    }

    #[test]
    fn b6_rejects_numeric_decimal_octal_hex_short_ipv4_host_forms() {
        let star = vec!["*".to_owned()];
        for bogus in [
            "2852039166",          // 169.254.169.254 decimal
            "127.1",               // 127.0.0.1 short
            "127.0.1",             // 127.0.0.1 3-part
            "0x7f.1",              // 127.0.0.1 hex+short
            "0x7f000001",          // 127.0.0.1 hex
            "0177.0.0.1",          // 127.0.0.1 octal
            "0177.1",              // 127.0.0.1 octal+short
            "0251.0376.0251.0376", // 169.254.169.254 octal
            "169.254.43518",       // 169.254.169.254 3-part
            "0xa9fea9fe",          // 169.254.169.254 hex
            "16843009",            // 1.1.1.1 decimal
            "127.0.0.0x1",         // trailing hex label
        ] {
            assert!(
                parse_host_target(bogus).is_err(),
                "parse_host_target must reject `{bogus}`"
            );
            assert!(
                validate_host_rule(bogus).is_err(),
                "validate_host_rule must reject `{bogus}`"
            );
            assert!(
                !check_host(&star, bogus, Some(80)).allow,
                "`{bogus}` must be denied under `*`"
            );
            assert!(
                !check_host_fenced(Fence::Standard, &[], bogus, Some(80)).allow,
                "`{bogus}` must be denied in Standard fence"
            );
        }

        // Direct classification helpers also recognize non-canonical IMDS/loopback encodings.
        assert!(is_metadata_host("2852039166", None));
        assert!(is_metadata_host("0xa9fea9fe", None));
        assert!(is_metadata_host("0251.0376.0251.0376", None));
        assert!(is_private_host("127.1", None));
        assert!(is_private_host("0x7f.1", None));
        assert!(is_private_host("0177.0.0.1", None));
    }

    #[test]
    fn b6_classifies_ipv4_compatible_and_nat64_by_embedded_ipv4() {
        let star = vec!["*".to_owned()];

        // Metadata embedded in ::/96 and 64:ff9b::/96 -> always metadata + private!
        for meta_v6 in ["::169.254.169.254", "64:ff9b::169.254.169.254"] {
            let ip: IpAddr = meta_v6.parse().unwrap();
            assert!(
                is_metadata_ip(ip),
                "{meta_v6} must be classified as metadata"
            );
            assert_eq!(private_ip_range_label(ip), Some("169.254.0.0/16"));
            assert!(!check_host(&star, meta_v6, Some(80)).allow);
            assert!(
                !check_host_fenced(
                    Fence::Standard,
                    &["64:ff9b::/96".to_owned(), "::/96".to_owned()],
                    meta_v6,
                    Some(80)
                )
                .allow,
                "{meta_v6} must ALWAYS be denied in Standard fence even if CIDR is listed"
            );
            // DNS rebinding to NAT64 / IPv4-compatible IMDS must be denied.
            assert!(
                !check_host_fenced_with_ips(
                    Fence::Standard,
                    &[],
                    "pub.example.com",
                    Some(80),
                    &[ip]
                )
                .allow
            );
        }

        // Loopback, RFC1918, and Tailscale/CGNAT embedded in ::/96 and 64:ff9b::/96 -> private!
        for (addr, expected_range) in [
            ("::127.0.0.1", "127.0.0.0/8"),
            ("64:ff9b::127.0.0.1", "127.0.0.0/8"),
            ("::10.0.0.1", "10.0.0.0/8"),
            ("64:ff9b::10.0.0.1", "10.0.0.0/8"),
            ("::192.168.1.1", "192.168.0.0/16"),
            ("64:ff9b::192.168.1.1", "192.168.0.0/16"),
            ("::100.64.0.1", "100.64.0.0/10"),
            ("64:ff9b::100.64.0.1", "100.64.0.0/10"),
        ] {
            let ip: IpAddr = addr.parse().unwrap();
            assert_eq!(
                private_ip_range_label(ip),
                Some(expected_range),
                "wrong range for {addr}"
            );
            assert!(
                !check_host(&star, addr, Some(443)).allow,
                "{addr} denied under `*`"
            );
            assert!(
                !check_host_fenced(Fence::Standard, &[], addr, Some(443)).allow,
                "{addr} denied in Standard fence"
            );
        }
        assert!(is_loopback_ip("::127.0.0.1".parse().unwrap()));
        assert!(is_loopback_ip("64:ff9b::127.0.0.1".parse().unwrap()));

        // Public IPv4 embedded in ::/96 and 64:ff9b::/96 -> public, unless negated by IPv4 rule.
        for pub_v6 in ["::93.184.216.34", "64:ff9b::93.184.216.34"] {
            let ip: IpAddr = pub_v6.parse().unwrap();
            assert_eq!(private_ip_range_label(ip), None);
            assert!(check_host_fenced(Fence::Standard, &[], pub_v6, Some(443)).allow);
            assert!(
                !check_host_fenced(
                    Fence::Standard,
                    &["!93.184.216.34".to_owned()],
                    pub_v6,
                    Some(443)
                )
                .allow,
                "!ipv4 negation must also block {pub_v6}"
            );
        }
    }
}
