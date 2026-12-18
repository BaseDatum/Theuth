//! Direct macOS Seatbelt profile generator and `sandbox_init` FFI for `open` and `standard`
//! fences (design doc 232 §20.3).
//!
//! ## Why this exists alongside `nono`
//! `nono` 0.82's `CapabilitySet` always emits `(deny default)` and cannot express an
//! allow-default filesystem profile with explicit `(deny file-read* ...)` /
//! `(deny file-write* ...)` overrides on credential `deny_paths`.
//!
//! Therefore:
//! - [`access_rules::Fence::Strict`] uses `nono::CapabilitySet` (`(deny default)` allow-list).
//! - [`access_rules::Fence::Open`] and [`access_rules::Fence::Standard`] on macOS generate
//!   an `(allow default)` Seatbelt profile here and apply it directly via macOS's
//!   `sandbox_init(3)` C ABI (the same `libSystem` entry point `nono` itself invokes),
//!   avoiding an extra `sandbox-exec` subprocess hop while staying 100% unit-testable
//!   across all platforms.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use access_rules::Fence;
use tools::spawn_wrap::GuardPathGrant;

use crate::compile::{MACOS_KEYCHAIN_MACH_SERVICES, expand_glob_grant, expand_path_vars_and_tilde};
use crate::policy::GuardPolicy;

/// Escape a filesystem path or regex pattern for placement inside a double-quoted Seatbelt
/// S-expression string.
///
/// Rejects control characters and double quotes (`"`) so path strings can never break out of
/// SBPL string literals, and escapes backslashes (`\` → `\\`).
pub(crate) fn escape_seatbelt_string(s: &str) -> anyhow::Result<String> {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => {
                anyhow::bail!("seatbelt path contains forbidden quote character: {s}");
            }
            c if c.is_control() => {
                anyhow::bail!(
                    "seatbelt path contains control character 0x{:02X}: {s}",
                    c as u32
                );
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Escape literal characters for a Seatbelt POSIX extended regex string (before S-expr escaping).
fn escape_seatbelt_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub use crate::portable::canonicalize_best_effort;

/// Return lexical + best-effort canonical variants of `path` (deduplicated, in stable order).
#[must_use]
pub fn path_variants(path: &Path) -> Vec<PathBuf> {
    let canon = canonicalize_best_effort(path);
    if canon == path {
        vec![path.to_path_buf()]
    } else {
        vec![path.to_path_buf(), canon]
    }
}

fn has_glob_meta(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[') || s.contains('{')
}

/// Convert a simple `*`-only path glob (such as `/Users/alice/.ssh/id_*`) into a Seatbelt
/// regex pattern string (already escaped for S-expression double quotes).
pub(crate) fn glob_to_seatbelt_regex(expanded_glob: &str) -> anyhow::Result<String> {
    let mut raw_re = String::from("^");
    let chars: Vec<char> = expanded_glob.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '*' {
            if i + 1 < chars.len() && chars[i + 1] == '*' {
                raw_re.push_str(".*");
                i += 2;
            } else {
                raw_re.push_str("[^/]+");
                i += 1;
            }
        } else if chars[i] == '?' {
            raw_re.push_str("[^/]");
            i += 1;
        } else {
            let mut buf = [0u8; 4];
            raw_re.push_str(&escape_seatbelt_regex_literal(
                chars[i].encode_utf8(&mut buf),
            ));
            i += 1;
        }
    }
    raw_re.push('$');
    escape_seatbelt_string(&raw_re)
}

/// True if `path` is a broad root (`/`, `/Users`, `/home`, or `$HOME`) that must never be
/// emitted as a post-deny carve-back.
pub(crate) fn is_broad_root_path(path: &Path, home: Option<&Path>) -> bool {
    for variant in path_variants(path) {
        if variant == Path::new("/")
            || variant == Path::new("/Users")
            || variant == Path::new("/home")
        {
            return true;
        }
        if let Some(h) = home {
            for hv in path_variants(h) {
                if variant == hv {
                    return true;
                }
            }
        }
    }
    false
}

/// True if `path` is one of the non-credential AWS cache directories (`~/.aws/sso/cache` or
/// `~/.aws/cli/cache`) that environments legitimately carve back after denying `~/.aws`.
pub(crate) fn is_allowed_cache_dir(path: &Path, home: Option<&Path>) -> bool {
    let Some(h) = home else {
        return false;
    };
    let variants = path_variants(path);
    for rel in [".aws/sso/cache", ".aws/cli/cache"] {
        let cache = h.join(rel);
        for cv in path_variants(&cache) {
            if variants.iter().any(|v| v == &cv) {
                return true;
            }
        }
    }
    false
}

/// True if `path` refers to (or lives inside) a known credential file/directory from
/// [`access_rules::credential_paths()`], excluding the AWS SSO/CLI cache subdirectories
/// (`~/.aws/sso/cache`, `~/.aws/cli/cache`) and SSH `.pub` files.
pub(crate) fn is_known_credential_file(path: &Path, home: Option<&Path>) -> bool {
    let Some(h) = home else {
        return false;
    };
    let p_variants = path_variants(path);
    for cred in access_rules::credential_paths() {
        if cred == "~/.aws/sso/cache" || cred == "~/.aws/cli/cache" {
            continue;
        }
        if cred == "~/.ssh/id_*" {
            let ssh_dir = h.join(".ssh");
            let ssh_variants = path_variants(&ssh_dir);
            for pv in &p_variants {
                if let Some(parent) = pv.parent()
                    && ssh_variants.iter().any(|sv| sv == parent)
                    && let Some(name) = pv.file_name().and_then(|n| n.to_str())
                    && name.starts_with("id_")
                    && pv.extension().and_then(|e| e.to_str()) != Some("pub")
                {
                    return true;
                }
            }
            continue;
        }
        let Some(rel) = cred.strip_prefix("~/") else {
            continue;
        };
        let cred_path = h.join(rel);
        let cred_variants = path_variants(&cred_path);
        for pv in &p_variants {
            if cred_variants
                .iter()
                .any(|cv| pv == cv || pv.starts_with(cv))
            {
                return true;
            }
        }
    }
    false
}

/// True ONLY if `grant_path` is a narrow, explicitly granted, non-credential subpath that may
/// be carved back AFTER Seatbelt/Landlock denies (e.g. `~/.aws/sso/cache/<sha1>.json` or
/// `~/.aws/cli/cache`).
///
/// Rejects broad grants (`~/**`, `~/.aws/**`, `/**`), credential files (`~/.aws/credentials`,
/// `~/.ssh/id_*`, `~/.kube/config`, etc.), `data_dir`, `guard-policies`, and any path that
/// equals or is an ancestor of a non-cache deny target.
pub(crate) fn is_narrow_carve_back(
    grant_path: &Path,
    deny_targets: &[PathBuf],
    deny_globs: &[String],
    forbidden_roots: &[PathBuf],
    home: Option<&Path>,
) -> bool {
    if is_broad_root_path(grant_path, home) {
        return false;
    }

    let g_variants = path_variants(grant_path);

    // Never carve back anything equal to or inside forbidden roots (data_dir, guard-policies,
    // or ~/Library/Keychains when keychain is disabled).
    for forb in forbidden_roots {
        let f_variants = path_variants(forb);
        if g_variants.iter().any(|gv| {
            f_variants
                .iter()
                .any(|fv| gv.starts_with(fv) || fv.starts_with(gv))
        }) {
            return false;
        }
    }

    // Never carve back a known credential file.
    if is_known_credential_file(grant_path, home) {
        return false;
    }

    // Never carve back a path matching a deny glob (such as ~/.ssh/id_* except .pub).
    for glob_pat in deny_globs {
        let is_ssh_id_glob = glob_pat.ends_with("/.ssh/id_*");
        if let Ok(matcher) = globset::GlobBuilder::new(glob_pat)
            .literal_separator(true)
            .build()
            .map(|g| g.compile_matcher())
        {
            for gv in &g_variants {
                if is_ssh_id_glob && gv.extension().and_then(|e| e.to_str()) == Some("pub") {
                    continue;
                }
                if matcher.is_match(gv) {
                    return false;
                }
            }
        }
    }

    let is_cache_dir = is_allowed_cache_dir(grant_path, home);
    let mut inside_any_deny = false;

    for deny in deny_targets {
        let d_variants = path_variants(deny);
        for gv in &g_variants {
            for dv in &d_variants {
                if gv == dv {
                    // Exact match to a deny target is ONLY allowed if it is an explicit
                    // non-credential cache dir (e.g. ~/.aws/cli/cache or ~/.aws/sso/cache).
                    if !is_cache_dir {
                        return false;
                    }
                    inside_any_deny = true;
                } else if dv.starts_with(gv) {
                    // `grant_path` is a strict ancestor of a deny target (e.g. `~` or `~/.aws`)!
                    return false;
                } else if gv.starts_with(dv) {
                    // `grant_path` is strictly inside a denied directory (e.g. `~/.aws/sso/cache/<sha1>.json`).
                    inside_any_deny = true;
                }
            }
        }
    }

    inside_any_deny
}

fn push_path_filter_rule(
    profile: &mut String,
    action: &str,
    op: &str,
    path: &Path,
    force_literal: bool,
    seen: &mut BTreeSet<String>,
) -> anyhow::Result<()> {
    for variant in path_variants(path) {
        let Some(s) = variant.to_str() else {
            continue;
        };
        let escaped = escape_seatbelt_string(s)?;
        let kind = if force_literal || variant.is_file() {
            "literal"
        } else {
            "subpath"
        };
        let rule = format!("({action} {op} ({kind} \"{escaped}\"))");
        if seen.insert(rule.clone()) {
            profile.push_str(&rule);
            profile.push('\n');
        }
    }
    Ok(())
}

/// Generate a macOS Seatbelt S-expression profile for [`Fence::Open`] or [`Fence::Standard`]
/// (design doc 232 §20.3).
///
/// Seatbelt evaluates rules with **last-match wins**:
/// 1. `(version 1)` + `(allow default)`
/// 2. Broad `policy.paths` allows (emitted BEFORE denies so broad grants like `~/**` can
///    never re-open credential/data-dir denies)
/// 3. Explicit `(deny file-read* ...)` and `(deny file-write* ...)` on every `deny_path`,
///    the theuth `data_dir`, and `<runtime>/guard-policies/`
/// 4. Explicit `(deny mach-lookup ...)` on Keychain services + `~/Library/Keychains`
///    when `!policy.keychain`
/// 5. Optional `(deny file-write*)` when `policy.read_only` (re-allowing `/dev/null`,
///    `/dev/tty`, `tmp_dir`, `shell_state_file`)
/// 6. Carve-backs AFTER denies: daemon-owned `config_dir`, `tmp_dir`, `shell_state_file`,
///    plus ONLY narrow explicitly granted non-credential subpaths (e.g.
///    `~/.aws/sso/cache/<sha1>.json`, `~/.aws/cli/cache`)
/// 7. Network rules: unrestricted for `open`; `(deny network*)` + mDNS + explicit sockets +
///    `localhost:<proxy_port>` + `localhost:<relay_port>` + loopback direct allows +
///    `allow_listen` for `standard`
pub fn generate_permissive_seatbelt_profile(policy: &GuardPolicy) -> anyhow::Result<String> {
    if policy.fence == Fence::Strict {
        anyhow::bail!("generate_permissive_seatbelt_profile called for strict fence");
    }

    let home = policy.effective_home();
    let data_dir = policy.effective_data_dir();
    let policies_dir = policy.effective_policy_dir();
    let mut profile = String::with_capacity(4096);
    profile.push_str("(version 1)\n");
    profile.push_str("(allow default)\n");

    // Pre-collect all deny targets & forbidden roots so we can classify grants into
    // broad allows (BEFORE denies) vs narrow non-credential carve-backs (AFTER denies).
    let mut raw_denies: Vec<PathBuf> = policy.deny_paths.clone();
    let mut forbidden_roots: Vec<PathBuf> = vec![policies_dir.clone()];
    if let Some(d) = &data_dir {
        raw_denies.push(d.clone());
        forbidden_roots.push(d.clone());
    }
    raw_denies.push(policies_dir);

    let mut literal_deny_targets: Vec<PathBuf> = Vec::new();
    let mut deny_globs: Vec<String> = Vec::new();
    for raw in &raw_denies {
        let Some(expanded) = expand_path_vars_and_tilde(raw, policy, home.as_deref()) else {
            continue;
        };
        if !expanded.is_absolute() {
            continue;
        }
        let expanded_str = expanded.to_string_lossy();
        if has_glob_meta(&expanded_str) {
            deny_globs.push(expanded_str.into_owned());
            if let Some(parent) = expanded.parent()
                && let Some(file_pat) = expanded.file_name().and_then(|n| n.to_str())
            {
                for p_var in path_variants(parent) {
                    let full_glob = p_var.join(file_pat);
                    if let Some(full_str) = full_glob.to_str()
                        && !deny_globs.iter().any(|g| g == full_str)
                    {
                        deny_globs.push(full_str.to_owned());
                    }
                }
            }
        } else {
            literal_deny_targets.push(expanded);
        }
    }
    if !policy.keychain
        && let Some(h) = &home
    {
        let user_kc = h.join("Library/Keychains");
        literal_deny_targets.push(user_kc.clone());
        forbidden_roots.push(user_kc);
    }

    // Expand `policy.paths` and split into broad allows vs narrow carve-backs.
    let mut broad_grants: Vec<(PathBuf, bool)> = Vec::new();
    let mut narrow_carve_backs: Vec<(PathBuf, bool)> = Vec::new();
    for grant in &policy.paths {
        let grant_paths = match expand_glob_grant(grant, home.as_deref()) {
            Ok(m) if !m.is_empty() => m,
            _ => {
                // Also support a non-existent literal kept path (e.g. ~/.aws/sso/cache/<sha1>.json).
                let raw_path = Path::new(grant.glob.trim());
                if !has_glob_meta(grant.glob.trim())
                    && let Some(exp) = expand_path_vars_and_tilde(raw_path, policy, home.as_deref())
                    && exp.is_absolute()
                {
                    vec![exp]
                } else {
                    Vec::new()
                }
            }
        };
        for p in grant_paths {
            if is_narrow_carve_back(
                &p,
                &literal_deny_targets,
                &deny_globs,
                &forbidden_roots,
                home.as_deref(),
            ) {
                narrow_carve_backs.push((p, grant.write));
            } else {
                broad_grants.push((p, grant.write));
            }
        }
    }

    // 1. Broad explicit allows FIRST (before denies, so denies always win on protected paths).
    let mut pre_allow_seen = BTreeSet::new();
    for (p, write) in &broad_grants {
        push_path_filter_rule(
            &mut profile,
            "allow",
            "file-read*",
            p,
            false,
            &mut pre_allow_seen,
        )?;
        if *write && !policy.read_only {
            push_path_filter_rule(
                &mut profile,
                "allow",
                "file-write*",
                p,
                false,
                &mut pre_allow_seen,
            )?;
        }
    }

    let mut deny_seen = BTreeSet::new();

    // 2. Denies: explicit policy.deny_paths + effective theuth data_dir + guard-policies dir.
    for raw in &raw_denies {
        let Some(expanded) = expand_path_vars_and_tilde(raw, policy, home.as_deref()) else {
            continue;
        };
        if !expanded.is_absolute() {
            continue;
        }
        let expanded_str = expanded.to_string_lossy();
        if has_glob_meta(&expanded_str) {
            let is_ssh_id_glob = expanded_str.ends_with("/.ssh/id_*");

            // Expand existing matches on disk (skipping `.pub` for `~/.ssh/id_*`).
            let grant = GuardPathGrant {
                glob: expanded_str.into_owned(),
                write: false,
            };
            if let Ok(matches) = expand_glob_grant(&grant, home.as_deref()) {
                for m in matches {
                    if is_ssh_id_glob && m.extension().and_then(|e| e.to_str()) == Some("pub") {
                        continue;
                    }
                    push_path_filter_rule(
                        &mut profile,
                        "deny",
                        "file-read*",
                        &m,
                        false,
                        &mut deny_seen,
                    )?;
                    push_path_filter_rule(
                        &mut profile,
                        "deny",
                        "file-write*",
                        &m,
                        false,
                        &mut deny_seen,
                    )?;
                }
            }

            // Also emit regex denies on both lexical and canonical parent prefix so future
            // files matching the glob are covered too.
            if let Some(parent) = expanded.parent()
                && let Some(file_pat) = expanded.file_name().and_then(|n| n.to_str())
            {
                for p_var in path_variants(parent) {
                    let full_glob = p_var.join(file_pat);
                    let Some(full_str) = full_glob.to_str() else {
                        continue;
                    };
                    let re = glob_to_seatbelt_regex(full_str)?;
                    for op in ["file-read*", "file-write*"] {
                        let rule = format!("(deny {op} (regex \"{re}\"))");
                        if deny_seen.insert(rule.clone()) {
                            profile.push_str(&rule);
                            profile.push('\n');
                        }
                    }
                    if is_ssh_id_glob {
                        let pub_glob = format!("{full_str}.pub");
                        let pub_re = glob_to_seatbelt_regex(&pub_glob)?;
                        let allow_pub = format!("(allow file-read* (regex \"{pub_re}\"))");
                        if deny_seen.insert(allow_pub.clone()) {
                            profile.push_str(&allow_pub);
                            profile.push('\n');
                        }
                    }
                }
            }
        } else {
            push_path_filter_rule(
                &mut profile,
                "deny",
                "file-read*",
                &expanded,
                false,
                &mut deny_seen,
            )?;
            push_path_filter_rule(
                &mut profile,
                "deny",
                "file-write*",
                &expanded,
                false,
                &mut deny_seen,
            )?;
        }
    }

    // 3. Deny macOS Keychain Mach services + user Keychains dir when env does not keep keychain.
    if !policy.keychain {
        for svc in MACOS_KEYCHAIN_MACH_SERVICES {
            profile.push_str(&format!("(deny mach-lookup (global-name \"{svc}\"))\n"));
        }
        if let Some(h) = &home {
            let user_kc = h.join("Library/Keychains");
            push_path_filter_rule(
                &mut profile,
                "deny",
                "file-read*",
                &user_kc,
                false,
                &mut deny_seen,
            )?;
            push_path_filter_rule(
                &mut profile,
                "deny",
                "file-write*",
                &user_kc,
                false,
                &mut deny_seen,
            )?;
        }
    }

    // 4. Optional read-only write cap.
    let mut allow_seen = BTreeSet::new();
    if policy.read_only {
        profile.push_str("(deny file-write*)\n");
        for dev in ["/dev/null", "/dev/zero", "/dev/tty", "/dev/ptmx"] {
            push_path_filter_rule(
                &mut profile,
                "allow",
                "file-write*",
                Path::new(dev),
                true,
                &mut allow_seen,
            )?;
        }
    }

    // 5. Carve-backs AFTER denies (last-match wins):
    //    daemon-owned session config_dir (read), tmp_dir (rw), shell_state_file (rw),
    //    and ONLY narrow non-credential explicitly granted subpaths.
    if !policy.config_dir.as_os_str().is_empty() {
        push_path_filter_rule(
            &mut profile,
            "allow",
            "file-read*",
            &policy.config_dir,
            false,
            &mut allow_seen,
        )?;
    }
    if let Some(tmp_dir) = &policy.tmp_dir
        && !tmp_dir.as_os_str().is_empty()
    {
        push_path_filter_rule(
            &mut profile,
            "allow",
            "file-read*",
            tmp_dir,
            false,
            &mut allow_seen,
        )?;
        push_path_filter_rule(
            &mut profile,
            "allow",
            "file-write*",
            tmp_dir,
            false,
            &mut allow_seen,
        )?;
    }
    if let Some(state_file) = &policy.shell_state_file
        && !state_file.as_os_str().is_empty()
    {
        push_path_filter_rule(
            &mut profile,
            "allow",
            "file-read*",
            state_file,
            true,
            &mut allow_seen,
        )?;
        push_path_filter_rule(
            &mut profile,
            "allow",
            "file-write*",
            state_file,
            true,
            &mut allow_seen,
        )?;
    }

    for (p, write) in &narrow_carve_backs {
        push_path_filter_rule(
            &mut profile,
            "allow",
            "file-read*",
            p,
            false,
            &mut allow_seen,
        )?;
        if *write && !policy.read_only {
            push_path_filter_rule(
                &mut profile,
                "allow",
                "file-write*",
                p,
                false,
                &mut allow_seen,
            )?;
        }
    }

    // 5. Network rules per fence:
    //    - Fence::Open: unrestricted (covered by `(allow default)`).
    //    - Fence::Standard: proxy-only + relays + explicit loopback rules + allow_listen.
    if policy.fence == Fence::Standard {
        profile.push_str("(deny network*)\n");
        profile
            .push_str("(allow system-socket (socket-domain AF_UNIX) (socket-type SOCK_STREAM))\n");
        profile
            .push_str("(allow system-socket (socket-domain AF_INET) (socket-type SOCK_STREAM))\n");
        profile
            .push_str("(allow system-socket (socket-domain AF_INET6) (socket-type SOCK_STREAM))\n");
        profile.push_str("(allow network-outbound (path \"/private/var/run/mDNSResponder\"))\n");
        profile.push_str("(allow network-outbound (path \"/var/run/mDNSResponder\"))\n");

        let mut net_seen = BTreeSet::new();

        // Explicit Unix domain socket grants (e.g. $SSH_AUTH_SOCK).
        for raw_sock in &policy.sockets {
            if let Some(exp) = expand_path_vars_and_tilde(raw_sock, policy, home.as_deref())
                && exp.is_absolute()
            {
                for variant in path_variants(&exp) {
                    if let Some(s) = variant.to_str() {
                        let escaped = escape_seatbelt_string(s)?;
                        let rule = format!("(allow network-outbound (path \"{escaped}\"))");
                        if net_seen.insert(rule.clone()) {
                            profile.push_str(&rule);
                            profile.push('\n');
                        }
                    }
                }
            }
        }

        // Session proxy port (localhost:<proxy_port>).
        if let Some(port) = policy.proxy_port
            && port != 0
        {
            let rule = format!("(allow network-outbound (remote tcp \"localhost:{port}\"))");
            if net_seen.insert(rule.clone()) {
                profile.push_str(&rule);
                profile.push('\n');
            }
        }

        // Exact-host relay loopback ports (localhost:<N>).
        for &port in &policy.relay_ports {
            if port == 0 {
                continue;
            }
            let rule = format!("(allow network-outbound (remote tcp \"localhost:{port}\"))");
            if net_seen.insert(rule.clone()) {
                profile.push_str(&rule);
                profile.push('\n');
            }
        }

        // Explicit loopback direct allows (never emit `*:port` in standard fence).
        for entry in &policy.direct_allows {
            if entry.loopback && entry.port != 0 {
                let rule = format!(
                    "(allow network-outbound (remote tcp \"localhost:{}\"))",
                    entry.port
                );
                if net_seen.insert(rule.clone()) {
                    profile.push_str(&rule);
                    profile.push('\n');
                }
            }
        }

        // Loopback bind/inbound for `allow_listen`.
        for &port in &policy.allow_listen {
            if port == 0 {
                continue;
            }
            for rule in [
                format!("(allow network-bind (local tcp \"localhost:{port}\"))"),
                format!("(allow network-inbound (local tcp \"localhost:{port}\"))"),
            ] {
                if net_seen.insert(rule.clone()) {
                    profile.push_str(&rule);
                    profile.push('\n');
                }
            }
        }
    }

    Ok(profile)
}

/// Apply a raw macOS Seatbelt S-expression profile directly via `sandbox_init(3)` (libSystem).
#[cfg(target_os = "macos")]
pub fn apply_raw_seatbelt_profile(profile: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::ffi::{CStr, CString};
    use std::os::raw::c_char;
    use std::ptr;

    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> i32;
        fn sandbox_free_error(errorbuf: *mut c_char);
    }

    let c_profile = CString::new(profile).context("Seatbelt profile contains interior NUL byte")?;
    let mut error_buf: *mut c_char = ptr::null_mut();

    // SAFETY: `sandbox_init` is libSystem's stable macOS Seatbelt entry point (same FFI used by
    // `nono`). `c_profile` is a valid NUL-terminated string, flags=0 selects raw profile mode,
    // and any returned `error_buf` is freed immediately via `sandbox_free_error`.
    let rc = unsafe { sandbox_init(c_profile.as_ptr(), 0, &mut error_buf) };
    if rc != 0 {
        let msg = if !error_buf.is_null() {
            // SAFETY: `error_buf` was populated by `sandbox_init` as a NUL-terminated C string.
            let s = unsafe { CStr::from_ptr(error_buf) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: `error_buf` must be released with `sandbox_free_error`.
            unsafe { sandbox_free_error(error_buf) };
            s
        } else {
            format!("sandbox_init returned error code {rc}")
        };
        anyhow::bail!("macOS Seatbelt sandbox_init failed: {msg}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample_policy(fence: Fence, home: &Path, config_dir: &Path, cwd: &Path) -> GuardPolicy {
        GuardPolicy {
            version: crate::policy::POLICY_VERSION,
            session: runtime::SessionId::new(),
            env_names: vec!["dev".to_string()],
            config_dir: config_dir.to_path_buf(),
            cwd: cwd.to_path_buf(),
            tmp_dir: Some(config_dir.join("tmp")),
            shell_state_file: None,
            read_only: false,
            is_pty: false,
            fence,
            deny_paths: vec![
                PathBuf::from("~/.aws/credentials"),
                PathBuf::from("~/.ssh/id_*"),
            ],
            relay_ports: vec![44111],
            paths: Vec::new(),
            presets: Vec::new(),
            sockets: Vec::new(),
            keychain: false,
            allow_listen: vec![3000],
            direct_allows: Vec::new(),
            ca_paths: Vec::new(),
            env_vars: BTreeMap::new(),
            proxy_port: if fence == Fence::Standard {
                Some(43210)
            } else {
                None
            },
            path_env: Some("/usr/bin:/bin".to_string()),
            data_dir: Some(home.join(".theuth")),
            home_dir: Some(home.to_path_buf()),
        }
    }

    #[test]
    fn open_fence_seatbelt_profile_allows_default_denies_creds_and_keychain_leaves_net_open() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cfg = dir.path().join("cfg");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".aws/credentials"), "SECRET").unwrap();
        std::fs::write(home.join(".ssh/id_ed25519"), "KEY").unwrap();
        std::fs::write(home.join(".ssh/id_ed25519.pub"), "PUB").unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let policy = sample_policy(Fence::Open, &home, &cfg, &cwd);
        let profile = generate_permissive_seatbelt_profile(&policy).unwrap();

        assert!(profile.starts_with("(version 1)\n(allow default)\n"));
        assert!(profile.contains("(deny file-read*"));
        assert!(profile.contains(".aws/credentials"));
        assert!(profile.contains(".ssh/id_ed25519\""));
        assert!(!profile.contains(".ssh/id_ed25519.pub\""));
        assert!(profile.contains("(deny mach-lookup (global-name \"com.apple.SecurityServer\"))"));
        assert!(
            !profile.contains("(deny network*)"),
            "open fence must leave network unrestricted"
        );
    }

    #[test]
    fn standard_fence_seatbelt_profile_enforces_proxy_and_relays_without_star_port() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cfg = dir.path().join("cfg");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let mut policy = sample_policy(Fence::Standard, &home, &cfg, &cwd);
        policy.keychain = true;
        policy.direct_allows = vec![
            crate::policy::DirectAllow {
                target: "10.50.0.0/16".to_string(),
                port: 6379,
                loopback: false,
            },
            crate::policy::DirectAllow {
                target: "localhost".to_string(),
                port: 5432,
                loopback: true,
            },
        ];

        let profile = generate_permissive_seatbelt_profile(&policy).unwrap();

        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(allow network-outbound (remote tcp \"localhost:43210\"))"));
        assert!(profile.contains("(allow network-outbound (remote tcp \"localhost:44111\"))"));
        assert!(profile.contains("(allow network-outbound (remote tcp \"localhost:5432\"))"));
        assert!(profile.contains("(allow network-bind (local tcp \"localhost:3000\"))"));
        assert!(
            !profile.contains("*:6379"),
            "standard fence must never emit port-wide *:port rules"
        );
        assert!(
            !profile.contains("com.apple.SecurityServer"),
            "keychain=true must not deny Keychain Mach services"
        );
    }

    #[test]
    fn b5_broad_grant_before_denies_and_only_narrow_non_credential_carved_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cfg = dir.path().join("cfg");
        let cwd = dir.path().join("work");
        let sso_cache = home.join(".aws/sso/cache");
        let cli_cache = home.join(".aws/cli/cache");
        let sso_tok = sso_cache.join("a1b2c3d4.json");
        let aws_creds = home.join(".aws/credentials");
        let data_dir = home.join(".theuth");
        let vault_file = data_dir.join("vault.bin");
        for d in [&home, &cfg, &cwd, &sso_cache, &cli_cache, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&sso_tok, "{}").unwrap();
        std::fs::write(&aws_creds, "SECRET").unwrap();
        std::fs::write(&vault_file, "VAULT").unwrap();

        let mut policy = sample_policy(Fence::Open, &home, &cfg, &cwd);
        policy.deny_paths = vec![PathBuf::from("~/.aws"), PathBuf::from("~/.aws/credentials")];
        policy.paths = vec![
            GuardPathGrant {
                glob: "~/**".to_string(),
                write: true,
            },
            GuardPathGrant {
                glob: "~/.aws/sso/cache/a1b2c3d4.json".to_string(),
                write: true,
            },
            GuardPathGrant {
                glob: "~/.aws/cli/cache/**".to_string(),
                write: true,
            },
            GuardPathGrant {
                glob: "~/.aws/credentials".to_string(),
                write: false,
            },
            GuardPathGrant {
                glob: "~/.theuth/vault.bin".to_string(),
                write: false,
            },
        ];

        let profile = generate_permissive_seatbelt_profile(&policy).unwrap();

        let home_str = home.to_string_lossy();
        let aws_deny_rule = format!("(deny file-read* (subpath \"{home_str}/.aws\"))");
        let home_allow_rule = format!("(allow file-read* (subpath \"{home_str}\"))");
        let sso_allow_rule =
            format!("(allow file-read* (literal \"{home_str}/.aws/sso/cache/a1b2c3d4.json\"))");
        let cli_allow_rule = format!("(allow file-read* (subpath \"{home_str}/.aws/cli/cache\"))");

        let aws_deny_pos = profile
            .find(&aws_deny_rule)
            .expect("expected deny rule for ~/.aws");
        let home_allow_pos = profile
            .find(&home_allow_rule)
            .expect("expected broad allow for ~");
        let last_home_allow_pos = profile.rfind(&home_allow_rule).unwrap();
        assert!(
            home_allow_pos < aws_deny_pos && last_home_allow_pos < aws_deny_pos,
            "broad ~/** allow MUST appear strictly BEFORE ~/.aws deny:\n{profile}"
        );

        let sso_allow_pos = profile
            .rfind(&sso_allow_rule)
            .expect("expected narrow carve-back for ~/.aws/sso/cache/a1b2c3d4.json");
        let cli_allow_pos = profile
            .rfind(&cli_allow_rule)
            .expect("expected narrow carve-back for ~/.aws/cli/cache");
        assert!(
            sso_allow_pos > aws_deny_pos && cli_allow_pos > aws_deny_pos,
            "narrow non-credential cache carve-backs must appear AFTER ~/.aws deny"
        );

        // Credential file and data_dir file must NEVER be carved back after denies.
        let creds_allow = format!("(allow file-read* (literal \"{home_str}/.aws/credentials\"))");
        let vault_allow = format!("(allow file-read* (literal \"{home_str}/.theuth/vault.bin\"))");
        assert!(
            profile
                .rfind(&creds_allow)
                .is_none_or(|pos| pos < aws_deny_pos),
            "credential file must never be carved back after deny"
        );
        let data_deny_pos = profile
            .find(&format!(
                "(deny file-read* (subpath \"{home_str}/.theuth\"))"
            ))
            .expect("expected deny rule for data_dir");
        assert!(
            profile
                .rfind(&vault_allow)
                .is_none_or(|pos| pos < data_deny_pos),
            "data_dir file must never be carved back after deny"
        );
    }

    #[test]
    fn b5_seatbelt_rejects_control_chars_and_quotes_in_paths() {
        assert!(escape_seatbelt_string("/safe/path/foo").is_ok());
        assert_eq!(
            escape_seatbelt_string(r"/path/with\backslash").unwrap(),
            r"/path/with\\backslash"
        );
        assert!(escape_seatbelt_string("/bad/path\"injected").is_err());
        assert!(escape_seatbelt_string("/bad/path\n(allow default)").is_err());
        assert!(escape_seatbelt_string("/bad/path\0nul").is_err());
        assert!(escape_seatbelt_string("/bad/path\r").is_err());
    }

    #[test]
    fn r6_seatbelt_denies_exact_daemon_policy_dir_not_child_tmpdir() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cfg = dir.path().join("cfg");
        let cwd = dir.path().join("work");
        let daemon_policies = dir
            .path()
            .join("var-folders-daemon")
            .join("theuth")
            .join("guard-policies");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daemon_policies).unwrap();

        let mut policy = sample_policy(Fence::Standard, &home, &cfg, &cwd);
        policy.set_policy_dir(&daemon_policies);

        let profile = generate_permissive_seatbelt_profile(&policy).unwrap();
        let canon = canonicalize_best_effort(&daemon_policies);
        let canon_str = canon.to_string_lossy();
        assert!(
            profile.contains(&format!("(deny file-read* (subpath \"{canon_str}\"))")),
            "seatbelt must deny the exact daemon policy_dir: {profile}"
        );
        assert!(
            profile.contains(&format!("(deny file-write* (subpath \"{canon_str}\"))")),
            "seatbelt must deny writes to the exact daemon policy_dir: {profile}"
        );
    }
}
