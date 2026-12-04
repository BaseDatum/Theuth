//! Shared AWS INI and Kubernetes YAML config inspection/merging helpers
//! used across `store`, `access`, `materialize`, and `login`.

use std::collections::BTreeSet;

/// Returns `true` if the `file` primitive represents an AWS config or shared credentials file.
#[must_use]
pub(crate) fn is_aws_file(filename: &str, env_var: Option<&str>) -> bool {
    matches!(
        env_var,
        Some("AWS_CONFIG_FILE" | "AWS_SHARED_CREDENTIALS_FILE")
    ) || matches!(
        filename,
        "aws-config" | "aws_config" | "aws-credentials" | "aws_credentials"
    )
}

/// Returns `true` if the `file` primitive represents a kubeconfig file.
#[must_use]
pub(crate) fn is_kube_file(filename: &str, env_var: Option<&str>) -> bool {
    env_var == Some("KUBECONFIG") || filename.contains("kubeconfig")
}

/// Extract all non-empty `[section]` headers from an INI document.
#[must_use]
pub(crate) fn extract_ini_sections(content: &str) -> Vec<String> {
    content
        .lines()
        .filter_map(|line| {
            let t = line.trim();
            t.strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .collect()
}

/// Extract `name` fields from a top-level kubeconfig YAML sequence (`clusters`, `contexts`, `users`).
#[must_use]
pub(crate) fn extract_kube_names(content: &str, section: &str) -> Vec<String> {
    let Ok(val) = serde_yaml::from_str::<serde_yaml::Value>(content) else {
        return Vec::new();
    };
    val.get(section)
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|item| item.get("name").and_then(|n| n.as_str()).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Returns `true` if an AWS config/credentials INI file defines `[<profile>]` or `[profile <profile>]`.
#[must_use]
pub(crate) fn aws_file_has_profile(content: &str, profile: &str) -> bool {
    let want_prefixed = format!("profile {profile}");
    extract_ini_sections(content)
        .into_iter()
        .any(|sec| sec == profile || sec == want_prefixed)
}

/// Extract a single AWS profile stanza (`[<profile>]` or `[profile <profile>]`) from INI text.
#[must_use]
pub(crate) fn extract_aws_profile_stanza(content: &str, profile: &str) -> Option<String> {
    let want_prefixed = format!("profile {profile}");
    let mut collecting = false;
    let mut buf = Vec::new();
    for line in content.lines() {
        let t = line.trim();
        if let Some(sec) = t
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .map(str::trim)
        {
            if collecting {
                break;
            }
            if sec == profile || sec == want_prefixed {
                collecting = true;
                buf.push(line.to_owned());
            }
        } else if collecting {
            buf.push(line.to_owned());
        }
    }
    if buf.is_empty() {
        None
    } else {
        let mut s = buf.join("\n").trim_end().to_owned();
        s.push('\n');
        Some(s)
    }
}

/// Returns `true` if a kubeconfig YAML document defines a context named `context`.
#[must_use]
pub(crate) fn kube_file_has_context(content: &str, context: &str) -> bool {
    extract_kube_names(content, "contexts")
        .into_iter()
        .any(|name| name == context)
}

/// Extract a self-contained single-context kubeconfig YAML snippet (context + referenced cluster/user).
#[must_use]
pub(crate) fn extract_kube_context_snippet(content: &str, context: &str) -> Option<String> {
    let val: serde_yaml::Value = serde_yaml::from_str(content).ok()?;
    let contexts = val.get("contexts")?.as_sequence()?;
    let ctx_entry = contexts
        .iter()
        .find(|item| item.get("name").and_then(|n| n.as_str()) == Some(context))?
        .clone();
    let cluster_name = ctx_entry
        .get("context")
        .and_then(|c| c.get("cluster"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let user_name = ctx_entry
        .get("context")
        .and_then(|c| c.get("user"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    let clusters: Vec<serde_yaml::Value> = cluster_name
        .as_deref()
        .and_then(|cn| {
            val.get("clusters")?.as_sequence().map(|seq| {
                seq.iter()
                    .filter(|item| item.get("name").and_then(|n| n.as_str()) == Some(cn))
                    .cloned()
                    .collect()
            })
        })
        .unwrap_or_default();
    let users: Vec<serde_yaml::Value> = user_name
        .as_deref()
        .and_then(|un| {
            val.get("users")?.as_sequence().map(|seq| {
                seq.iter()
                    .filter(|item| item.get("name").and_then(|n| n.as_str()) == Some(un))
                    .cloned()
                    .collect()
            })
        })
        .unwrap_or_default();

    let mut doc = serde_yaml::Mapping::new();
    doc.insert(
        serde_yaml::Value::String("apiVersion".to_owned()),
        serde_yaml::Value::String("v1".to_owned()),
    );
    doc.insert(
        serde_yaml::Value::String("kind".to_owned()),
        serde_yaml::Value::String("Config".to_owned()),
    );
    doc.insert(
        serde_yaml::Value::String("clusters".to_owned()),
        serde_yaml::Value::Sequence(clusters),
    );
    doc.insert(
        serde_yaml::Value::String("contexts".to_owned()),
        serde_yaml::Value::Sequence(vec![ctx_entry]),
    );
    doc.insert(
        serde_yaml::Value::String("users".to_owned()),
        serde_yaml::Value::Sequence(users),
    );
    serde_yaml::to_string(&serde_yaml::Value::Mapping(doc)).ok()
}

/// Append INI sections from `addition` not already present in `base`.
#[must_use]
pub(crate) fn merge_ini_files(base: &str, addition: &str) -> String {
    let existing_sections: BTreeSet<String> = extract_ini_sections(base).into_iter().collect();
    let mut out = base.trim_end().to_owned();
    let mut current_skip = false;
    let mut added_any = false;
    for line in addition.lines() {
        let t = line.trim();
        if let Some(sec) = t
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .map(str::trim)
        {
            current_skip = existing_sections.contains(sec);
            if !current_skip {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(line);
                added_any = true;
            }
        } else if !current_skip {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
            added_any = true;
        }
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !added_any && !base.is_empty() {
        return base.to_owned();
    }
    out
}

/// Append non-duplicate `clusters`, `contexts`, and `users` from `addition` into `base`.
#[must_use]
pub(crate) fn merge_kubeconfigs_additive(base: &str, addition: &str) -> String {
    let (Ok(mut base_val), Ok(add_val)) = (
        serde_yaml::from_str::<serde_yaml::Value>(base),
        serde_yaml::from_str::<serde_yaml::Value>(addition),
    ) else {
        return base.to_owned();
    };
    let Some(base_map) = base_val.as_mapping_mut() else {
        return base.to_owned();
    };
    for key in ["clusters", "contexts", "users"] {
        let k = serde_yaml::Value::String(key.to_owned());
        let Some(add_seq) = add_val.get(key).and_then(|v| v.as_sequence()) else {
            continue;
        };
        let entry = base_map
            .entry(k)
            .or_insert_with(|| serde_yaml::Value::Sequence(Vec::new()));
        let Some(base_seq) = entry.as_sequence_mut() else {
            continue;
        };
        let existing: BTreeSet<String> = base_seq
            .iter()
            .filter_map(|item| item.get("name").and_then(|n| n.as_str()).map(str::to_owned))
            .collect();
        for item in add_seq {
            if let Some(name) = item.get("name").and_then(|n| n.as_str())
                && !existing.contains(name)
            {
                base_seq.push(item.clone());
            }
        }
    }
    serde_yaml::to_string(&base_val).unwrap_or_else(|_| base.to_owned())
}
