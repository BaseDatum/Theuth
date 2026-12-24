//! `theuth-netcapd`: the opt-in privileged capture helper (design 251 A1.4, C4). It opens capture handles,
//! applies BPF, streams frames (and, on Windows, ETW records) to the unprivileged engine over a local
//! authenticated channel, and parses nothing. No file writes but its own log (stderr), no outbound network.
//!
//! ```text
//! theuth-netcapd --stdio                                  # Linux: spawned by the engine
//! theuth-netcapd --socket /var/run/theuth-netcapd.sock --allow-uid 501   # macOS launchd daemon
//! theuth-netcapd --pipe theuth-netcapd                     # Windows service
//! ```

use std::process::ExitCode;

use theuth_netcapd::backend;
use theuth_netcapd::server::{self, CaptureBackend};

const USAGE: &str =
    "usage: theuth-netcapd (--stdio | --socket <path> | --pipe <name>) [--allow-uid <uid>]";

/// How the helper is reached.
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Stdio,
    Socket(String),
    Pipe(String),
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    mode: Mode,
    allow_uid: Option<u32>,
}

fn parse(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut mode = None;
    let mut allow_uid = None;
    while let Some(a) = it.next() {
        let mut value = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        let m = match a.as_str() {
            "--stdio" => Mode::Stdio,
            "--socket" => Mode::Socket(value("--socket")?),
            "--pipe" => Mode::Pipe(value("--pipe")?),
            "--allow-uid" => {
                let v = value("--allow-uid")?;
                allow_uid = Some(
                    v.parse()
                        .map_err(|_| format!("--allow-uid {v:?} is not a uid"))?,
                );
                continue;
            }
            other => return Err(format!("unknown argument {other:?}")),
        };
        if mode.replace(m).is_some() {
            return Err("give exactly one of --stdio, --socket, --pipe".into());
        }
    }
    let mode = mode.ok_or("give one of --stdio, --socket, --pipe")?;
    Ok(Args { mode, allow_uid })
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("theuth-netcapd: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let mut backend = backend();
    let result = match args.mode {
        Mode::Stdio => server::serve(std::io::stdin(), std::io::stdout(), &mut *backend)
            .map_err(|e| e.to_string()),
        Mode::Socket(path) => serve_socket(&path, args.allow_uid, &mut *backend),
        Mode::Pipe(name) => serve_pipe(&name, &mut *backend),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("theuth-netcapd: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Accept clients on a unix socket one at a time; each is peer-checked before it is served.
#[cfg(unix)]
fn serve_socket(
    path: &str,
    allow_uid: Option<u32>,
    backend: &mut dyn CaptureBackend,
) -> Result<(), String> {
    use theuth_netcapd::auth::{self, PeerCheck};

    let _ = std::fs::remove_file(path);
    let listener =
        std::os::unix::net::UnixListener::bind(path).map_err(|e| format!("bind {path}: {e}"))?;
    {
        use std::os::unix::fs::PermissionsExt;
        // Unprivileged engine connects; peer credentials are verified via LOCAL_PEERCRED/SO_PEERCRED
        // immediately on accept before reading any bytes.
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666));
    }
    let check = auth::UidCheck { allow_uid };
    for conn in listener.incoming() {
        let conn = match conn {
            Ok(c) => c,
            Err(e) => {
                eprintln!("theuth-netcapd: accept: {e}");
                continue;
            }
        };
        if let Err(e) = check.check(&conn) {
            eprintln!("theuth-netcapd: {e}");
            continue;
        }
        let reader = match conn.try_clone() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("theuth-netcapd: {e}");
                continue;
            }
        };
        if let Err(e) = server::serve(reader, conn, backend) {
            eprintln!("theuth-netcapd: session ended: {e}");
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn serve_socket(
    _path: &str,
    _allow_uid: Option<u32>,
    _backend: &mut dyn CaptureBackend,
) -> Result<(), String> {
    Err("--socket is not available on this OS; use --pipe".into())
}

/// The Windows named-pipe server (lane `L3-netcapd-helper`).
fn serve_pipe(name: &str, backend: &mut dyn CaptureBackend) -> Result<(), String> {
    theuth_netcapd::pipe::serve_pipe(name, backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Args, String> {
        parse(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn arguments() {
        assert_eq!(
            p(&["--stdio"]),
            Ok(Args {
                mode: Mode::Stdio,
                allow_uid: None
            })
        );
        assert_eq!(
            p(&[
                "--socket",
                "/var/run/theuth-netcapd.sock",
                "--allow-uid",
                "501"
            ]),
            Ok(Args {
                mode: Mode::Socket("/var/run/theuth-netcapd.sock".into()),
                allow_uid: Some(501)
            })
        );
        assert_eq!(
            p(&["--pipe", "theuth-netcapd"]).unwrap().mode,
            Mode::Pipe("theuth-netcapd".into())
        );
        assert!(p(&[]).is_err());
        assert!(p(&["--stdio", "--pipe", "x"]).is_err());
        assert!(p(&["--socket"]).is_err());
        assert!(p(&["--allow-uid", "me", "--stdio"]).is_err());
        assert!(p(&["--frobnicate"]).is_err());
    }
}
