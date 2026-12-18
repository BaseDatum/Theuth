//! Linux `open` and `standard` fence enforcement (design doc 232 §20.3).
//!
//! Linux Landlock cannot express a deny rule underneath an allowed parent directory.
//! For `Fence::Open` and `Fence::Standard` on Linux, `t guard-exec` therefore:
//! 1. Enters an unprivileged user + mount namespace (`unshare(CLONE_NEWUSER | CLONE_NEWNS)`),
//!    maps uid/gid, makes mounts private, and masks each existing `deny_path` with an
//!    empty read-only `tmpfs` (for directories) or a read-only `/dev/null` bind mount
//!    (for files).
//! 2. Applies Landlock network restrictions per fence: unrestricted for `open`;
//!    `ProxyOnly` + relay ports + loopback rules for `standard`.
//! 3. If unprivileged user namespaces are unavailable (e.g. Ubuntu AppArmor
//!    `kernel.apparmor_restrict_unprivileged_userns=1` or container seccomp), falls back
//!    to a strict-style Landlock allow-list of `$HOME` siblings minus `deny_paths` and
//!    emits a `linux-userns-fallback` diagnostic warning (surfaced in Checks).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use access_rules::Fence;
use nono::NetworkMode;
use tools::spawn_wrap::GuardPathGrant;

use crate::compile::{CompiledPolicy, expand_glob_grant, expand_path_vars_and_tilde};
use crate::policy::GuardPolicy;
use crate::seatbelt::{canonicalize_best_effort, is_narrow_carve_back, path_variants};

/// Concrete mount-mask plan computed for Linux `open`/`standard` fences.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinuxMaskPlan {
    /// Existing directories to mask with an empty read-only `tmpfs` (`mode=0000`).
    pub dir_masks: Vec<PathBuf>,
    /// Existing files to mask with a read-only `/dev/null` bind mount.
    pub file_masks: Vec<PathBuf>,
    /// Deny targets that did not exist on disk at spawn time.
    pub skipped_nonexistent: Vec<PathBuf>,
}

fn has_glob_meta(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[') || s.contains('{')
}

/// Resolve concrete canonicalized deny paths and narrow carve-backs from `policy`.
pub fn resolve_deny_and_carve_paths(policy: &GuardPolicy) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let home = policy.effective_home();
    let data_dir = policy.effective_data_dir();
    let policies_dir = policy.effective_policy_dir();

    // 1. Collect deny paths (policy.deny_paths + effective data_dir + guard-policies dir).
    let mut raw_denies = policy.deny_paths.clone();
    let mut forbidden_roots: Vec<PathBuf> = vec![policies_dir.clone()];
    if let Some(d) = &data_dir {
        raw_denies.push(d.clone());
        forbidden_roots.push(d.clone());
    }
    raw_denies.push(policies_dir);

    let mut deny_set = BTreeSet::new();
    let mut deny_globs = Vec::new();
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
            deny_globs.push(expanded_str.clone().into_owned());
            if let Some(parent) = expanded.parent()
                && let Some(file_pat) = expanded.file_name().and_then(|n| n.to_str())
            {
                for p_var in path_variants(parent) {
                    if let Some(full) = p_var.join(file_pat).to_str() {
                        deny_globs.push(full.to_owned());
                    }
                }
            }
            let grant = GuardPathGrant {
                glob: expanded_str.into_owned(),
                write: false,
            };
            if let Ok(matches) = expand_glob_grant(&grant, home.as_deref()) {
                for m in matches {
                    if is_ssh_id_glob && m.extension().and_then(|e| e.to_str()) == Some("pub") {
                        continue;
                    }
                    deny_set.insert(canonicalize_best_effort(&m));
                }
            }
        } else {
            deny_set.insert(canonicalize_best_effort(&expanded));
        }
    }
    let denies: Vec<PathBuf> = deny_set.into_iter().collect();

    // 2. Collect carve-backs: daemon-owned session config_dir, tmp_dir, shell_state_file,
    //    plus ONLY narrow non-credential explicit grants (never broad grants like `~/**`).
    let mut carve_set = BTreeSet::new();
    if !policy.config_dir.as_os_str().is_empty() {
        carve_set.insert(canonicalize_best_effort(&policy.config_dir));
    }
    if let Some(tmp) = &policy.tmp_dir
        && !tmp.as_os_str().is_empty()
    {
        carve_set.insert(canonicalize_best_effort(tmp));
    }
    if let Some(state) = &policy.shell_state_file
        && !state.as_os_str().is_empty()
    {
        carve_set.insert(canonicalize_best_effort(state));
    }
    for grant in &policy.paths {
        if let Ok(matches) = expand_glob_grant(grant, home.as_deref()) {
            for m in matches {
                if is_narrow_carve_back(&m, &denies, &deny_globs, &forbidden_roots, home.as_deref())
                {
                    carve_set.insert(canonicalize_best_effort(&m));
                }
            }
        }
    }
    let carve_backs: Vec<PathBuf> = carve_set.into_iter().collect();

    (denies, carve_backs)
}

/// Compute the mount-mask plan for Linux `open`/`standard` fences.
///
/// If a carve-back (such as an explicit kept `~/.aws/sso/cache` grant or `<data_dir>/...`
/// session config dir) lives strictly inside a denied directory, that directory is expanded
/// down to its non-carved-back sibling entries so the carve-back stays visible while all
/// sibling credentials are masked.
#[must_use]
pub fn build_linux_mask_plan(policy: &GuardPolicy) -> LinuxMaskPlan {
    let (denies, carve_backs) = resolve_deny_and_carve_paths(policy);
    let mut dirs = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut skipped = BTreeSet::new();

    for deny in denies {
        classify_mask_target(&deny, &carve_backs, 0, &mut dirs, &mut files, &mut skipped);
    }

    // Prune any mask that is already strictly inside a masked parent directory.
    let dir_vec: Vec<PathBuf> = dirs.iter().cloned().collect();
    let dir_masks: Vec<PathBuf> = dir_vec
        .iter()
        .filter(|d| {
            !dir_vec
                .iter()
                .any(|other| *other != **d && d.starts_with(other))
        })
        .cloned()
        .collect();
    let file_masks: Vec<PathBuf> = files
        .into_iter()
        .filter(|f| !dir_masks.iter().any(|d| f.starts_with(d)))
        .collect();

    LinuxMaskPlan {
        dir_masks,
        file_masks,
        skipped_nonexistent: skipped.into_iter().collect(),
    }
}

fn classify_mask_target(
    target: &Path,
    carve_backs: &[PathBuf],
    depth: usize,
    dirs: &mut BTreeSet<PathBuf>,
    files: &mut BTreeSet<PathBuf>,
    skipped: &mut BTreeSet<PathBuf>,
) {
    // If a carve-back covers `target` completely (equal or ancestor), do not mask it.
    if carve_backs.iter().any(|c| target.starts_with(c)) {
        return;
    }

    let Ok(meta) = std::fs::metadata(target) else {
        skipped.insert(target.to_path_buf());
        return;
    };

    if meta.is_dir() {
        let has_nested_carve = carve_backs
            .iter()
            .any(|c| c != target && c.starts_with(target));
        if has_nested_carve && depth < 8 {
            if let Ok(entries) = std::fs::read_dir(target) {
                for entry in entries.flatten() {
                    let child = canonicalize_best_effort(&entry.path());
                    classify_mask_target(&child, carve_backs, depth + 1, dirs, files, skipped);
                }
            }
            return;
        }
        dirs.insert(target.to_path_buf());
    } else {
        files.insert(target.to_path_buf());
    }
}

/// Compute `$HOME` siblings minus `deny_paths` (descending only into strict ancestors of
/// a deny path) for the Linux userns-unavailable Landlock allow-list fallback (§20.3).
#[must_use]
pub fn compute_home_siblings_minus_denies(
    home: &Path,
    deny_paths: &[PathBuf],
    carve_backs: &[PathBuf],
) -> Vec<PathBuf> {
    let canon_home = canonicalize_best_effort(home);
    let mut allowed = BTreeSet::new();
    collect_siblings_recursive(&canon_home, deny_paths, carve_backs, 0, &mut allowed);
    for c in carve_backs {
        if c.exists() {
            allowed.insert(c.clone());
        }
    }
    allowed.into_iter().collect()
}

fn collect_siblings_recursive(
    dir: &Path,
    deny_paths: &[PathBuf],
    carve_backs: &[PathBuf],
    depth: usize,
    allowed: &mut BTreeSet<PathBuf>,
) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let child = canonicalize_best_effort(&entry.path());

        // Exact or inside a deny path?
        if deny_paths.iter().any(|d| child.starts_with(d)) {
            // Unless a carve-back lives strictly inside it, skip!
            if child.is_dir() && carve_backs.iter().any(|c| c.starts_with(&child)) {
                collect_siblings_recursive(&child, deny_paths, carve_backs, depth + 1, allowed);
            }
            continue;
        }

        // Strict ancestor of any deny path (e.g. `~/.config` when `~/.config/gcloud` is denied)?
        let is_deny_ancestor = deny_paths
            .iter()
            .any(|d| d != &child && d.starts_with(&child));
        if is_deny_ancestor && child.is_dir() {
            collect_siblings_recursive(&child, deny_paths, carve_backs, depth + 1, allowed);
        } else {
            allowed.insert(child);
        }
    }
}

/// Compile a strict-style Landlock allow-list fallback for Linux `open`/`standard` when
/// unprivileged user namespaces are unavailable (§20.3), recording a clear diagnostic.
pub fn compile_linux_fallback_policy(
    policy: &GuardPolicy,
    reason: &str,
) -> anyhow::Result<CompiledPolicy> {
    let (deny_paths, carve_backs) = resolve_deny_and_carve_paths(policy);
    let mut fallback_policy = policy.clone();
    fallback_policy.fence = Fence::Strict;

    if let Some(home) = policy.effective_home() {
        let siblings = compute_home_siblings_minus_denies(&home, &deny_paths, &carve_backs);
        for sibling in siblings {
            let glob = if sibling.is_dir() {
                format!("{}/**", sibling.display())
            } else {
                sibling.to_string_lossy().into_owned()
            };
            fallback_policy.paths.push(GuardPathGrant {
                glob,
                write: !policy.read_only,
            });
        }
    }

    let mut compiled = crate::compile::compile_policy(&fallback_policy)?;
    // Restore original fence network semantics (open = unrestricted, standard = proxy + relays + loopback).
    if policy.fence == Fence::Open {
        compiled.caps.set_network_mode_mut(NetworkMode::AllowAll);
    }
    compiled.diagnostics.push(format!(
        "linux-userns-fallback: unprivileged mount namespace unavailable ({reason}); \
         using Landlock allow-list of $HOME siblings minus deny_paths"
    ));
    Ok(compiled)
}

/// Compile the post-mount-mask Landlock `CapabilitySet` for Linux `open` and `standard` fences
/// (design doc 232 §20.3 / B9).
///
/// - `Fence::Open` with `!policy.read_only`: returns `Ok(None)` (mount namespace masks all
///   `deny_paths`; writes and network remain unrestricted).
/// - `Fence::Open` with `policy.read_only`: returns `Ok(Some(caps))` enforcing read-only `/`
///   with minimal writable device/session paths and `NetworkMode::AllowAll` (B9).
/// - `Fence::Standard`: returns `Ok(Some(caps))` enforcing `policy.read_only` (when set) plus
///   `ProxyOnly` / `Blocked` network confinement, relay ports, loopback direct allows, and
///   `allow_listen`.
pub fn compile_linux_post_mask_caps(
    policy: &GuardPolicy,
) -> anyhow::Result<Option<nono::CapabilitySet>> {
    if policy.fence == Fence::Open && !policy.read_only {
        return Ok(None);
    }

    let mut caps = nono::CapabilitySet::new();
    let root_mode = if policy.read_only {
        nono::AccessMode::Read
    } else {
        nono::AccessMode::ReadWrite
    };
    caps.add_fs(nono::FsCapability::new_dir(Path::new("/"), root_mode)?);

    // When `read_only` caps `/` to Read, keep minimal runtime device/session paths writable
    // (mirroring macOS Seatbelt's read_only carve-backs).
    if policy.read_only {
        for dev in ["/dev/null", "/dev/zero", "/dev/tty"] {
            let p = Path::new(dev);
            if p.exists()
                && let Ok(cap) = nono::FsCapability::new_file(p, nono::AccessMode::ReadWrite)
            {
                caps.add_fs(cap);
            }
        }
        if policy.is_pty {
            for pty_dev in ["/dev/ptmx", "/dev/pts"] {
                let p = Path::new(pty_dev);
                if let Ok(meta) = std::fs::metadata(p) {
                    let cap_res = if meta.is_dir() {
                        nono::FsCapability::new_dir(p, nono::AccessMode::ReadWrite)
                    } else {
                        nono::FsCapability::new_file(p, nono::AccessMode::ReadWrite)
                    };
                    if let Ok(cap) = cap_res {
                        caps.add_fs(cap);
                    }
                }
            }
        }
        if let Some(tmp_dir) = &policy.tmp_dir
            && tmp_dir.is_dir()
            && let Ok(cap) = nono::FsCapability::new_dir(tmp_dir, nono::AccessMode::ReadWrite)
        {
            caps.add_fs(cap);
        }
        if let Some(state_file) = &policy.shell_state_file
            && state_file.is_file()
            && let Ok(cap) = nono::FsCapability::new_file(state_file, nono::AccessMode::ReadWrite)
        {
            caps.add_fs(cap);
        }
    }

    if policy.fence == Fence::Open {
        caps.set_network_mode_mut(NetworkMode::AllowAll);
        return Ok(Some(caps));
    }

    let mut listen_ports: Vec<u16> = policy
        .allow_listen
        .iter()
        .copied()
        .filter(|&p| p != 0)
        .collect();
    listen_ports.sort_unstable();
    listen_ports.dedup();

    match policy.proxy_port {
        Some(port) => {
            caps.set_network_mode_mut(NetworkMode::ProxyOnly {
                port,
                bind_ports: listen_ports,
            });
        }
        None => {
            caps.set_network_mode_mut(NetworkMode::Blocked);
            #[cfg(target_os = "linux")]
            for port in listen_ports {
                caps.add_tcp_bind_port(port);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let mut connect_ports = BTreeSet::new();
        for &port in &policy.relay_ports {
            if port != 0 && Some(port) != policy.proxy_port && connect_ports.insert(port) {
                caps.add_tcp_connect_port(port);
            }
        }
        for entry in &policy.direct_allows {
            if entry.loopback
                && entry.port != 0
                && Some(entry.port) != policy.proxy_port
                && connect_ports.insert(entry.port)
            {
                caps.add_tcp_connect_port(entry.port);
            }
        }
    }

    Ok(Some(caps))
}

/// Compile a network-only Landlock `CapabilitySet` for Linux `standard` fence after
/// mount-namespace masking has already hidden all `deny_paths`.
#[cfg(target_os = "linux")]
pub fn compile_linux_network_only_caps(
    policy: &GuardPolicy,
) -> anyhow::Result<nono::CapabilitySet> {
    compile_linux_post_mask_caps(policy)?
        .ok_or_else(|| anyhow::anyhow!("expected Landlock caps for {} fence", policy.fence))
}

/// Probe whether unprivileged user+mount namespaces appear permitted on this Linux host
/// (non-mutating sysctl check for diagnostics before spawn).
#[must_use]
pub fn probe_linux_userns_diagnostic() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(val) = std::fs::read_to_string("/proc/sys/kernel/unprivileged_userns_clone")
            && val.trim() == "0"
        {
            return Some(
                "linux-userns-fallback: kernel.unprivileged_userns_clone=0; \
                 open/standard fence will fall back to Landlock allow-list of $HOME siblings minus deny_paths"
                    .to_string(),
            );
        }
        if let Ok(val) =
            std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            && val.trim() == "1"
        {
            return Some(
                "linux-userns-fallback: kernel.apparmor_restrict_unprivileged_userns=1; \
                 open/standard fence may fall back to Landlock allow-list of $HOME siblings minus deny_paths"
                    .to_string(),
            );
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Apply unprivileged user + mount namespace masking on Linux (`t guard-exec` only;
/// must be called while single-threaded before `execvp`).
#[cfg(target_os = "linux")]
pub fn apply_linux_mount_mask(plan: &LinuxMaskPlan) -> Result<(), String> {
    use std::ffi::CString;
    use std::ptr;

    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };

    // SAFETY: `unshare` is called single-threaded in the `t guard-exec` trampoline.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("unshare(CLONE_NEWUSER|CLONE_NEWNS) failed: {err}"));
    }

    // Write setgroups + uid_map + gid_map so we hold CAP_SYS_ADMIN inside the new userns.
    let _ = std::fs::write("/proc/self/setgroups", "deny");
    std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1\n"))
        .map_err(|e| format!("write /proc/self/uid_map failed: {e}"))?;
    std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1\n"))
        .map_err(|e| format!("write /proc/self/gid_map failed: {e}"))?;

    // Isolate mount propagation from host.
    let root_c = CString::new("/").expect("static");
    if unsafe {
        libc::mount(
            ptr::null(),
            root_c.as_ptr(),
            ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            ptr::null(),
        )
    } != 0
    {
        let err = std::io::Error::last_os_error();
        return Err(format!("mount MS_PRIVATE on / failed: {err}"));
    }

    // Mask directories with empty read-only tmpfs (mode=0000).
    let tmpfs_c = CString::new("tmpfs").expect("static");
    let opts_c = CString::new("size=4k,mode=0000").expect("static");
    for dir in &plan.dir_masks {
        let Some(target_str) = dir.to_str() else {
            continue;
        };
        let Ok(target_c) = CString::new(target_str) else {
            continue;
        };
        if unsafe {
            libc::mount(
                tmpfs_c.as_ptr(),
                target_c.as_ptr(),
                tmpfs_c.as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_RDONLY,
                opts_c.as_ptr().cast::<libc::c_void>(),
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "mount empty tmpfs mask over {} failed: {err}",
                dir.display()
            ));
        }
    }

    // Mask files with read-only /dev/null bind mount.
    let dev_null_c = CString::new("/dev/null").expect("static");
    for file in &plan.file_masks {
        let Some(target_str) = file.to_str() else {
            continue;
        };
        let Ok(target_c) = CString::new(target_str) else {
            continue;
        };
        if unsafe {
            libc::mount(
                dev_null_c.as_ptr(),
                target_c.as_ptr(),
                ptr::null(),
                libc::MS_BIND,
                ptr::null(),
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "bind-mount /dev/null mask over {} failed: {err}",
                file.display()
            ));
        }
        // Best-effort remount read-only so writes to the masked credential fail with EROFS.
        let _ = unsafe {
            libc::mount(
                ptr::null(),
                target_c.as_ptr(),
                ptr::null(),
                libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY,
                ptr::null(),
            )
        };
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn mask_plan_separates_dirs_files_and_carves_out_kept_subpaths() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cfg = root.path().join("cfg");
        let cwd = root.path().join("work");
        std::fs::create_dir_all(home.join(".aws/sso/cache")).unwrap();
        std::fs::write(home.join(".aws/credentials"), "SECRET").unwrap();
        std::fs::write(home.join(".aws/sso/cache/tok.json"), "{}").unwrap();
        std::fs::create_dir_all(home.join(".config/gcloud")).unwrap();
        std::fs::create_dir_all(home.join(".config/git")).unwrap();
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::write(home.join("Documents/notes.txt"), "hello").unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let policy = GuardPolicy {
            version: crate::policy::POLICY_VERSION,
            session: runtime::SessionId::new(),
            env_names: vec!["dev".to_string()],
            config_dir: cfg.clone(),
            cwd: cwd.clone(),
            tmp_dir: Some(cfg.join("tmp")),
            shell_state_file: None,
            read_only: false,
            is_pty: false,
            fence: Fence::Open,
            deny_paths: vec![
                PathBuf::from("~/.aws"),
                PathBuf::from("~/.config/gcloud"),
                PathBuf::from("~/.netrc"), // nonexistent
            ],
            relay_ports: Vec::new(),
            paths: vec![GuardPathGrant {
                glob: "~/.aws/sso/cache/**".to_string(),
                write: false,
            }],
            presets: Vec::new(),
            sockets: Vec::new(),
            keychain: false,
            allow_listen: Vec::new(),
            direct_allows: Vec::new(),
            ca_paths: Vec::new(),
            env_vars: BTreeMap::new(),
            proxy_port: None,
            path_env: Some("/usr/bin:/bin".to_string()),
            data_dir: Some(home.join(".theuth")),
            home_dir: Some(home.clone()),
        };

        let plan = build_linux_mask_plan(&policy);
        let canon_home = canonicalize_best_effort(&home);
        // Because ~/.aws/sso/cache is carved back, ~/.aws is expanded: credentials is file-masked,
        // while sso/cache is NOT masked.
        assert!(
            plan.file_masks
                .contains(&canon_home.join(".aws/credentials"))
        );
        assert!(!plan.dir_masks.contains(&canon_home.join(".aws")));
        assert!(!plan.dir_masks.contains(&canon_home.join(".aws/sso/cache")));
        // ~/.config/gcloud is masked as a directory.
        assert!(plan.dir_masks.contains(&canon_home.join(".config/gcloud")));
        // Non-existent ~/.netrc is recorded in skipped_nonexistent.
        assert!(
            plan.skipped_nonexistent
                .contains(&canon_home.join(".netrc"))
        );

        // Fallback siblings calculation allows Documents and .config/git, excludes .config/gcloud and .aws/credentials.
        let (denies, carves) = resolve_deny_and_carve_paths(&policy);
        let siblings = compute_home_siblings_minus_denies(&home, &denies, &carves);
        assert!(siblings.contains(&canon_home.join("Documents")));
        assert!(siblings.contains(&canon_home.join(".config/git")));
        assert!(!siblings.contains(&canon_home.join(".config/gcloud")));
        assert!(!siblings.contains(&canon_home.join(".aws/credentials")));
        assert!(siblings.contains(&canon_home.join(".aws/sso/cache")));
    }

    #[test]
    fn linux_fallback_policy_records_diagnostic_and_grants_home_siblings() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cfg = root.path().join("cfg");
        let cwd = root.path().join("work");
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        std::fs::write(home.join(".aws/credentials"), "SECRET").unwrap();
        std::fs::create_dir_all(cfg.join("tmp")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let policy = GuardPolicy {
            version: crate::policy::POLICY_VERSION,
            session: runtime::SessionId::new(),
            env_names: vec!["dev".to_string()],
            config_dir: cfg.clone(),
            cwd: cwd.clone(),
            tmp_dir: Some(cfg.join("tmp")),
            shell_state_file: None,
            read_only: false,
            is_pty: false,
            fence: Fence::Open,
            deny_paths: vec![PathBuf::from("~/.aws/credentials")],
            relay_ports: Vec::new(),
            paths: Vec::new(),
            presets: Vec::new(),
            sockets: Vec::new(),
            keychain: false,
            allow_listen: Vec::new(),
            direct_allows: Vec::new(),
            ca_paths: Vec::new(),
            env_vars: BTreeMap::new(),
            proxy_port: None,
            path_env: Some("/usr/bin:/bin".to_string()),
            data_dir: Some(home.join(".theuth")),
            home_dir: Some(home.clone()),
        };

        let compiled = compile_linux_fallback_policy(&policy, "EPERM").unwrap();
        assert_eq!(*compiled.caps.network_mode(), NetworkMode::AllowAll);
        assert!(
            compiled
                .diagnostics
                .iter()
                .any(|d| d.contains("linux-userns-fallback")),
            "expected userns fallback diagnostic, got {:?}",
            compiled.diagnostics
        );
        let canon_docs = canonicalize_best_effort(&home.join("Documents"));
        assert!(
            compiled
                .expanded_grants
                .iter()
                .any(|(p, _)| *p == canon_docs),
            "expected ~/Documents in fallback grants"
        );
    }

    #[test]
    fn b9_linux_open_fence_read_only_produces_readonly_landlock_caps() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cfg = root.path().join("cfg");
        let tmp = cfg.join("tmp");
        let cwd = root.path().join("work");
        let state_file = cfg.join("shell-state.json");
        for d in [&home, &cfg, &tmp, &cwd] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&state_file, "{}").unwrap();

        let mut policy = GuardPolicy {
            version: crate::policy::POLICY_VERSION,
            session: runtime::SessionId::new(),
            env_names: vec!["ro-open".to_string()],
            config_dir: cfg.clone(),
            cwd: cwd.clone(),
            tmp_dir: Some(tmp.clone()),
            shell_state_file: Some(state_file.clone()),
            read_only: false,
            is_pty: false,
            fence: Fence::Open,
            deny_paths: vec![PathBuf::from("~/.aws/credentials")],
            relay_ports: Vec::new(),
            paths: Vec::new(),
            presets: Vec::new(),
            sockets: Vec::new(),
            keychain: false,
            allow_listen: Vec::new(),
            direct_allows: Vec::new(),
            ca_paths: Vec::new(),
            env_vars: BTreeMap::new(),
            proxy_port: None,
            path_env: Some("/usr/bin:/bin".to_string()),
            data_dir: Some(home.join(".theuth")),
            home_dir: Some(home.clone()),
        };

        // Open + !read_only needs no post-mask Landlock layer.
        assert!(compile_linux_post_mask_caps(&policy).unwrap().is_none());

        // Open + read_only MUST produce a Landlock CapabilitySet capping `/` to Read while
        // keeping network unrestricted (AllowAll) and tmp_dir/shell_state_file writable (B9).
        policy.read_only = true;
        let caps = compile_linux_post_mask_caps(&policy)
            .unwrap()
            .expect("Open + read_only must enforce Landlock read_only");
        assert_eq!(*caps.network_mode(), NetworkMode::AllowAll);
        assert!(
            caps.fs_capabilities()
                .iter()
                .any(|c| c.resolved == Path::new("/") && c.access == nono::AccessMode::Read),
            "expected `/` capped to AccessMode::Read"
        );
        let canon_tmp = tmp.canonicalize().unwrap();
        let canon_state = state_file.canonicalize().unwrap();
        assert!(
            caps.fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_tmp && c.access == nono::AccessMode::ReadWrite),
            "expected tmp_dir writable in Open + read_only"
        );
        assert!(
            caps.fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_state && c.access == nono::AccessMode::ReadWrite),
            "expected shell_state_file writable in Open + read_only"
        );
    }
}
