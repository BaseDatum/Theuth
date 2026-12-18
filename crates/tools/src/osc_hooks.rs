//! Spawn-time OSC 133 (`A`/`B`/`C`/`D`) and OSC 7 shell integration hooks
//! (design doc 232 §4.1).
//!
//! Writes binary-owned wrapper scripts under `<data_dir>/terminals/rc/` and
//! injects them strictly at spawn time through environment variables / CLI
//! wrapper arguments (`bash --rcfile`, `zsh ZDOTDIR`, `fish XDG_DATA_DIRS`,
//! `pwsh -Command`).
//!
//! Invariants:
//! - **Never modifies user dotfiles** (`~/.zshrc`, `~/.bashrc`, `~/.bash_profile`,
//!   `~/.config/fish/config.fish`, `$PROFILE`, etc.).
//! - **Preserves** the user's `PS1`/`PROMPT`, rc files, aliases, and `HISTFILE`.
//! - **Idempotent & non-stacking**: guarded by `THEUTH_OSC_INSTALLED=1` so
//!   nested subshells do not double-emit OSC marks.
//! - **Passive capture remains independent**: disabling spawn-time injection
//!   (`terminals.history.shell_integration: false`) still lets `scan_marks`
//!   capture any OSC 133/7 emitted by the user's own prompt/shell.

use std::io;
use std::path::{Path, PathBuf};

/// Environment variable set once OSC 133/7 hooks have been installed in a shell
/// session, preventing duplicate hook registration in nested subshells.
pub const OSC_INSTALLED_ENV: &str = "THEUTH_OSC_INSTALLED";

/// Extra environment variable passed to `bash.rc` when the caller requested a
/// login shell (`-l` / `--login`), since GNU Bash ignores `--rcfile` when
/// `--login` is also passed.
const BASH_LOGIN_ENV: &str = "THEUTH_BASH_LOGIN";

/// Internal env var pointing a non-interactive `bash -c` parent's interactive
/// child shells at our `bash.rc` without re-sourcing user dotfiles.
const BASH_RC_ENV: &str = "THEUTH_OSC_BASH_RC";

/// Saved caller `ZDOTDIR` passed into our `ZDOTDIR` wrapper so user dotfiles
/// see their real `ZDOTDIR`.
const ORIG_ZDOTDIR_ENV: &str = "THEUTH_ORIG_ZDOTDIR";

/// Recognized shell families for spawn-time OSC 133/7 hook injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookShell {
    /// GNU Bash (`bash` / `bash.exe`).
    Bash,
    /// Z shell (`zsh` / `zsh.exe`).
    Zsh,
    /// Fish shell (`fish`).
    Fish,
    /// PowerShell (`pwsh` / `powershell`).
    Pwsh,
}

/// Spawn-time argv and environment overrides returned by [`wrap_shell`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellHookInvocation {
    /// Replacement argv to pass to the shell binary.
    pub args: Vec<String>,
    /// Additional environment variables to set on the spawned process.
    pub extra_env: Vec<(String, String)>,
}

/// Directory holding binary-owned shell integration scripts:
/// `<data_dir>/terminals/rc`.
pub fn rc_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("terminals").join("rc")
}

/// Identify whether `program` is one of the shells supported for spawn-time
/// OSC 133/7 injection (`bash`, `zsh`, `fish`, `pwsh` / `powershell`).
pub fn detect_shell(program: &Path) -> Option<HookShell> {
    let raw = program.to_string_lossy();
    let name = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    match stem {
        "bash" => Some(HookShell::Bash),
        "zsh" => Some(HookShell::Zsh),
        "fish" => Some(HookShell::Fish),
        "pwsh" | "powershell" => Some(HookShell::Pwsh),
        _ => None,
    }
}

/// Write (or refresh) all binary-owned shell integration wrapper scripts under
/// `<data_dir>/terminals/rc/`.
///
/// Idempotent and safe under concurrent terminal spawns (each file is written
/// atomically only when missing or stale). Never touches user dotfiles.
pub fn ensure_rc_files(data_dir: &Path) -> io::Result<PathBuf> {
    let rc = rc_dir(data_dir);
    let zsh_dir = rc.join("zsh");
    let fish_vendor_dir = rc.join("fish").join("fish").join("vendor_conf.d");

    create_private_dir(&rc)?;
    create_private_dir(&zsh_dir)?;
    create_private_dir(&fish_vendor_dir)?;

    write_if_changed(&rc.join("bash.rc"), BASH_RC)?;
    write_if_changed(&zsh_dir.join(".zshenv"), ZSH_ENV)?;
    write_if_changed(&zsh_dir.join(".zprofile"), ZSH_PROFILE)?;
    write_if_changed(&zsh_dir.join(".zshrc"), ZSH_RC)?;
    write_if_changed(&zsh_dir.join(".zlogin"), ZSH_LOGIN)?;
    write_if_changed(&fish_vendor_dir.join("theuth_osc.fish"), FISH_CONF)?;
    write_if_changed(&rc.join("pwsh.ps1"), PWSH_RC)?;

    Ok(rc)
}

/// Compute the wrapped argv and extra environment variables that inject OSC
/// 133/7 hooks for `program` at spawn time without modifying user dotfiles.
///
/// Returns `None` for unsupported shells (e.g. `/bin/sh`, `cmd.exe`, `nu`), in
/// which case callers spawn `(program, base_args)` untouched and passive
/// `scan_marks` capture still applies.
pub fn wrap_shell(
    program: &Path,
    base_args: &[String],
    rc_dir: &Path,
) -> Option<ShellHookInvocation> {
    wrap_shell_with_env(program, base_args, rc_dir, |k| std::env::var(k).ok())
}

/// Testable core of [`wrap_shell`] parameterized over environment lookup.
pub(crate) fn wrap_shell_with_env(
    program: &Path,
    base_args: &[String],
    rc_dir: &Path,
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<ShellHookInvocation> {
    let shell = detect_shell(program)?;
    match shell {
        HookShell::Bash => Some(wrap_bash(base_args, rc_dir)),
        HookShell::Zsh => Some(wrap_zsh(base_args, rc_dir, get_env)),
        HookShell::Fish => Some(wrap_fish(base_args, rc_dir, get_env)),
        HookShell::Pwsh => wrap_pwsh(base_args, rc_dir),
    }
}

fn wrap_bash(base_args: &[String], rc_dir: &Path) -> ShellHookInvocation {
    let bash_rc = rc_dir.join("bash.rc").to_string_lossy().into_owned();
    if has_posix_command_flag(base_args) {
        // Non-interactive `bash -c`/`-lc`: keep argv verbatim so login PATH and
        // command parsing stay untouched. Propagate `PROMPT_COMMAND` so an
        // interactive child bash spawned by the command still gets hooks once.
        let prompt_cmd = r#"if [ -z "${THEUTH_OSC_INSTALLED:-}" ] && [ -r "${THEUTH_OSC_BASH_RC:-}" ]; then THEUTH_OSC_HOOKS_ONLY=1 . "$THEUTH_OSC_BASH_RC"; fi"#;
        return ShellHookInvocation {
            args: base_args.to_vec(),
            extra_env: vec![
                (BASH_RC_ENV.into(), bash_rc),
                ("PROMPT_COMMAND".into(), prompt_cmd.into()),
            ],
        };
    }

    // Interactive bash: `--rcfile` is ignored if `-l`/`--login` is also passed.
    // Strip login flags and signal `bash.rc` via `THEUTH_BASH_LOGIN=1` to
    // source `/etc/profile` + the user's login profile first.
    let mut is_login = false;
    let mut filtered = Vec::with_capacity(base_args.len() + 2);
    let mut end_of_opts = false;
    let mut iter = base_args.iter();
    while let Some(arg) = iter.next() {
        if end_of_opts {
            filtered.push(arg.clone());
            continue;
        }
        if arg == "--" {
            end_of_opts = true;
            filtered.push(arg.clone());
            continue;
        }
        if arg == "--rcfile" || arg == "--init-file" {
            // Respect an explicit caller rcfile by dropping the duplicate pair?
            // No: preserve caller intent if they passed a custom rcfile by keeping
            // ours only when none was explicitly forced; however standard spawns
            // never pass `--rcfile`. Still skip duplicating `--rcfile`.
            let _ = iter.next();
            continue;
        }
        if arg == "-l" || arg == "--login" {
            is_login = true;
            continue;
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 && arg.contains('l') {
            is_login = true;
            let rest: String = arg[1..].chars().filter(|&c| c != 'l').collect();
            if !rest.is_empty() {
                filtered.push(format!("-{rest}"));
            }
            continue;
        }
        filtered.push(arg.clone());
    }

    let mut args = Vec::with_capacity(filtered.len() + 2);
    args.push("--rcfile".into());
    args.push(bash_rc);
    args.extend(filtered);

    let mut extra_env = Vec::new();
    if is_login {
        extra_env.push((BASH_LOGIN_ENV.into(), "1".into()));
    }
    ShellHookInvocation { args, extra_env }
}

fn wrap_zsh(
    base_args: &[String],
    rc_dir: &Path,
    get_env: impl Fn(&str) -> Option<String>,
) -> ShellHookInvocation {
    let zsh_rc_dir = rc_dir.join("zsh").to_string_lossy().into_owned();
    let mut extra_env = vec![("ZDOTDIR".into(), zsh_rc_dir.clone())];
    if let Some(orig) = get_env("ZDOTDIR").filter(|v| !v.is_empty() && v != &zsh_rc_dir) {
        extra_env.push((ORIG_ZDOTDIR_ENV.into(), orig));
    } else if let Some(orig) = get_env(ORIG_ZDOTDIR_ENV).filter(|v| !v.is_empty()) {
        extra_env.push((ORIG_ZDOTDIR_ENV.into(), orig));
    }
    ShellHookInvocation {
        args: base_args.to_vec(),
        extra_env,
    }
}

fn wrap_fish(
    base_args: &[String],
    rc_dir: &Path,
    get_env: impl Fn(&str) -> Option<String>,
) -> ShellHookInvocation {
    let fish_xdg = rc_dir.join("fish").to_string_lossy().into_owned();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let existing = get_env("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let xdg_value = if existing.split(sep).any(|entry| entry == fish_xdg) {
        existing
    } else {
        format!("{fish_xdg}{sep}{existing}")
    };
    ShellHookInvocation {
        args: base_args.to_vec(),
        extra_env: vec![("XDG_DATA_DIRS".into(), xdg_value)],
    }
}

fn wrap_pwsh(base_args: &[String], rc_dir: &Path) -> Option<ShellHookInvocation> {
    let ps1 = rc_dir.join("pwsh.ps1").to_string_lossy().into_owned();
    let dot_source = format!(". {}", pwsh_single_quote(&ps1));

    // If caller passes `-File` / `-EncodedCommand`, do not rewrite argv.
    if base_args.iter().any(|a| {
        let low = a.to_ascii_lowercase();
        matches!(
            low.as_str(),
            "-file" | "-f" | "-encodedcommand" | "-enc" | "-e"
        )
    }) {
        return None;
    }

    // If caller passes `-Command <cmd>`, prepend dot-source before `<cmd>` so
    // any interactive prompt or `-NoExit` session gets hooks while keeping the
    // user's command intact.
    let mut args = base_args.to_vec();
    if let Some(pos) = args.iter().position(|a| {
        let low = a.to_ascii_lowercase();
        matches!(low.as_str(), "-command" | "-c")
    }) {
        if let Some(cmd_slot) = args.get_mut(pos + 1) {
            let orig = std::mem::take(cmd_slot);
            *cmd_slot = format!("{dot_source}; {orig}");
            return Some(ShellHookInvocation {
                args,
                extra_env: Vec::new(),
            });
        }
        return None;
    }

    // Interactive login PowerShell (e.g. `["-NoLogo"]` or `[]`): add
    // `-NoExit -Command ". '<rc>/pwsh.ps1'"`.
    if !args.iter().any(|a| a.eq_ignore_ascii_case("-noexit")) {
        args.push("-NoExit".into());
    }
    args.push("-Command".into());
    args.push(dot_source);

    Some(ShellHookInvocation {
        args,
        extra_env: Vec::new(),
    })
}

/// Detect whether `base_args` contains a POSIX shell `-c` command flag (e.g.
/// `-c`, `-lc`, `-ic`, `-ilc`) before `--`.
fn has_posix_command_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "-c" {
            return true;
        }
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 && arg[1..].contains('c')
        {
            return true;
        }
    }
    false
}

/// PowerShell single-quoted literal.
fn pwsh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Atomically write `content` to `path` if missing or different, with `0600`
/// permissions on Unix. Safe under concurrent spawns.
fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    if let Ok(existing) = std::fs::read_to_string(path)
        && existing == content
    {
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("rc");
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Bash spawn-time wrapper (`<data_dir>/terminals/rc/bash.rc`).
///
/// Sources the user's real startup files first (login or interactive),
/// preserves `PS1`, `PROMPT_COMMAND`, aliases, and `HISTFILE`, and appends
/// OSC 133 A/B/C/D + OSC 7 emitters guarded by `THEUTH_OSC_INSTALLED`.
/// Compatible with both macOS Bash 3.2 (`DEBUG` trap fallback) and Bash >= 4.4 (`PS0`).
const BASH_RC: &str = r#"# theuth terminal-history shell integration (binary-owned; never edits user dotfiles)
if [ "${THEUTH_OSC_HOOKS_ONLY:-0}" = "1" ]; then
  unset THEUTH_OSC_HOOKS_ONLY
else
  if [ "${THEUTH_BASH_LOGIN:-0}" = "1" ]; then
    unset THEUTH_BASH_LOGIN
    [ -r /etc/profile ] && . /etc/profile
    if [ -r "$HOME/.bash_profile" ]; then
      . "$HOME/.bash_profile"
    elif [ -r "$HOME/.bash_login" ]; then
      . "$HOME/.bash_login"
    elif [ -r "$HOME/.profile" ]; then
      . "$HOME/.profile"
    fi
  else
    [ -r /etc/bash.bashrc ] && . /etc/bash.bashrc
    [ -r "$HOME/.bashrc" ] && . "$HOME/.bashrc"
  fi
fi

if [[ $- == *i* ]] && [ -z "${THEUTH_OSC_INSTALLED:-}" ]; then
  export THEUTH_OSC_INSTALLED=1
  __theuth_osc_cmd_running=0
  __theuth_osc_at_prompt=0
  __theuth_osc_has_prompted=0

  __theuth_osc_precmd() {
    local __exit=$?
    if [ "${__theuth_osc_cmd_running:-0}" = "1" ] || { [ "${__theuth_osc_use_ps0:-0}" = "1" ] && [ "${__theuth_osc_has_prompted:-0}" = "1" ]; }; then
      printf '\033]133;D;%s\007' "$__exit"
      __theuth_osc_cmd_running=0
    fi
    __theuth_osc_has_prompted=1
    local __p="$PWD"
    __p="${__p//\%/%25}"
    __p="${__p// /%20}"
    __p="${__p//\#/%23}"
    __p="${__p//\?/%3F}"
    local __h="${HOSTNAME:-localhost}"
    printf '\033]7;file://%s%s\007\033]133;A\007' "$__h" "$__p"
    case "${PS1:-}" in
      *'133;B'*) ;;
      *) PS1="${PS1:-}\[\033]133;B\007\]" ;;
    esac
  }

  __theuth_osc_prompt_ready() {
    __theuth_osc_at_prompt=1
  }

  if (( ${BASH_VERSINFO[0]:-0} > 4 || (${BASH_VERSINFO[0]:-0} == 4 && ${BASH_VERSINFO[1]:-0} >= 4) )); then
    __theuth_osc_use_ps0=1
    case "${PS0:-}" in
      *'133;C'*) ;;
      *) PS0="${PS0:-}"$'\033]133;C\007' ;;
    esac
  else
    __theuth_osc_use_ps0=0
    __theuth_osc_preexec() {
      [ "${__theuth_osc_at_prompt:-0}" = "1" ] || return
      case "${BASH_COMMAND:-}" in
        __theuth_osc_precmd*|__theuth_osc_prompt_ready*) return ;;
      esac
      __theuth_osc_at_prompt=0
      __theuth_osc_cmd_running=1
      printf '\033]133;C\007'
    }
    trap '__theuth_osc_preexec' DEBUG
  fi

  if declare -p PROMPT_COMMAND 2>/dev/null | grep -q 'declare -a'; then
    PROMPT_COMMAND=(__theuth_osc_precmd "${PROMPT_COMMAND[@]}")
    if [ "${__theuth_osc_use_ps0:-0}" = "0" ]; then
      PROMPT_COMMAND+=(__theuth_osc_prompt_ready)
    fi
  else
    if [ -n "${PROMPT_COMMAND:-}" ]; then
      case "$PROMPT_COMMAND" in
        *THEUTH_OSC_BASH_RC*)
          if [ "${__theuth_osc_use_ps0:-0}" = "0" ]; then
            PROMPT_COMMAND="__theuth_osc_precmd; __theuth_osc_prompt_ready"
          else
            PROMPT_COMMAND="__theuth_osc_precmd"
          fi
          ;;
        *)
          if [ "${__theuth_osc_use_ps0:-0}" = "0" ]; then
            PROMPT_COMMAND="__theuth_osc_precmd; ${PROMPT_COMMAND%;}; __theuth_osc_prompt_ready"
          else
            PROMPT_COMMAND="__theuth_osc_precmd; ${PROMPT_COMMAND%;}"
          fi
          ;;
      esac
    else
      if [ "${__theuth_osc_use_ps0:-0}" = "0" ]; then
        PROMPT_COMMAND="__theuth_osc_precmd; __theuth_osc_prompt_ready"
      else
        PROMPT_COMMAND="__theuth_osc_precmd"
      fi
    fi
  fi
fi
"#;

/// Zsh `.zshenv`: saves our wrapper `ZDOTDIR`, restores the user's original
/// `ZDOTDIR`, sources the user's real `.zshenv`, and records where the user's
/// real `ZDOTDIR` points before chaining to our `.zprofile`/`.zshrc`.
const ZSH_ENV: &str = r#"# theuth terminal-history shell integration (binary-owned; never edits user dotfiles)
__theuth_rc_zd="$ZDOTDIR"
if [ -n "${THEUTH_ORIG_ZDOTDIR+x}" ]; then
  ZDOTDIR="$THEUTH_ORIG_ZDOTDIR"
  __theuth_had_zd=1
else
  unset ZDOTDIR
  __theuth_had_zd=0
fi
if [ -r "${ZDOTDIR:-$HOME}/.zshenv" ]; then
  . "${ZDOTDIR:-$HOME}/.zshenv"
fi
if [ -n "${ZDOTDIR+x}" ]; then
  __theuth_user_zd="$ZDOTDIR"
  __theuth_had_zd=1
else
  __theuth_user_zd="$HOME"
fi
ZDOTDIR="$__theuth_rc_zd"
"#;

/// Zsh `.zprofile`: sources the user's real `.zprofile` with their real `ZDOTDIR`.
const ZSH_PROFILE: &str = r#"# theuth terminal-history shell integration (binary-owned)
if [ "${__theuth_had_zd:-0}" = "1" ]; then
  ZDOTDIR="$__theuth_user_zd"
else
  unset ZDOTDIR
fi
if [ -r "${__theuth_user_zd:-$HOME}/.zprofile" ]; then
  . "${__theuth_user_zd:-$HOME}/.zprofile"
fi
if [ -n "${__theuth_rc_zd:-}" ]; then
  ZDOTDIR="$__theuth_rc_zd"
fi
"#;

/// Zsh `.zshrc`: restores the user's real `ZDOTDIR`, sources their real
/// `.zshrc`, preserves `PROMPT`/`RPROMPT`/`HISTFILE`, and installs OSC 133/7
/// hooks guarded by `THEUTH_OSC_INSTALLED`.
const ZSH_RC: &str = r#"# theuth terminal-history shell integration (binary-owned)
if [ "${__theuth_had_zd:-0}" = "1" ]; then
  ZDOTDIR="$__theuth_user_zd"
else
  unset ZDOTDIR
fi
if [ -r "${__theuth_user_zd:-$HOME}/.zshrc" ]; then
  . "${__theuth_user_zd:-$HOME}/.zshrc"
fi
if [[ -o interactive ]] && [ -z "${THEUTH_OSC_INSTALLED:-}" ]; then
  export THEUTH_OSC_INSTALLED=1
  __theuth_osc_cmd_running=0

  __theuth_osc_precmd() {
    local __exit=$?
    if [ "${__theuth_osc_cmd_running:-0}" = "1" ]; then
      printf '\033]133;D;%s\007' "$__exit"
      __theuth_osc_cmd_running=0
    fi
    local __p="$PWD"
    __p="${__p//\%/%25}"
    __p="${__p// /%20}"
    __p="${__p//\#/%23}"
    __p="${__p//\?/%3F}"
    printf '\033]7;file://%s%s\007\033]133;A\007' "${HOST:-localhost}" "$__p"
    if [[ "${PROMPT:-}" != *$'\033]133;B'* ]]; then
      PROMPT="${PROMPT:-}%{"$'\033]133;B\007'"%}"
    fi
  }

  __theuth_osc_preexec() {
    __theuth_osc_cmd_running=1
    printf '\033]133;C\007'
  }

  precmd_functions=(__theuth_osc_precmd ${precmd_functions[@]})
  preexec_functions+=(__theuth_osc_preexec)
fi
unset __theuth_rc_zd __theuth_user_zd __theuth_had_zd THEUTH_ORIG_ZDOTDIR
"#;

/// Zsh `.zlogin`: fallback restoration for non-interactive login shells so
/// `$ZDOTDIR` is restored and user's `.zlogin` still runs.
const ZSH_LOGIN: &str = r#"# theuth terminal-history shell integration (binary-owned)
if [ "${__theuth_had_zd:-0}" = "1" ]; then
  ZDOTDIR="$__theuth_user_zd"
else
  unset ZDOTDIR
fi
if [ -r "${__theuth_user_zd:-$HOME}/.zlogin" ]; then
  . "${__theuth_user_zd:-$HOME}/.zlogin"
fi
unset __theuth_rc_zd __theuth_user_zd __theuth_had_zd THEUTH_ORIG_ZDOTDIR
"#;

/// Fish vendor conf (`<data_dir>/terminals/rc/fish/fish/vendor_conf.d/theuth_osc.fish`).
///
/// Loaded automatically when `<rc>/fish` is prepended to `XDG_DATA_DIRS`.
/// Preserves user `config.fish` and `fish_prompt` by wrapping `fish_prompt`
/// lazily on the first `fish_prompt` event (after `config.fish` has loaded).
const FISH_CONF: &str = r#"# theuth terminal-history shell integration (binary-owned; never edits user dotfiles)
if status is-interactive; and not set -q THEUTH_OSC_INSTALLED
  set -gx THEUTH_OSC_INSTALLED 1
  set -g __theuth_osc_wrapped_prompt 0

  function __theuth_osc_prompt --on-event fish_prompt
    set -l __p (string replace -a '%' '%25' -- "$PWD")
    set __p (string replace -a ' ' '%20' -- "$__p")
    set __p (string replace -a '#' '%23' -- "$__p")
    set __p (string replace -a '?' '%3F' -- "$__p")
    printf '\033]7;file://%s%s\007\033]133;A\007' "$hostname" "$__p"
    if test "$__theuth_osc_wrapped_prompt" -eq 0; and functions -q fish_prompt
      set -g __theuth_osc_wrapped_prompt 1
      functions -c fish_prompt __theuth_orig_fish_prompt
      function fish_prompt
        __theuth_orig_fish_prompt
        printf '\033]133;B\007'
      end
    end
  end

  function __theuth_osc_preexec --on-event fish_preexec
    printf '\033]133;C\007'
  end

  function __theuth_osc_postexec --on-event fish_postexec
    set -l __exit $status
    printf '\033]133;D;%s\007' "$__exit"
  end
end
"#;

/// PowerShell wrapper (`<data_dir>/terminals/rc/pwsh.ps1`).
///
/// Preserves `$PROFILE` and existing `prompt`, wraps `prompt` to emit
/// OSC 133 `D`/`A`/`B` and OSC 7, and hooks `PSReadLine` Enter for `C`.
/// Uses `[char]0x1b` / `[char]0x07` so both Windows PowerShell 5.1 and `pwsh` 7+ work.
const PWSH_RC: &str = r#"# theuth terminal-history shell integration (binary-owned; never edits user dotfiles)
if (-not $env:THEUTH_OSC_INSTALLED) {
  $env:THEUTH_OSC_INSTALLED = '1'
  $script:__theuthOscHasPrompted = $false
  $script:__theuthOrigPrompt = $function:prompt

  function global:prompt {
    $__ok = $?
    $__code = if ($__ok) { 0 } elseif ($null -ne $global:LASTEXITCODE) { $global:LASTEXITCODE } else { 1 }
    $__esc = [char]0x1b
    $__bel = [char]0x07
    $__prefix = ''
    if ($script:__theuthOscHasPrompted) {
      $__prefix += "$__esc]133;D;$__code$__bel"
    }
    $script:__theuthOscHasPrompted = $true
    $__path = ($PWD.ProviderPath -replace '\\', '/')
    if (-not $__path.StartsWith('/')) { $__path = '/' + $__path }
    $__path = [System.Uri]::EscapeUriString($__path)
    $__prefix += "$__esc]7;file://localhost$__path$__bel$__esc]133;A$__bel"
    $__body = if ($null -ne $script:__theuthOrigPrompt) { & $script:__theuthOrigPrompt } else { "PS $($executionContext.SessionState.Path.CurrentLocation)$('>' * ($nestedPromptLevel + 1)) " }
    return "$__prefix$__body$__esc]133;B$__bel"
  }

  if (Get-Module -Name PSReadLine -ErrorAction SilentlyContinue) {
    Set-PSReadLineKeyHandler -Key Enter -ScriptBlock {
      $__esc = [char]0x1b
      $__bel = [char]0x07
      [Console]::Write("$__esc]133;C$__bel")
      [Microsoft.PowerShell.PSConsoleReadLine]::AcceptLine()
    }
  }
}
"#;

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;

    #[test]
    fn osc_detect_shell_matches_supported_shells_only() {
        assert_eq!(detect_shell(Path::new("/bin/bash")), Some(HookShell::Bash));
        assert_eq!(
            detect_shell(Path::new("/opt/homebrew/bin/zsh")),
            Some(HookShell::Zsh)
        );
        assert_eq!(
            detect_shell(Path::new("/usr/local/bin/fish")),
            Some(HookShell::Fish)
        );
        assert_eq!(
            detect_shell(Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe")),
            Some(HookShell::Pwsh)
        );
        assert_eq!(
            detect_shell(Path::new(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
            )),
            Some(HookShell::Pwsh)
        );
        assert_eq!(detect_shell(Path::new("/bin/sh")), None);
        assert_eq!(detect_shell(Path::new("cmd.exe")), None);
        assert_eq!(detect_shell(Path::new("/usr/bin/nu")), None);
    }

    #[test]
    fn osc_ensure_rc_files_creates_all_wrappers_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let rc = ensure_rc_files(dir.path()).unwrap();
        assert_eq!(rc, dir.path().join("terminals").join("rc"));

        for rel in [
            "bash.rc",
            "zsh/.zshenv",
            "zsh/.zprofile",
            "zsh/.zshrc",
            "zsh/.zlogin",
            "fish/fish/vendor_conf.d/theuth_osc.fish",
            "pwsh.ps1",
        ] {
            let p = rc.join(rel);
            assert!(p.is_file(), "expected wrapper file {}", p.display());
            let body = std::fs::read_to_string(&p).unwrap();
            assert!(!body.is_empty());
        }

        // Second call is idempotent and leaves no stray temp files.
        let rc2 = ensure_rc_files(dir.path()).unwrap();
        assert_eq!(rc, rc2);
        let tmp_count = std::fs::read_dir(&rc)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(tmp_count, 0);
    }

    #[test]
    fn osc_wrap_bash_login_and_noninteractive() {
        let rc = Path::new("/tmp/theuth-data/terminals/rc");

        // Interactive login shell (`-l`): switches to `--rcfile` + `THEUTH_BASH_LOGIN=1`.
        let inv = wrap_shell_with_env(Path::new("/bin/bash"), &["-l".into()], rc, |_| None)
            .expect("bash wrapped");
        assert_eq!(
            inv.args,
            vec!["--rcfile", "/tmp/theuth-data/terminals/rc/bash.rc"]
        );
        assert_eq!(
            inv.extra_env,
            vec![("THEUTH_BASH_LOGIN".into(), "1".into())]
        );

        // Combined `-li` strips `l` and preserves `-i`.
        let inv2 = wrap_shell_with_env(Path::new("/bin/bash"), &["-li".into()], rc, |_| None)
            .expect("bash -li wrapped");
        assert_eq!(
            inv2.args,
            vec!["--rcfile", "/tmp/theuth-data/terminals/rc/bash.rc", "-i"]
        );
        assert_eq!(
            inv2.extra_env,
            vec![("THEUTH_BASH_LOGIN".into(), "1".into())]
        );

        // Non-interactive `bash -lc "cargo test"` keeps argv verbatim and propagates env.
        let inv3 = wrap_shell_with_env(
            Path::new("/bin/bash"),
            &["-lc".into(), "cargo test".into()],
            rc,
            |_| None,
        )
        .expect("bash -lc wrapped");
        assert_eq!(inv3.args, vec!["-lc", "cargo test"]);
        assert!(
            inv3.extra_env
                .iter()
                .any(|(k, v)| k == "THEUTH_OSC_BASH_RC" && v.ends_with("bash.rc"))
        );
        assert!(inv3.extra_env.iter().any(|(k, _)| k == "PROMPT_COMMAND"));
    }

    #[test]
    fn osc_wrap_zsh_preserves_orig_zdotdir() {
        let rc = Path::new("/tmp/theuth-data/terminals/rc");

        let inv = wrap_shell_with_env(Path::new("/bin/zsh"), &["-l".into()], rc, |k| {
            (k == "ZDOTDIR").then(|| "/Users/alice/.config/zsh".into())
        })
        .expect("zsh wrapped");
        assert_eq!(inv.args, vec!["-l"]);
        assert_eq!(
            inv.extra_env,
            vec![
                ("ZDOTDIR".into(), "/tmp/theuth-data/terminals/rc/zsh".into()),
                (
                    "THEUTH_ORIG_ZDOTDIR".into(),
                    "/Users/alice/.config/zsh".into()
                ),
            ]
        );
    }

    #[test]
    fn osc_wrap_fish_prepends_xdg_data_dirs_without_clobbering() {
        let rc = Path::new("/tmp/theuth-data/terminals/rc");

        let inv = wrap_shell_with_env(
            Path::new("/opt/homebrew/bin/fish"),
            &["-l".into()],
            rc,
            |k| (k == "XDG_DATA_DIRS").then(|| "/opt/custom/share:/usr/share".into()),
        )
        .expect("fish wrapped");
        assert_eq!(inv.args, vec!["-l"]);
        assert_eq!(inv.extra_env.len(), 1);
        assert_eq!(inv.extra_env[0].0, "XDG_DATA_DIRS");
        assert!(
            inv.extra_env[0]
                .1
                .starts_with("/tmp/theuth-data/terminals/rc/fish")
        );
        assert!(inv.extra_env[0].1.ends_with("/opt/custom/share:/usr/share"));
    }

    #[test]
    fn osc_wrap_pwsh_interactive_and_command() {
        let rc = Path::new("/tmp/theuth/rc");
        let inv = wrap_shell_with_env(
            Path::new(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            &["-NoLogo".into()],
            rc,
            |_| None,
        )
        .expect("pwsh wrapped");
        assert_eq!(inv.args[0], "-NoLogo");
        assert_eq!(inv.args[1], "-NoExit");
        assert_eq!(inv.args[2], "-Command");
        assert!(inv.args[3].contains("pwsh.ps1"));

        let inv_cmd = wrap_shell_with_env(
            Path::new("pwsh.exe"),
            &["-NoLogo".into(), "-Command".into(), "Get-Date".into()],
            rc,
            |_| None,
        )
        .expect("pwsh -Command wrapped");
        assert_eq!(inv_cmd.args[0], "-NoLogo");
        assert_eq!(inv_cmd.args[1], "-Command");
        assert!(inv_cmd.args[2].contains("pwsh.ps1"));
        assert!(inv_cmd.args[2].ends_with("; Get-Date"));

        // `-File` is never rewritten.
        assert!(
            wrap_shell_with_env(
                Path::new("pwsh.exe"),
                &["-File".into(), "script.ps1".into()],
                rc,
                |_| None,
            )
            .is_none()
        );
    }

    #[test]
    fn osc_scripts_preserve_user_prompt_history_and_guard_installed() {
        for (name, script) in [
            ("bash", BASH_RC),
            ("zsh", ZSH_RC),
            ("fish", FISH_CONF),
            ("pwsh", PWSH_RC),
        ] {
            assert!(
                script.contains(OSC_INSTALLED_ENV),
                "{name} must check/set {OSC_INSTALLED_ENV}"
            );
            assert!(
                !script.contains("unset HISTFILE"),
                "{name} must NOT unset HISTFILE"
            );
            assert!(
                !script.contains("PS1= ") && !script.contains("PROMPT= "),
                "{name} must NOT wipe user prompt"
            );
            assert!(script.contains("133;A"), "{name} missing OSC 133;A");
            assert!(script.contains("133;B"), "{name} missing OSC 133;B");
            assert!(script.contains("133;C"), "{name} missing OSC 133;C");
            assert!(script.contains("133;D;"), "{name} missing OSC 133;D;");
            assert!(script.contains("7;file://"), "{name} missing OSC 7");
        }
    }

    /// Real shell execution test on Unix: verifies zsh sources the user's real
    /// `.zshrc` WITHOUT modifying it, preserves custom `PROMPT`/`HISTFILE`,
    /// emits OSC 133 A/B/C/D + OSC 7, and respects `THEUTH_OSC_INSTALLED=1`.
    #[cfg(unix)]
    #[test]
    fn osc_zsh_sources_user_dotfiles_untouched_and_respects_guard() {
        let zsh = Path::new("/bin/zsh");
        if !zsh.is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&fake_home).unwrap();
        let user_zshrc = fake_home.join(".zshrc");
        let original_zshrc = "export USER_ZSHRC_LOADED=yes\nexport HISTFILE=\"$HOME/.my_zsh_hist\"\nPROMPT='MYPROMPT> '\n";
        std::fs::write(&user_zshrc, original_zshrc).unwrap();

        let rc = ensure_rc_files(dir.path()).unwrap();
        let inv = wrap_shell_with_env(zsh, &["-i".into()], &rc, |_| None).unwrap();

        let mut cmd = std::process::Command::new(zsh);
        cmd.args(&inv.args)
            .args([
                "-c",
                "__theuth_osc_precmd; __theuth_osc_precmd; printf 'LOADED=%s HIST=%s GUARD=%s PROMPT_RAW=%s\\n' \"$USER_ZSHRC_LOADED\" \"$HISTFILE\" \"$THEUTH_OSC_INSTALLED\" \"$PROMPT\"; __theuth_osc_preexec; false; __theuth_osc_precmd",
            ])
            .env_clear()
            .env("HOME", &fake_home)
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .stdin(std::process::Stdio::null());
        for (k, v) in &inv.extra_env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run zsh");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(combined.contains("LOADED=yes"), "output: {combined}");
        assert!(
            combined.contains(&format!("HIST={}/.my_zsh_hist", fake_home.display())),
            "output: {combined}"
        );
        assert!(combined.contains("GUARD=1"), "output: {combined}");
        assert!(
            combined.contains("PROMPT_RAW=MYPROMPT> "),
            "output: {combined}"
        );
        assert_eq!(
            combined.matches("133;B").count(),
            1,
            "PROMPT must not double-append 133;B: {combined}"
        );
        assert!(combined.contains("\x1b]133;A\x07"), "output: {combined}");
        assert!(combined.contains("\x1b]133;C\x07"), "output: {combined}");
        assert!(combined.contains("\x1b]133;D;1\x07"), "output: {combined}");
        assert!(combined.contains("\x1b]7;file://"), "output: {combined}");
        // User dotfile is byte-for-byte untouched.
        assert_eq!(
            std::fs::read_to_string(&user_zshrc).unwrap(),
            original_zshrc
        );

        // With `THEUTH_OSC_INSTALLED=1` already set, hooks are NOT registered.
        let mut nested = std::process::Command::new(zsh);
        nested
            .args(&inv.args)
            .args([
                "-c",
                "printf 'LOADED=%s HOOKS=%d\\n' \"$USER_ZSHRC_LOADED\" \"${#precmd_functions[@]}\"",
            ])
            .env_clear()
            .env("HOME", &fake_home)
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .env(OSC_INSTALLED_ENV, "1")
            .stdin(std::process::Stdio::null());
        for (k, v) in &inv.extra_env {
            nested.env(k, v);
        }
        let out2 = nested.output().expect("run nested zsh");
        let combined2 = String::from_utf8_lossy(&out2.stdout);
        assert!(
            combined2.contains("LOADED=yes"),
            "nested output: {combined2}"
        );
        assert!(combined2.contains("HOOKS=0"), "nested output: {combined2}");
    }

    /// Real shell execution test on Unix: verifies bash sources `~/.bash_profile`
    /// without modifying it, preserves custom `PS1`/`HISTFILE`, emits OSC 133
    /// A/B/C/D + OSC 7, and respects `THEUTH_OSC_INSTALLED=1`.
    #[cfg(unix)]
    #[test]
    fn osc_bash_sources_user_dotfiles_untouched_and_respects_guard() {
        let bash = Path::new("/bin/bash");
        if !bash.is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let fake_home = dir.path().join("home");
        std::fs::create_dir_all(&fake_home).unwrap();
        let user_profile = fake_home.join(".bash_profile");
        let original_profile = "export USER_BASH_LOADED=yes\nexport HISTFILE=\"$HOME/.my_bash_hist\"\nPS1='MYBASH$ '\n";
        std::fs::write(&user_profile, original_profile).unwrap();

        let rc = ensure_rc_files(dir.path()).unwrap();
        let inv = wrap_shell_with_env(bash, &["-li".into()], &rc, |_| None).unwrap();

        let mut cmd = std::process::Command::new(bash);
        cmd.args(&inv.args)
            .args([
                "-c",
                "__theuth_osc_precmd; __theuth_osc_precmd; printf 'LOADED=%s HIST=%s GUARD=%s PS1_RAW=%s\\n' \"$USER_BASH_LOADED\" \"$HISTFILE\" \"$THEUTH_OSC_INSTALLED\" \"$PS1\"; __theuth_osc_cmd_running=1; (exit 7); __theuth_osc_precmd",
            ])
            .env_clear()
            .env("HOME", &fake_home)
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .env("BASH_SILENCE_DEPRECATION_WARNING", "1")
            .stdin(std::process::Stdio::null());
        for (k, v) in &inv.extra_env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run bash");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(combined.contains("LOADED=yes"), "output: {combined}");
        assert!(
            combined.contains(&format!("HIST={}/.my_bash_hist", fake_home.display())),
            "output: {combined}"
        );
        assert!(combined.contains("GUARD=1"), "output: {combined}");
        assert!(combined.contains("PS1_RAW=MYBASH$ "), "output: {combined}");
        assert_eq!(
            combined.matches("133;B").count(),
            1,
            "PS1 must not double-append 133;B: {combined}"
        );
        assert!(combined.contains("\x1b]133;A\x07"), "output: {combined}");
        assert!(combined.contains("\x1b]133;D;7\x07"), "output: {combined}");
        assert!(combined.contains("\x1b]7;file://"), "output: {combined}");
        // User dotfile is byte-for-byte untouched.
        assert_eq!(
            std::fs::read_to_string(&user_profile).unwrap(),
            original_profile
        );

        // With `THEUTH_OSC_INSTALLED=1` already set, hooks are NOT registered.
        let mut nested = std::process::Command::new(bash);
        nested
            .args(&inv.args)
            .args([
                "-c",
                "printf 'LOADED=%s HAS_FN=%s\\n' \"$USER_BASH_LOADED\" \"$(type -t __theuth_osc_precmd || echo none)\"",
            ])
            .env_clear()
            .env("HOME", &fake_home)
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .env("BASH_SILENCE_DEPRECATION_WARNING", "1")
            .env(OSC_INSTALLED_ENV, "1")
            .stdin(std::process::Stdio::null());
        for (k, v) in &inv.extra_env {
            nested.env(k, v);
        }
        let out2 = nested.output().expect("run nested bash");
        let combined2 = String::from_utf8_lossy(&out2.stdout);
        assert!(
            combined2.contains("LOADED=yes"),
            "nested output: {combined2}"
        );
        assert!(
            combined2.contains("HAS_FN=none"),
            "nested output: {combined2}"
        );
    }
}
