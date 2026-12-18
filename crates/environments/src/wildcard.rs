//! Deterministic host/path wildcard matcher and `explain()` evaluator (design doc 232 §4, §19.2).
//!
//! Core matching logic lives in the leaf crate [`access_rules`]; this module re-exports its
//! types and adapts [`access_rules::Decision`] to [`ExplainResult`].

use std::net::IpAddr;
use std::path::Path;

pub use access_rules::{
    Decision, HostMatcher, LabelPat, ParsedHostRule, ParsedHostTarget, PathGrant, PathGrantLike,
    canonicalize_ip, check_host, check_host_with_ips, check_path, check_path_with_home, check_url,
    is_private_host, is_private_ip, normalize_path_with_home, parse_host_rule, parse_host_target,
    preset_paths, resolve_realpath, validate_host_rule, validate_path_glob,
};

use crate::model::{
    AccessDecision, Environment, ExplainResult, ExplainTarget, Fence, PathAccess, PolicyRules,
    Primitive,
};

fn decision_to_explain(d: Decision) -> ExplainResult {
    ExplainResult {
        decision: if d.allow {
            AccessDecision::Allow
        } else {
            AccessDecision::Deny
        },
        rule: d.rule,
        reason: d.reason,
    }
}

/// Evaluate raw host rule strings against a target and optional resolved IPs (used by both
/// [`explain`] and the guard session proxy for DNS-rebinding protection).
#[must_use]
pub fn explain_host_rules(
    raw_rules: &[&str],
    target_raw: &str,
    resolved_ips: &[IpAddr],
) -> ExplainResult {
    decision_to_explain(access_rules::explain_host_rules(
        raw_rules,
        target_raw,
        resolved_ips,
    ))
}

/// Evaluate one or more environments against `target` (§4, §13.2).
///
/// Multi-environment merge semantics:
/// - Hosts: any `!` deny in any environment beats all allows; allows union.
/// - Paths: allows union (`readwrite` beats `read`); `policy.rules == read_only` on any
///   active environment caps write queries to `Deny`.
#[must_use]
pub fn explain(envs: &[&Environment], target: ExplainTarget) -> ExplainResult {
    explain_with_home(envs, target, None, &[])
}

/// Variant of [`explain`] allowing an explicit home directory (for deterministic tests)
/// and optional resolved IP addresses (for guard proxy DNS-rebinding checks).
///
/// Honors §20.2 `Fence` semantics strictly across `envs` (taking the strictest `fence`):
/// - `Fence::Open`: hosts unrestricted via `access_rules::check_host_fenced_with_ips`; paths
///   allow-default except unlisted credential locations (`access_rules::credential_paths()`).
/// - `Fence::Standard`: public internet allowed, private/LAN/tailnet denied unless listed,
///   metadata always denied; paths same as `Open`.
/// - `Fence::Strict`: allow-list only for both hosts and paths.
#[must_use]
pub fn explain_with_home(
    envs: &[&Environment],
    target: ExplainTarget,
    home: Option<&Path>,
    resolved_ips: &[IpAddr],
) -> ExplainResult {
    let fence = envs
        .iter()
        .map(|e| e.policy.fence)
        .max()
        .unwrap_or(Fence::Open);

    match target {
        ExplainTarget::Host { target } => {
            let rules: Vec<String> = envs
                .iter()
                .flat_map(|e| e.primitives.iter())
                .filter_map(|p| match p {
                    Primitive::Host { rule } => Some(rule.clone()),
                    _ => None,
                })
                .collect();
            if fence == Fence::Strict {
                let rule_refs: Vec<&str> = rules.iter().map(String::as_str).collect();
                explain_host_rules(&rule_refs, &target, resolved_ips)
            } else {
                let parsed = match access_rules::parse_host_target(&target) {
                    Ok(t) => t,
                    Err(e) => {
                        return ExplainResult {
                            decision: AccessDecision::Deny,
                            rule: None,
                            reason: e,
                        };
                    }
                };
                decision_to_explain(access_rules::check_host_fenced_with_ips(
                    fence.to_access_rules(),
                    &rules,
                    &parsed.host,
                    parsed.port,
                    resolved_ips,
                ))
            }
        }
        ExplainTarget::Path { target, write } => {
            let any_read_only = envs.iter().any(|e| e.policy.rules == PolicyRules::ReadOnly);
            if write && any_read_only {
                return ExplainResult {
                    decision: AccessDecision::Deny,
                    rule: None,
                    reason: "environment policy is read_only".to_owned(),
                };
            }
            let mut grants: Vec<PathGrant> = Vec::new();
            for env in envs {
                let aws_cfg = crate::login::extract_aws_config_text(env);
                for g in crate::login::sso_cache_grants(env, &aws_cfg) {
                    grants.push(PathGrant {
                        glob: g.glob,
                        write: g.access == PathAccess::Readwrite,
                    });
                }
                for prim in &env.primitives {
                    match prim {
                        Primitive::Path { glob, access } => grants.push(PathGrant {
                            glob: glob.clone(),
                            write: *access == PathAccess::Readwrite,
                        }),
                        Primitive::Login {
                            grants: lgrants, ..
                        } => {
                            for g in lgrants {
                                grants.push(PathGrant {
                                    glob: g.glob.clone(),
                                    write: g.access == PathAccess::Readwrite,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            if fence == Fence::Strict {
                decision_to_explain(access_rules::check_path_with_home(
                    &grants,
                    Path::new(&target),
                    write,
                    home,
                    any_read_only,
                ))
            } else {
                // Open / Standard: allow everything except unlisted credential paths
                // (never collapsing ~/.ssh/id_* to ~/.ssh or blocking .pub keys).
                let norm_target = access_rules::normalize_path_with_home(&target, home)
                    .unwrap_or_else(|_| target.clone());
                let is_ssh_pub = norm_target.contains("/.ssh/id_") && norm_target.ends_with(".pub");
                let cred_grants: Vec<PathGrant> = access_rules::credential_paths()
                    .into_iter()
                    .map(|glob| PathGrant { glob, write: true })
                    .collect();
                let is_cred = !is_ssh_pub
                    && access_rules::check_path_with_home(
                        &cred_grants,
                        Path::new(&target),
                        false,
                        home,
                        false,
                    )
                    .allow;
                if is_cred
                    && !access_rules::check_path_with_home(
                        &grants,
                        Path::new(&target),
                        write,
                        home,
                        any_read_only,
                    )
                    .allow
                {
                    ExplainResult {
                        decision: AccessDecision::Deny,
                        rule: None,
                        reason: "denied (credential location not kept by environment)".to_owned(),
                    }
                } else {
                    ExplainResult {
                        decision: AccessDecision::Allow,
                        rule: None,
                        reason: format!("allowed by {} fence", fence.as_str()),
                    }
                }
            }
        }
    }
}

/// Evaluate [`explain`] and annotate the result with any active loopback relay port
/// exposed by [`tools::spawn_wrap::SpawnWrap::relays`] (§23.3).
#[must_use]
pub fn explain_with_relays(
    envs: &[&Environment],
    target: ExplainTarget,
    relays: &[tools::spawn_wrap::RelayInfo],
) -> ExplainResult {
    let target_str = match &target {
        ExplainTarget::Host { target } => Some(target.clone()),
        ExplainTarget::Path { .. } => None,
    };
    let mut res = explain(envs, target);
    if res.decision == AccessDecision::Allow
        && let Some(t) = target_str
        && let Some(relay) = relays.iter().find(|r| r.target.eq_ignore_ascii_case(&t))
    {
        res.reason = format!("{} (relay 127.0.0.1:{})", res.reason, relay.local_port);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EnvColor, EnvPolicy, EnvStatus, GuardMode};

    fn env_with_primitives(primitives: Vec<Primitive>, rules: PolicyRules) -> Environment {
        Environment {
            name: "test".to_owned(),
            title: "Test".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Neutral,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives,
            policy: EnvPolicy {
                rules,
                fence: Fence::Strict,
                guard: GuardMode::Sandboxed,
                auto_off: None,
                inherit_to_subagents: false,
                presets: Vec::new(),
                ..Default::default()
            },
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        }
    }

    #[test]
    fn host_negation_always_wins_even_across_envs() {
        let env_a = env_with_primitives(
            vec![Primitive::Host {
                rule: "*.amazonaws.com:443".to_owned(),
            }],
            PolicyRules::Normal,
        );
        let env_b = env_with_primitives(
            vec![Primitive::Host {
                rule: "!sts.gov-east-1.amazonaws.com".to_owned(),
            }],
            PolicyRules::Normal,
        );

        let allowed = explain(
            &[&env_a, &env_b],
            ExplainTarget::Host {
                target: "s3.us-east-1.amazonaws.com:443".to_owned(),
            },
        );
        assert_eq!(allowed.decision, AccessDecision::Allow);
        assert_eq!(allowed.rule.as_deref(), Some("*.amazonaws.com:443"));

        let denied = explain(
            &[&env_a, &env_b],
            ExplainTarget::Host {
                target: "sts.gov-east-1.amazonaws.com:443".to_owned(),
            },
        );
        assert_eq!(denied.decision, AccessDecision::Deny);
        assert_eq!(
            denied.rule.as_deref(),
            Some("!sts.gov-east-1.amazonaws.com")
        );
    }

    #[test]
    fn path_explain_across_envs_with_readonly_cap() {
        let home = Path::new("/Users/alice");
        let env = env_with_primitives(
            vec![
                Primitive::Path {
                    glob: "~/.aws/sso/cache/*".to_owned(),
                    access: PathAccess::Read,
                },
                Primitive::Path {
                    glob: "~/work/acme-infra/**".to_owned(),
                    access: PathAccess::Readwrite,
                },
            ],
            PolicyRules::AskAll,
        );
        let ro_env = env_with_primitives(vec![], PolicyRules::ReadOnly);

        let capped = explain_with_home(
            &[&env, &ro_env],
            ExplainTarget::Path {
                target: "~/work/acme-infra/main.tf".to_owned(),
                write: true,
            },
            Some(home),
            &[],
        );
        assert_eq!(capped.decision, AccessDecision::Deny);
        assert_eq!(capped.reason, "environment policy is read_only");
    }

    #[test]
    fn m8_explain_respects_open_and_standard_fences_even_with_host_and_path_primitives() {
        let home = Path::new("/Users/alice");

        // Open fence with explicit Host and Path primitives must NOT be forced to Strict.
        let mut open_env = env_with_primitives(
            vec![
                Primitive::Host {
                    rule: "*.amazonaws.com:443".to_owned(),
                },
                Primitive::Path {
                    glob: "~/.aws/sso/cache/**".to_owned(),
                    access: PathAccess::Read,
                },
            ],
            PolicyRules::Normal,
        );
        open_env.policy.fence = Fence::Open;

        // Public host outside host rules is STILL allowed under Open fence.
        let open_host = explain_with_home(
            &[&open_env],
            ExplainTarget::Host {
                target: "crates.io:443".to_owned(),
            },
            Some(home),
            &[],
        );
        assert_eq!(open_host.decision, AccessDecision::Allow);

        // Non-credential path outside Path primitives is STILL allowed under Open fence.
        let open_path = explain_with_home(
            &[&open_env],
            ExplainTarget::Path {
                target: "~/projects/app/src/main.rs".to_owned(),
                write: true,
            },
            Some(home),
            &[],
        );
        assert_eq!(open_path.decision, AccessDecision::Allow);

        // Kept credential path is allowed; unkept credential path is denied; ~/.ssh/config is allowed.
        assert_eq!(
            explain_with_home(
                &[&open_env],
                ExplainTarget::Path {
                    target: "~/.aws/sso/cache/abc.json".to_owned(),
                    write: false,
                },
                Some(home),
                &[],
            )
            .decision,
            AccessDecision::Allow
        );
        assert_eq!(
            explain_with_home(
                &[&open_env],
                ExplainTarget::Path {
                    target: "~/.aws/credentials".to_owned(),
                    write: false,
                },
                Some(home),
                &[],
            )
            .decision,
            AccessDecision::Deny
        );
        assert_eq!(
            explain_with_home(
                &[&open_env],
                ExplainTarget::Path {
                    target: "~/.ssh/config".to_owned(),
                    write: false,
                },
                Some(home),
                &[],
            )
            .decision,
            AccessDecision::Allow
        );

        // Standard fence with explicit private CIDR opt-in + Path primitive:
        // public hosts allowed, listed private CIDR allowed, unlisted private/metadata denied,
        // non-credential paths allowed, unkept credentials denied.
        let mut std_env = open_env;
        std_env.policy.fence = Fence::Standard;
        std_env.primitives.push(Primitive::Host {
            rule: "10.40.0.0/16:443".to_owned(),
        });

        assert_eq!(
            explain_with_home(
                &[&std_env],
                ExplainTarget::Host {
                    target: "crates.io:443".to_owned(),
                },
                Some(home),
                &[],
            )
            .decision,
            AccessDecision::Allow
        );
        assert_eq!(
            explain_with_home(
                &[&std_env],
                ExplainTarget::Host {
                    target: "10.40.1.2:443".to_owned(),
                },
                Some(home),
                &[],
            )
            .decision,
            AccessDecision::Allow
        );
        assert_eq!(
            explain_with_home(
                &[&std_env],
                ExplainTarget::Host {
                    target: "169.254.169.254:80".to_owned(),
                },
                Some(home),
                &[],
            )
            .decision,
            AccessDecision::Deny
        );
        assert_eq!(
            explain_with_home(
                &[&std_env],
                ExplainTarget::Path {
                    target: "~/projects/app/Cargo.toml".to_owned(),
                    write: false,
                },
                Some(home),
                &[],
            )
            .decision,
            AccessDecision::Allow
        );
    }
}
