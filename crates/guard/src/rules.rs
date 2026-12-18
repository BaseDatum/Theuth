//! Host rule evaluator for the guard session proxy and TCP relays (design doc 232 §4, §20.2, §23.3).
//!
//! Delegates rule parsing, wildcard/CIDR matching, private/Tailscale/metadata classification,
//! and fenced host evaluation to [`access_rules`], while preserving guard's DNS-rebinding /
//! resolved-IP layer, relay target extraction, and direct-allow compilation.

use std::fmt;
use std::net::IpAddr;

pub use access_rules::{
    Fence, canonicalize_ip as canonical_ip, is_localhost_name, is_loopback_ip, is_metadata_ip,
    is_private_ip as is_private_or_metadata_ip, normalize_host, private_ip_range_label,
};
use access_rules::{HostMatcher, ParsedHostRule, ParsedHostTarget};

use crate::policy::DirectAllow;

/// Decision produced by [`HostRuleSet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Connection is allowed.
    Allow,
    /// Connection is denied.
    Deny,
}

/// Detailed result of evaluating a host or resolved IPs against a [`HostRuleSet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEvalResult {
    /// Allow or deny.
    pub decision: Decision,
    /// The raw rule that determined the decision, if any.
    pub matched_rule: Option<String>,
    /// Human-readable explanation.
    pub reason: String,
}

impl HostEvalResult {
    /// Convenience check for `decision == Decision::Allow`.
    #[must_use]
    pub fn is_allowed(&self) -> bool {
        self.decision == Decision::Allow
    }

    fn from_access_decision(d: access_rules::Decision) -> Self {
        Self {
            decision: if d.allow {
                Decision::Allow
            } else {
                Decision::Deny
            },
            matched_rule: d.rule,
            reason: d.reason,
        }
    }
}

/// Errors encountered while parsing a host rule.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuleParseError {
    /// The rule string was empty.
    #[error("empty host rule")]
    Empty,
    /// Port number was invalid or out of range `1..=65535`.
    #[error("invalid port in rule '{rule}': {detail}")]
    InvalidPort {
        /// Original rule string.
        rule: String,
        /// Reason parsing failed.
        detail: String,
    },
    /// CIDR prefix length or address was invalid.
    #[error("invalid CIDR in rule '{rule}': {detail}")]
    InvalidCidr {
        /// Original rule string.
        rule: String,
        /// Reason parsing failed.
        detail: String,
    },
    /// Host pattern syntax was invalid.
    #[error("invalid host pattern in rule '{rule}': {detail}")]
    InvalidPattern {
        /// Original rule string.
        rule: String,
        /// Reason parsing failed.
        detail: String,
    },
}

/// One parsed host rule (positive or negated), backed by [`access_rules::ParsedHostRule`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRule {
    /// Original raw rule string (trimmed).
    pub raw: String,
    /// True if prefixed with `!`.
    pub is_deny: bool,
    /// Optional port constraint (`None` = any port).
    pub port: Option<u16>,
    parsed: ParsedHostRule,
}

impl fmt::Display for HostRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl HostRule {
    /// Parse a single §4 host rule string via [`access_rules::parse_host_rule`].
    pub fn parse(raw: &str) -> Result<Self, RuleParseError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RuleParseError::Empty);
        }
        let parsed = access_rules::parse_host_rule(trimmed).map_err(|detail| {
            let lower = detail.to_ascii_lowercase();
            if lower.contains("port") {
                RuleParseError::InvalidPort {
                    rule: raw.to_string(),
                    detail,
                }
            } else if lower.contains("cidr") {
                RuleParseError::InvalidCidr {
                    rule: raw.to_string(),
                    detail,
                }
            } else {
                RuleParseError::InvalidPattern {
                    rule: raw.to_string(),
                    detail,
                }
            }
        })?;
        Ok(Self {
            raw: trimmed.to_string(),
            is_deny: parsed.negated,
            port: parsed.port,
            parsed,
        })
    }

    /// True if this rule matches `target` (delegating to [`access_rules::ParsedHostRule`]).
    fn matches_target(&self, target: &ParsedHostTarget) -> bool {
        self.parsed.matches_target(target)
    }

    /// True if this rule matches an IP address on `port`.
    fn matches_ip(&self, ip: IpAddr, port: u16) -> bool {
        self.parsed.matches_ip(ip, Some(port))
    }

    /// True if this rule is an explicit positive IP or CIDR opt-in matching `(ip, port)`.
    fn explicitly_allows_ip(&self, ip: IpAddr, port: u16) -> bool {
        !self.is_deny
            && matches!(
                self.parsed.matcher,
                HostMatcher::ExactIp(_) | HostMatcher::Cidr(_)
            )
            && self.parsed.matches_ip(ip, Some(port))
    }

    /// True if this rule is an explicit positive opt-in for a private target (CIDR, exact IP,
    /// or exact `localhost` host).
    fn explicitly_allows_target(&self, target: &ParsedHostTarget) -> bool {
        self.parsed.is_explicit_private_opt_in() && self.parsed.matches_target(target)
    }
}

/// A concrete `host:port` target eligible for a per-session loopback TCP relay (§23.3).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RelayTarget {
    /// Normalized host string (hostname without brackets, or canonical IP literal).
    pub host: String,
    /// Explicit destination TCP port.
    pub port: u16,
    /// Canonical `host:port` (or `[ipv6]:port`) display form used in [`tools::spawn_wrap::RelayInfo::target`].
    pub target: String,
    /// True when this target refers to loopback (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`).
    pub loopback: bool,
}

/// Compiled collection of host rules for a guarded session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRuleSet {
    fence: Fence,
    raw_rules: Vec<String>,
    denies: Vec<HostRule>,
    allows: Vec<HostRule>,
}

impl Default for HostRuleSet {
    fn default() -> Self {
        Self {
            fence: Fence::Strict,
            raw_rules: Vec::new(),
            denies: Vec::new(),
            allows: Vec::new(),
        }
    }
}

impl HostRuleSet {
    /// Parse a list of raw §4 host rule strings under [`Fence::Strict`] (default for existing callers).
    pub fn parse_all<I, S>(rules: I) -> Result<Self, RuleParseError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::parse_all_with_fence(rules, Fence::Strict)
    }

    /// Parse a list of raw §4 host rule strings with an explicit [`Fence`] (§20.2, §23.3).
    pub fn parse_all_with_fence<I, S>(rules: I, fence: Fence) -> Result<Self, RuleParseError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut set = Self {
            fence,
            raw_rules: Vec::new(),
            denies: Vec::new(),
            allows: Vec::new(),
        };
        for raw in rules {
            let parsed = HostRule::parse(raw.as_ref())?;
            set.raw_rules.push(parsed.raw.clone());
            if parsed.is_deny {
                set.denies.push(parsed);
            } else {
                set.allows.push(parsed);
            }
        }
        Ok(set)
    }

    /// Active [`Fence`] for this ruleset.
    #[must_use]
    pub fn fence(&self) -> Fence {
        self.fence
    }

    /// Raw host rule strings in this ruleset.
    #[must_use]
    pub fn raw_rules(&self) -> &[String] {
        &self.raw_rules
    }

    /// Evaluate a requested `(host, port)` statically (before DNS resolution).
    #[must_use]
    pub fn evaluate_host(&self, host: &str, port: u16) -> HostEvalResult {
        self.evaluate_resolved(host, port, &[])
    }

    /// Evaluate a requested `(host, port)` together with all DNS-resolved IPs.
    ///
    /// Delegates rule semantics and fenced checks to [`access_rules`], while enforcing
    /// DNS-rebinding protection and guard's resolved-IP CIDR matching:
    /// - [`Fence::Open`]: allows any valid host/port.
    /// - [`Fence::Standard`]: delegates to [`access_rules::check_host_fenced_with_ips`]
    ///   (public internet allowed, private/LAN/tailnet denied unless explicitly listed,
    ///   cloud metadata `169.254.169.254` / `fd00:ec2::254` always denied).
    /// - [`Fence::Strict`]: `!rule` beats allow; private/metadata/tailnet target or resolved IP
    ///   requires explicit CIDR / exact IP / exact `localhost` opt-in; requires a matching
    ///   positive rule (or every resolved IP matching an explicit CIDR/exact-IP allow rule).
    #[must_use]
    pub fn evaluate_resolved(
        &self,
        host: &str,
        port: u16,
        resolved_ips: &[IpAddr],
    ) -> HostEvalResult {
        let norm = normalize_host(host);
        if norm.is_empty() {
            return HostEvalResult {
                decision: Decision::Deny,
                matched_rule: None,
                reason: "empty host".to_string(),
            };
        }

        if self.fence != Fence::Strict {
            let decision = access_rules::check_host_fenced_with_ips(
                self.fence,
                &self.raw_rules,
                &norm,
                Some(port),
                resolved_ips,
            );
            return HostEvalResult::from_access_decision(decision);
        }

        let target = match parse_target(&norm, port) {
            Ok(t) => t,
            Err(reason) => {
                return HostEvalResult {
                    decision: Decision::Deny,
                    matched_rule: None,
                    reason,
                };
            }
        };

        // 1. Check `!rule` against hostname AND every resolved IP.
        for rule in &self.denies {
            if rule.matches_target(&target) {
                return HostEvalResult {
                    decision: Decision::Deny,
                    matched_rule: Some(rule.raw.clone()),
                    reason: format!("denied by rule {}", rule.raw),
                };
            }
            for &ip in resolved_ips {
                if rule.matches_ip(ip, port) {
                    return HostEvalResult {
                        decision: Decision::Deny,
                        matched_rule: Some(rule.raw.clone()),
                        reason: format!("denied resolved IP {ip} by rule {}", rule.raw),
                    };
                }
            }
        }

        // 2. Check private/metadata/Tailscale host literal and every resolved IP.
        let host_is_localhost = target.ip.is_none() && is_localhost_name(&target.host);
        if let Some(range) = access_rules::private_host_range_label(&target.host, target.ip)
            && !self
                .allows
                .iter()
                .any(|r| r.explicitly_allows_target(&target))
        {
            return HostEvalResult {
                decision: Decision::Deny,
                matched_rule: None,
                reason: format!("implicit private/metadata deny ({range})"),
            };
        }

        for &raw_ip in resolved_ips {
            let ip = canonical_ip(raw_ip);
            if let Some(range) = private_ip_range_label(ip) {
                let explicit_ip_ok = self.allows.iter().any(|r| r.explicitly_allows_ip(ip, port));
                let explicit_localhost_ok = host_is_localhost
                    && is_loopback_ip(ip)
                    && self
                        .allows
                        .iter()
                        .any(|r| r.explicitly_allows_target(&target));
                if !explicit_ip_ok && !explicit_localhost_ok {
                    return HostEvalResult {
                        decision: Decision::Deny,
                        matched_rule: None,
                        reason: format!(
                            "implicit private/metadata deny (DNS resolved {} to {ip} in {range})",
                            target.host
                        ),
                    };
                }
            }
        }

        // 3. Require a positive rule matching the requested host/port.
        for rule in &self.allows {
            if rule.matches_target(&target) {
                return HostEvalResult {
                    decision: Decision::Allow,
                    matched_rule: Some(rule.raw.clone()),
                    reason: format!("allowed by rule {}", rule.raw),
                };
            }
        }

        // Also allow if `resolved_ips` is non-empty and EVERY resolved IP matches an
        // explicit CIDR/exact-IP allow rule (e.g. `10.40.0.0/16` covering internal DNS).
        if !resolved_ips.is_empty() {
            let mut matched_cidr: Option<String> = None;
            let all_ips_explicitly_allowed = resolved_ips.iter().all(|&ip| {
                if let Some(r) = self
                    .allows
                    .iter()
                    .find(|r| r.explicitly_allows_ip(ip, port))
                {
                    if matched_cidr.is_none() {
                        matched_cidr = Some(r.raw.clone());
                    }
                    true
                } else {
                    false
                }
            });
            if all_ips_explicitly_allowed && let Some(rule_str) = matched_cidr {
                return HostEvalResult {
                    decision: Decision::Allow,
                    matched_rule: Some(rule_str.clone()),
                    reason: format!("allowed resolved IP by rule {rule_str}"),
                };
            }
        }

        // 4. Default deny.
        HostEvalResult {
            decision: Decision::Deny,
            matched_rule: None,
            reason: "default deny".to_string(),
        }
    }

    /// Extract concrete `host:port` and `ip:port` targets eligible for loopback TCP relays
    /// in `standard` / `strict` fences (§23.3).
    ///
    /// Wildcards (`*`, `*.example.com:443`), CIDRs (`10.50.0.0/16:6379`), negated rules,
    /// and targets denied by `!rule` or standard-fence metadata rules are excluded.
    #[must_use]
    pub fn relay_targets(&self) -> Vec<RelayTarget> {
        if self.fence < Fence::Standard {
            return Vec::new();
        }
        let mut out = Vec::new();
        for rule in &self.allows {
            let Some(port) = rule.port else {
                continue;
            };
            match &rule.parsed.matcher {
                HostMatcher::ExactIp(ip) => {
                    let ip_str = ip.to_string();
                    if !self.evaluate_host(&ip_str, port).is_allowed() {
                        continue;
                    }
                    let target = format_host_port(&ip_str, port);
                    out.push(RelayTarget {
                        host: ip_str,
                        port,
                        target,
                        loopback: is_loopback_ip(*ip),
                    });
                }
                HostMatcher::ExactHost(host) => {
                    if !self.evaluate_host(host, port).is_allowed() {
                        continue;
                    }
                    let target = format_host_port(host, port);
                    out.push(RelayTarget {
                        host: host.clone(),
                        port,
                        target,
                        loopback: is_localhost_name(host),
                    });
                }
                HostMatcher::AnyPublic
                | HostMatcher::Cidr(_)
                | HostMatcher::LeadingSubdomain(_)
                | HostMatcher::ExactDepth(_) => {}
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Extract kernel-level direct-allow candidates from positive rules with an explicit port
    /// (232 §17.2 B4 & B5).
    ///
    /// - Exact `ip:port`, `cidr:port`, and `localhost:port` rules produce immediate `static_allows`.
    /// - Exact non-localhost `hostname:port` rules are returned in `hostnames` for DNS resolution.
    /// - Wildcard rules (`*`, `*.example.com:443`) are intentionally excluded (proxy-only).
    #[must_use]
    pub fn direct_rule_candidates(&self) -> DirectRuleCandidates {
        let mut static_allows = Vec::new();
        let mut hostnames = Vec::new();

        for rule in &self.allows {
            let Some(port) = rule.port else {
                continue;
            };
            match &rule.parsed.matcher {
                HostMatcher::ExactIp(ip) => {
                    let ip_str = ip.to_string();
                    if !self.evaluate_host(&ip_str, port).is_allowed() {
                        continue;
                    }
                    let loopback = is_loopback_ip(*ip);
                    static_allows.push(DirectAllow {
                        target: if loopback {
                            "localhost".to_string()
                        } else {
                            ip_str
                        },
                        port,
                        loopback,
                    });
                }
                HostMatcher::Cidr(net) => {
                    let denied_entire_cidr = self
                        .denies
                        .iter()
                        .any(|d| d.parsed.covers_cidr(&rule.parsed, Some(port)));
                    if denied_entire_cidr {
                        continue;
                    }
                    let loopback = rule.parsed.is_loopback_cidr();
                    static_allows.push(DirectAllow {
                        target: if loopback {
                            "localhost".to_string()
                        } else {
                            net.to_string()
                        },
                        port,
                        loopback,
                    });
                }
                HostMatcher::ExactHost(host) => {
                    if !self.evaluate_host(host, port).is_allowed() {
                        continue;
                    }
                    if is_localhost_name(host) {
                        static_allows.push(DirectAllow {
                            target: "localhost".to_string(),
                            port,
                            loopback: true,
                        });
                    } else {
                        hostnames.push((host.clone(), port));
                    }
                }
                HostMatcher::AnyPublic
                | HostMatcher::LeadingSubdomain(_)
                | HostMatcher::ExactDepth(_) => {}
            }
        }

        static_allows.sort();
        static_allows.dedup();
        hostnames.sort();
        hostnames.dedup();

        DirectRuleCandidates {
            static_allows,
            hostnames,
        }
    }

    /// Combine static direct allows with DNS-resolved `hostname:port` results, validating
    /// every resolved IP against `self.evaluate_resolved` so negations and implicit
    /// private/metadata denies are never bypassed.
    #[must_use]
    pub fn compile_direct_allows(
        &self,
        resolved_hosts: &[(String, u16, Vec<IpAddr>)],
    ) -> Vec<DirectAllow> {
        let mut out = self.direct_rule_candidates().static_allows;
        for (host, port, ips) in resolved_hosts {
            for &raw_ip in ips {
                let ip = canonical_ip(raw_ip);
                if self.evaluate_resolved(host, *port, &[ip]).is_allowed() {
                    let loopback = is_loopback_ip(ip);
                    out.push(DirectAllow {
                        target: if loopback {
                            "localhost".to_string()
                        } else {
                            ip.to_string()
                        },
                        port: *port,
                        loopback,
                    });
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Extract non-relay direct kernel allows (§23.3):
    /// - Keeps explicit loopback allows (`localhost:PORT`, `127.0.0.1:PORT`, `[::1]:PORT`).
    /// - Drops non-loopback `exact ip:port` and `hostname:port` allows because those are now
    ///   served via exact-target loopback relays (`127.0.0.1:N`).
    /// - Keeps non-loopback `cidr:port` allows ONLY in [`Fence::Strict`] (with a `port-wide`
    ///   diagnostic warning when compiled to macOS Seatbelt).
    #[must_use]
    pub fn non_relay_direct_allows(&self) -> Vec<DirectAllow> {
        let mut out = Vec::new();
        for rule in &self.allows {
            let Some(port) = rule.port else {
                continue;
            };
            match &rule.parsed.matcher {
                HostMatcher::ExactIp(ip) if is_loopback_ip(*ip) => {
                    let ip_str = ip.to_string();
                    if self.evaluate_host(&ip_str, port).is_allowed() {
                        out.push(DirectAllow {
                            target: "localhost".to_string(),
                            port,
                            loopback: true,
                        });
                    }
                }
                HostMatcher::ExactHost(host) if is_localhost_name(host) => {
                    if self.evaluate_host(host, port).is_allowed() {
                        out.push(DirectAllow {
                            target: "localhost".to_string(),
                            port,
                            loopback: true,
                        });
                    }
                }
                HostMatcher::Cidr(net) => {
                    let denied_entire_cidr = self
                        .denies
                        .iter()
                        .any(|d| d.parsed.covers_cidr(&rule.parsed, Some(port)));
                    if denied_entire_cidr {
                        continue;
                    }
                    let loopback = rule.parsed.is_loopback_cidr();
                    if loopback {
                        out.push(DirectAllow {
                            target: "localhost".to_string(),
                            port,
                            loopback: true,
                        });
                    } else if self.fence == Fence::Strict {
                        out.push(DirectAllow {
                            target: net.to_string(),
                            port,
                            loopback: false,
                        });
                    }
                }
                _ => {}
            }
        }
        out.sort();
        out.dedup();
        out
    }
}

/// Direct-allow candidates extracted from a [`HostRuleSet`] (232 §17.2 B4 & B5).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectRuleCandidates {
    /// Immediately concrete direct allows (`ip:port`, `cidr:port`, `localhost:port`).
    pub static_allows: Vec<DirectAllow>,
    /// Exact non-localhost `(hostname, port)` pairs requiring DNS resolution.
    pub hostnames: Vec<(String, u16)>,
}

/// Return the implicit private/metadata label for a normalized host string, if any.
#[must_use]
pub fn private_host_range_label(norm_host: &str) -> Option<&'static str> {
    access_rules::private_host_range_label(norm_host, None)
}

/// True if a normalized host string is `localhost`, `*.localhost`, or a private/metadata IP literal.
#[must_use]
pub fn is_private_host_str(norm_host: &str) -> bool {
    private_host_range_label(norm_host).is_some()
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn parse_target(norm_host: &str, port: u16) -> Result<ParsedHostTarget, String> {
    let target = format_host_port(norm_host, port);
    access_rules::parse_host_target(&target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_wildcard_and_subdomains() {
        let set = HostRuleSet::parse_all([
            "*.amazonaws.com:443",
            "a.*.datadoghq.com:443",
            "10.40.0.0/16",
            "!sts.gov-east-1.amazonaws.com",
        ])
        .unwrap();

        // `*.amazonaws.com:443` matches depth >= 1 on 443, not apex, not other port, not suffix spoof.
        assert!(set.evaluate_host("sts.amazonaws.com", 443).is_allowed());
        assert!(
            set.evaluate_host("s3.us-east-1.amazonaws.com", 443)
                .is_allowed()
        );
        assert!(!set.evaluate_host("amazonaws.com", 443).is_allowed());
        assert!(!set.evaluate_host("evil-amazonaws.com", 443).is_allowed());
        assert!(!set.evaluate_host("sts.amazonaws.com", 80).is_allowed());

        // Negation beats allow.
        let denied = set.evaluate_host("sts.gov-east-1.amazonaws.com", 443);
        assert!(!denied.is_allowed());
        assert_eq!(
            denied.matched_rule.as_deref(),
            Some("!sts.gov-east-1.amazonaws.com")
        );

        // Mid-label `*` matches exactly one label.
        assert!(set.evaluate_host("a.foo.datadoghq.com", 443).is_allowed());
        assert!(
            !set.evaluate_host("a.foo.bar.datadoghq.com", 443)
                .is_allowed()
        );
        assert!(!set.evaluate_host("a.datadoghq.com", 443).is_allowed());

        // Explicit private CIDR opts in 10.40.0.0/16 only.
        assert!(set.evaluate_host("10.40.12.34", 443).is_allowed());
        assert!(set.evaluate_host("10.40.12.34", 80).is_allowed());
        assert!(!set.evaluate_host("10.41.0.1", 443).is_allowed());
    }

    #[test]
    fn star_wildcard_never_allows_private_or_metadata() {
        let set = HostRuleSet::parse_all(["*"]).unwrap();

        assert!(set.evaluate_host("api.github.com", 443).is_allowed());
        assert!(!set.evaluate_host("169.254.169.254", 80).is_allowed());
        assert!(!set.evaluate_host("127.0.0.1", 8080).is_allowed());
        assert!(!set.evaluate_host("10.0.0.1", 443).is_allowed());
        assert!(!set.evaluate_host("172.16.5.5", 443).is_allowed());
        assert!(!set.evaluate_host("192.168.1.1", 443).is_allowed());
        assert!(!set.evaluate_host("0.0.0.0", 80).is_allowed());
        assert!(!set.evaluate_host("::1", 80).is_allowed());
        assert!(!set.evaluate_host("fe80::1", 80).is_allowed());
        assert!(!set.evaluate_host("fd12::1", 80).is_allowed());
        assert!(!set.evaluate_host("localhost", 8080).is_allowed());
        assert!(!set.evaluate_host("foo.localhost", 8080).is_allowed());
    }

    #[test]
    fn dns_rebinding_blocked_even_behind_wildcards_and_ipv4_mapped_v6() {
        let set =
            HostRuleSet::parse_all(["*", "*.example.com:443", "api.example.com:443"]).unwrap();

        // Public IP allowed.
        let ok = set.evaluate_resolved("api.example.com", 443, &["93.184.216.34".parse().unwrap()]);
        assert!(ok.is_allowed());

        // Rebinding to IMDS denied.
        let imds = set.evaluate_resolved(
            "rebind.example.com",
            443,
            &["169.254.169.254".parse().unwrap()],
        );
        assert!(!imds.is_allowed());
        assert!(imds.reason.contains("private/metadata"));

        // Rebinding to loopback denied even for exact host rule (non-localhost).
        let loopback =
            set.evaluate_resolved("api.example.com", 443, &["127.0.0.1".parse().unwrap()]);
        assert!(!loopback.is_allowed());

        // Dual answer (one public + one private) denied.
        let dual = set.evaluate_resolved(
            "api.example.com",
            443,
            &[
                "93.184.216.34".parse().unwrap(),
                "10.0.0.5".parse().unwrap(),
            ],
        );
        assert!(!dual.is_allowed());

        // IPv4-mapped IPv6 IMDS (`::ffff:169.254.169.254`) denied!
        let mapped = set.evaluate_resolved(
            "api.example.com",
            443,
            &["::ffff:169.254.169.254".parse().unwrap()],
        );
        assert!(!mapped.is_allowed());
    }

    #[test]
    fn explicit_cidr_allows_internal_dns_and_ipv6_cidr_with_port() {
        let set = HostRuleSet::parse_all([
            "*.eks.acme.internal:443",
            "10.40.0.0/16",
            "[fd00::/8]:8443",
            "!10.40.99.99",
        ])
        .unwrap();

        // Internal DNS resolving into explicitly opted-in CIDR is allowed.
        assert!(
            set.evaluate_resolved(
                "core.eks.acme.internal",
                443,
                &["10.40.1.5".parse().unwrap()],
            )
            .is_allowed()
        );
        // Same DNS name resolving to negated IP is denied.
        assert!(
            !set.evaluate_resolved(
                "core.eks.acme.internal",
                443,
                &["10.40.99.99".parse().unwrap()],
            )
            .is_allowed()
        );
        // Same DNS name resolving to non-opted-in private IP is denied.
        assert!(
            !set.evaluate_resolved(
                "core.eks.acme.internal",
                443,
                &["10.41.1.5".parse().unwrap()],
            )
            .is_allowed()
        );
        // IPv6 CIDR with port.
        assert!(set.evaluate_host("fd12::1", 8443).is_allowed());
        assert!(!set.evaluate_host("fd12::1", 443).is_allowed());
    }

    #[test]
    fn explicit_localhost_rule_allows_loopback_resolution() {
        let set = HostRuleSet::parse_all(["localhost:8080"]).unwrap();
        assert!(
            set.evaluate_resolved("localhost", 8080, &["127.0.0.1".parse().unwrap()])
                .is_allowed()
        );
        assert!(
            !set.evaluate_resolved("localhost", 9090, &["127.0.0.1".parse().unwrap()])
                .is_allowed()
        );
        assert!(
            !set.evaluate_resolved("localhost", 8080, &["169.254.169.254".parse().unwrap()])
                .is_allowed()
        );
    }

    #[test]
    fn tailscale_cgnat_and_ula_are_implicit_private_unless_explicitly_allowed() {
        let star = HostRuleSet::parse_all(["*"]).unwrap();

        // 100.64.0.0/10 boundaries: 100.63.255.255 is public; 100.64.0.0..=100.127.255.255 private; 100.128.0.0 public.
        assert!(star.evaluate_host("100.63.255.255", 443).is_allowed());
        let ts_v4 = star.evaluate_host("100.64.0.1", 443);
        assert!(!ts_v4.is_allowed());
        assert!(
            ts_v4.reason.contains("100.64.0.0/10"),
            "reason: {}",
            ts_v4.reason
        );
        assert!(!star.evaluate_host("100.127.255.254", 443).is_allowed());
        assert!(star.evaluate_host("100.128.0.1", 443).is_allowed());

        // Tailscale IPv6 fd7a:115c:a1e0::/48.
        let ts_v6 = star.evaluate_host("fd7a:115c:a1e0::1", 443);
        assert!(!ts_v6.is_allowed());
        assert!(
            ts_v6.reason.contains("fd7a:115c:a1e0::/48"),
            "reason: {}",
            ts_v6.reason
        );

        // DNS rebinding to Tailscale IP is blocked under `*`.
        let rebind =
            star.evaluate_resolved("node.ts.net", 443, &["100.100.100.100".parse().unwrap()]);
        assert!(!rebind.is_allowed());
        assert!(rebind.reason.contains("100.64.0.0/10"));

        // Explicit CIDR opt-in allows Tailscale range.
        let explicit =
            HostRuleSet::parse_all(["100.64.0.0/10:443", "[fd7a:115c:a1e0::/48]:443"]).unwrap();
        assert!(explicit.evaluate_host("100.100.100.100", 443).is_allowed());
        assert!(
            explicit
                .evaluate_host("fd7a:115c:a1e0::42", 443)
                .is_allowed()
        );
        assert!(!explicit.evaluate_host("100.100.100.100", 80).is_allowed());
    }

    #[test]
    fn direct_rule_candidates_and_resolved_validation() {
        let set = HostRuleSet::parse_all([
            "*.amazonaws.com:443",
            "10.40.0.5:5432",
            "10.50.0.0/16:6379",
            "10.60.0.0/16", // no port -> not direct
            "localhost:8080",
            "127.0.0.1:9000",
            "db.example.com:5432",
            "rebind.example.com:5432",
            "!10.40.0.5:5432",
        ])
        .unwrap();

        let cand = set.direct_rule_candidates();
        assert!(
            !cand.static_allows.iter().any(|a| a.target == "10.40.0.5"),
            "negated ip:port must be excluded"
        );
        assert!(cand.static_allows.contains(&DirectAllow {
            target: "10.50.0.0/16".to_string(),
            port: 6379,
            loopback: false,
        }));
        assert!(cand.static_allows.contains(&DirectAllow {
            target: "localhost".to_string(),
            port: 8080,
            loopback: true,
        }));
        assert!(cand.static_allows.contains(&DirectAllow {
            target: "localhost".to_string(),
            port: 9000,
            loopback: true,
        }));
        assert!(
            cand.hostnames
                .contains(&("db.example.com".to_string(), 5432))
        );
        assert!(
            cand.hostnames
                .contains(&("rebind.example.com".to_string(), 5432))
        );

        // Resolve hostnames: public IP accepted, IMDS/Tailscale rejected!
        let compiled = set.compile_direct_allows(&[
            (
                "db.example.com".to_string(),
                5432,
                vec!["93.184.216.34".parse().unwrap()],
            ),
            (
                "rebind.example.com".to_string(),
                5432,
                vec![
                    "169.254.169.254".parse().unwrap(),
                    "100.64.1.1".parse().unwrap(),
                ],
            ),
        ]);
        assert!(compiled.contains(&DirectAllow {
            target: "93.184.216.34".to_string(),
            port: 5432,
            loopback: false,
        }));
        assert!(!compiled.iter().any(|a| a.target == "169.254.169.254"));
        assert!(!compiled.iter().any(|a| a.target == "100.64.1.1"));
    }

    #[test]
    fn standard_fence_and_relay_targets() {
        let std_set = HostRuleSet::parse_all_with_fence(
            [
                "db.example.com:5432",
                "10.40.0.5:5432",
                "10.50.0.0/16:6379",
                "169.254.169.254:80",
                "*.amazonaws.com:443",
                "!blocked.example.com:443",
            ],
            Fence::Standard,
        )
        .unwrap();

        // Public allowed, private denied unless listed, metadata always denied.
        assert!(std_set.evaluate_host("example.org", 443).is_allowed());
        assert!(!std_set.evaluate_host("192.168.1.1", 80).is_allowed());
        assert!(!std_set.evaluate_host("100.64.0.5", 443).is_allowed());
        assert!(!std_set.evaluate_host("fd7a:115c:a1e0::1", 443).is_allowed());
        assert!(!std_set.evaluate_host("169.254.169.254", 80).is_allowed());
        assert!(!std_set.evaluate_host("fd00:ec2::254", 80).is_allowed());
        assert!(
            !std_set
                .evaluate_host("blocked.example.com", 443)
                .is_allowed()
        );
        assert!(std_set.evaluate_host("10.40.0.5", 5432).is_allowed());

        // Relay targets include exact host:port and exact ip:port, never wildcards, CIDRs, or denied metadata.
        let relays = std_set.relay_targets();
        assert!(relays.iter().any(|r| r.target == "db.example.com:5432"));
        assert!(relays.iter().any(|r| r.target == "10.40.0.5:5432"));
        assert!(!relays.iter().any(|r| r.target.contains("169.254.169.254")));
        assert!(!relays.iter().any(|r| r.target.contains("10.50.0.0")));

        // Standard fence drops non-loopback CIDR direct allows (no *:port fallback).
        assert!(std_set.non_relay_direct_allows().is_empty());

        // Open fence creates no relays.
        let open_set =
            HostRuleSet::parse_all_with_fence(["db.example.com:5432"], Fence::Open).unwrap();
        assert!(open_set.relay_targets().is_empty());
        assert!(open_set.evaluate_host("192.168.1.1", 80).is_allowed());
    }
}
