//! `t guard-exec --policy <file> -- <cmd...>`: OS-sandbox trampoline (design doc 232 §7).
//!
//! Wired by the integrator in `crates/theuth/src/main.rs` before Tokio/daemon
//! initialization so the sandboxed child starts cleanly without inheriting daemon
//! threads, locks, or handles.

/// Parse `--policy <file> -- <cmd...>`, read and unlink the policy, apply the
/// `nono` OS sandbox (`Sandbox::apply_auto`), and `exec` the target command.
///
/// On Windows, unsupported hosts, or any error before `exec`, prints a clear
/// diagnostic to stderr and returns exit code `126` (`127` if the target command
/// was not found).
pub fn run<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    guard::exec::run(args)
}
