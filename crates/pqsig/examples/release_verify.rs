//! Verify a release artifact's ML-DSA-65 `signature_pq` against a `pubkey_pq.txt` file.
//!
//! Usage:
//! ```text
//! cargo run -p pqsig --example release_verify -- <pubkey_pq_file> <version> <path> <signature_pq>
//! ```
//!
//! Exits 0 iff `pubkey_pq_file` contains a valid ML-DSA-65 public key and `signature_pq`
//! verifies over the artifact's SHA-256 digest bound to `<version>` and `<path>`'s filename.

use std::env;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::Path;
use std::process::ExitCode;

use pqsig::{parse_release_pubkey, verify_release_optional};
use sha2::{Digest as _, Sha256};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let pubkey_path = args.next().ok_or_else(|| {
        "usage: release_verify <pubkey_pq_file> <version> <path> <signature_pq>".to_string()
    })?;
    let version = args.next().ok_or_else(|| {
        "usage: release_verify <pubkey_pq_file> <version> <path> <signature_pq>".to_string()
    })?;
    let path_str = args.next().ok_or_else(|| {
        "usage: release_verify <pubkey_pq_file> <version> <path> <signature_pq>".to_string()
    })?;
    let sig_pq = args.next().ok_or_else(|| {
        "usage: release_verify <pubkey_pq_file> <version> <path> <signature_pq>".to_string()
    })?;
    if args.next().is_some() {
        return Err(
            "usage: release_verify <pubkey_pq_file> <version> <path> <signature_pq>".to_string(),
        );
    }

    let pubkey_txt = fs::read_to_string(&pubkey_path)
        .map_err(|e| format!("failed to read {pubkey_path}: {e}"))?;
    if parse_release_pubkey(&pubkey_txt)
        .map_err(|e| format!("invalid PQ release pubkey in {pubkey_path}: {e}"))?
        .is_none()
    {
        return Err(format!("{pubkey_path} contains no PQ release public key"));
    }

    let path = Path::new(&path_str);
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid UTF-8 filename in path: {path_str}"))?;
    let sha256 = sha256_file(path).map_err(|e| format!("failed to read {path_str}: {e}"))?;

    verify_release_optional(
        &pubkey_txt,
        &version,
        filename,
        &sha256,
        Some(&sig_pq),
        true,
    )
    .map_err(|e| format!("ML-DSA-65 release verification failed for {filename}: {e}"))
}

fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}
