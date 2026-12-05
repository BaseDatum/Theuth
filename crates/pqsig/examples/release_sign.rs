//! Sign a release artifact with an ML-DSA-65 seed from `PQSIG_RELEASE_SEED`.
//!
//! Usage:
//! ```text
//! PQSIG_RELEASE_SEED=<base64url-32B-seed> cargo run -p pqsig --example release_sign -- <version> <path>
//! ```
//!
//! Prints the base64url-nopad 3,309-byte ML-DSA-65 signature to stdout.

use std::env;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;
use std::process::ExitCode;

use data_encoding::BASE64URL_NOPAD;
use pqsig::{SEED_LEN, SigningKey, try_sign_release};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

fn main() -> ExitCode {
    match run() {
        Ok(sig_b64) => {
            println!("{sig_b64}");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<String, String> {
    let mut args = env::args().skip(1);
    let version = args
        .next()
        .ok_or_else(|| "usage: release_sign <version> <path>".to_string())?;
    let path_str = args
        .next()
        .ok_or_else(|| "usage: release_sign <version> <path>".to_string())?;
    if args.next().is_some() {
        return Err("usage: release_sign <version> <path>".to_string());
    }

    let seed_env = Zeroizing::new(
        env::var("PQSIG_RELEASE_SEED")
            .map_err(|_| "PQSIG_RELEASE_SEED environment variable is not set".to_string())?,
    );
    let seed_vec = Zeroizing::new(
        BASE64URL_NOPAD
            .decode(seed_env.trim().as_bytes())
            .map_err(|_| "PQSIG_RELEASE_SEED is not valid base64url-nopad".to_string())?,
    );
    if seed_vec.len() != SEED_LEN {
        return Err(format!(
            "PQSIG_RELEASE_SEED decoded to {} bytes, expected {SEED_LEN}",
            seed_vec.len()
        ));
    }
    let mut seed = Zeroizing::new([0u8; SEED_LEN]);
    seed.copy_from_slice(&seed_vec);
    let sk = SigningKey::from_seed(&seed);

    let path = Path::new(&path_str);
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid UTF-8 filename in path: {path_str}"))?;

    let sha256 = sha256_file(path).map_err(|e| format!("failed to read {path_str}: {e}"))?;
    let sig = try_sign_release(&sk, &version, filename, &sha256)
        .map_err(|e| format!("failed to sign release metadata: {e}"))?;
    Ok(sig.to_b64url())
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
