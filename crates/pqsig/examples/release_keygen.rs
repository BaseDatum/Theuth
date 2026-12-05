//! Generate a fresh ML-DSA-65 release signing keypair (FIPS 204).
//!
//! Prints the 32-byte seed (base64url-nopad, to be stored by the owner in the
//! vault / CI secret store) and the 1,952-byte public key (base64url-nopad, to
//! be pasted into `crates/update/pubkey_pq.txt`).

use data_encoding::BASE64URL_NOPAD;
use pqsig::SigningKey;
use zeroize::Zeroizing;

fn main() {
    let sk = SigningKey::generate();
    let seed = sk.to_seed();
    let seed_b64 = Zeroizing::new(BASE64URL_NOPAD.encode(seed.as_slice()));
    let pk_b64 = sk.verifying_key().to_b64url();

    println!("# ML-DSA-65 release keypair (FIPS 204)");
    println!("# Store PQSIG_RELEASE_SEED in the vault / CI secret store; never commit it.");
    println!("PQSIG_RELEASE_SEED={}", seed_b64.as_str());
    println!();
    println!("# Public key (paste into crates/update/pubkey_pq.txt):");
    println!("{pk_b64}");
}
