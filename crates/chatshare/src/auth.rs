//! Tokens, keys, grants and limits (251 §1 Secrets, §3 Key check).
//!
//! - token: 16 CSPRNG bytes, base64url (22 chars); only `sha256(bytes)` is stored and looked up.
//! - key: 8 chars of [`KEY_ALPHABET`] (40 bits), shown `ABCD-EFGH`; stored as the argon2id PHC of
//!   `share::gate::hash_password`, checked with `argon2::PasswordVerifier` (constant time).
//! - grant: 32 CSPRNG bytes, base64url (43 chars); in memory only, keyed by `sha256(grant)`.
//! - limits: 10 `/c/api/*` calls per IP bucket per minute, 5 wrong keys per (share, bucket) lock
//!   that bucket out of the share for 1 h, [`GLOBAL_CAP`] wrong keys lock the share.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use data_encoding::BASE64URL_NOPAD;
use parking_lot::Mutex;
use rand::TryRng as _;
use sha2::{Digest as _, Sha256};
use tokio::sync::Semaphore;

/// Key characters: uppercase letters and digits without 0/O/1/I.
pub const KEY_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Key length without the dash.
pub const KEY_LEN: usize = 8;
/// `/c/api/*` calls per IP bucket per minute.
pub const ATTEMPTS_PER_MIN: u32 = 10;
/// Wrong keys per (share, IP bucket) before that bucket is locked out of the share.
pub const BUCKET_FAILURES: u32 = 5;
/// How long a bucket stays locked out.
pub const BUCKET_LOCK: Duration = Duration::from_secs(3600);
/// Wrong keys per share (all buckets) before the share locks until the owner rotates the key.
pub const GLOBAL_CAP: u32 = 50;
/// Concurrent argon2 verifications per engine.
pub const HASHING: usize = 2;
/// Waiting verifications beyond which a join answers 429.
pub const HASH_QUEUE: usize = 16;

/// `sha256(bytes)`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let d = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::rngs::SysRng
        .try_fill_bytes(&mut b)
        .expect("OS CSPRNG unavailable");
    b
}

/// A fresh link token and the hash the store keeps.
pub fn new_token() -> (String, [u8; 32]) {
    let raw: [u8; 16] = random();
    (BASE64URL_NOPAD.encode(&raw), sha256(&raw))
}

/// `sha256` of a presented token's bytes; `None` when it is not 16 base64url bytes. The hash is
/// computed for well-formed and malformed input alike, so the answer time does not tell them
/// apart beyond the decode.
pub fn token_hash(token: &str) -> Option<[u8; 32]> {
    let decoded = BASE64URL_NOPAD.decode(token.as_bytes()).unwrap_or_default();
    let hash = sha256(&decoded);
    (decoded.len() == 16).then_some(hash)
}

/// A fresh key as shown to the owner: `ABCD-EFGH`.
pub fn new_key() -> String {
    let raw: [u8; KEY_LEN] = random();
    // 256 is a multiple of 32: masking keeps the draw uniform.
    let chars: String = raw
        .iter()
        .map(|b| KEY_ALPHABET[(b & 31) as usize] as char)
        .collect();
    format!("{}-{}", &chars[..4], &chars[4..])
}

/// The canonical form of an entered key: dashes and spaces dropped, case folded; `None` when the
/// rest is not 8 alphabet characters.
pub fn normalize_key(input: &str) -> Option<String> {
    let k: String = input
        .chars()
        .filter(|c| !matches!(c, '-' | ' ' | '\u{2010}'..='\u{2015}'))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (k.len() == KEY_LEN && k.bytes().all(|b| KEY_ALPHABET.contains(&b))).then_some(k)
}

/// argon2id PHC of a key (canonical form).
pub fn hash_key(key: &str) -> anyhow::Result<String> {
    let k = normalize_key(key).ok_or_else(|| anyhow::anyhow!("not a key"))?;
    share::gate::hash_password(&k)
}

/// Constant-time check of an entered key against the stored PHC (`argon2::PasswordVerifier`).
/// A malformed entry still runs one verification so its timing matches a wrong key.
pub fn verify_key(input: &str, phc: &str) -> bool {
    use argon2::PasswordVerifier as _;
    let k = normalize_key(input);
    let ok = argon2::Argon2::default()
        .verify_password(k.as_deref().unwrap_or("").as_bytes(), phc)
        .is_ok();
    ok && k.is_some()
}

/// The rate-limit bucket of a visitor (as `share::gate`): IPv6 by its /64, IPv4 and
/// IPv4-mapped IPv6 by the address.
pub fn ip_bucket(ip: IpAddr) -> String {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let p = std::net::Ipv6Addr::from(u128::from(v6) & !u128::from(u64::MAX));
                format!("{p}/64")
            }
        },
        v4 => v4.to_string(),
    }
}

/// A guest display name: trimmed, control and bidi-override characters dropped, 1–40 scalars.
pub fn clean_name(input: &str) -> Option<String> {
    let kept: String = input
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
                )
        })
        .collect();
    let name: String = kept.trim().chars().take(40).collect();
    let name = name.trim_end().to_owned();
    (!name.is_empty()).then_some(name)
}

/// A random guest id, `g_` + 8 hex.
pub fn new_guest_id() -> String {
    let b: [u8; 4] = random();
    format!(
        "g_{}",
        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
    )
}

/// One guest's grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// The share it opens.
    pub share: String,
    /// `g_…`.
    pub guest: String,
    /// Display name.
    pub name: String,
    /// [`ip_bucket`] of the join.
    pub ip_bucket: String,
    /// When it was issued.
    pub issued: Instant,
}

/// Live grants, keyed by `sha256(grant)`; the raw grant is never kept.
#[derive(Default)]
pub struct Grants {
    map: Mutex<HashMap<[u8; 32], Grant>>,
}

impl Grants {
    /// Issue a grant; answers the bearer string the guest keeps.
    pub fn issue(&self, share: &str, guest: &str, name: &str, ip_bucket: &str) -> String {
        let raw: [u8; 32] = random();
        self.map.lock().insert(
            sha256(&raw),
            Grant {
                share: share.to_owned(),
                guest: guest.to_owned(),
                name: name.to_owned(),
                ip_bucket: ip_bucket.to_owned(),
                issued: Instant::now(),
            },
        );
        BASE64URL_NOPAD.encode(&raw)
    }

    /// The grant behind a presented bearer.
    pub fn get(&self, grant: &str) -> Option<Grant> {
        let raw = BASE64URL_NOPAD.decode(grant.as_bytes()).ok()?;
        if raw.len() != 32 {
            return None;
        }
        self.map.lock().get(&sha256(&raw)).cloned()
    }

    /// Rename the guest of a grant.
    pub fn rename(&self, grant: &str, name: &str) {
        let Ok(raw) = BASE64URL_NOPAD.decode(grant.as_bytes()) else {
            return;
        };
        if let Some(g) = self.map.lock().get_mut(&sha256(&raw)) {
            g.name = name.to_owned();
        }
    }

    /// Drop every grant of `share`.
    pub fn drop_share(&self, share: &str) {
        self.map.lock().retain(|_, g| g.share != share);
    }

    /// Grants of `share`.
    pub fn count(&self, share: &str) -> usize {
        self.map
            .lock()
            .values()
            .filter(|g| g.share == share)
            .count()
    }
}

/// Why a key check refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Too many `/c/api/*` calls from this bucket; retry after.
    RateLimited(Duration),
    /// This bucket is locked out of the share; retry after.
    Locked(Duration),
    /// Too many verifications queued engine-wide.
    Busy,
}

/// (share, IP bucket) → (wrong keys, locked out until).
type Failures = HashMap<(String, String), (u32, Option<Instant>)>;

/// Per-bucket rate and per-(share, bucket) failure state.
pub struct Limits {
    calls: Mutex<HashMap<String, (Instant, u32)>>,
    failures: Mutex<Failures>,
    hashing: Semaphore,
    waiting: AtomicUsize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            calls: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            hashing: Semaphore::new(HASHING),
            waiting: AtomicUsize::new(0),
        }
    }
}

impl Limits {
    /// Count one `/c/api/*` call of `bucket`; refuses past [`ATTEMPTS_PER_MIN`] in a minute.
    pub fn call(&self, bucket: &str, now: Instant) -> Result<(), Refusal> {
        let mut calls = self.calls.lock();
        if calls.len() > 10_000 {
            calls.retain(|_, (start, _)| now.duration_since(*start) < Duration::from_secs(60));
        }
        let e = calls.entry(bucket.to_owned()).or_insert((now, 0));
        if now.duration_since(e.0) >= Duration::from_secs(60) {
            *e = (now, 0);
        }
        if e.1 >= ATTEMPTS_PER_MIN {
            return Err(Refusal::RateLimited(
                Duration::from_secs(60).saturating_sub(now.duration_since(e.0)),
            ));
        }
        e.1 += 1;
        Ok(())
    }

    /// Refuses while `bucket` is locked out of `share`.
    pub fn check_bucket(&self, share: &str, bucket: &str, now: Instant) -> Result<(), Refusal> {
        let mut f = self.failures.lock();
        let k = (share.to_owned(), bucket.to_owned());
        match f.get(&k) {
            Some((_, Some(until))) if *until > now => Err(Refusal::Locked(*until - now)),
            Some((_, Some(_))) => {
                f.remove(&k);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// One wrong key from `bucket` on `share`; answers how many tries the bucket has left.
    pub fn fail(&self, share: &str, bucket: &str, now: Instant) -> u32 {
        let mut f = self.failures.lock();
        let e = f
            .entry((share.to_owned(), bucket.to_owned()))
            .or_insert((0, None));
        e.0 += 1;
        if e.0 >= BUCKET_FAILURES {
            e.1 = Some(now + BUCKET_LOCK);
            0
        } else {
            BUCKET_FAILURES - e.0
        }
    }

    /// A right key clears the bucket's count.
    pub fn succeed(&self, share: &str, bucket: &str) {
        self.failures
            .lock()
            .remove(&(share.to_owned(), bucket.to_owned()));
    }

    /// Forget every bucket of `share` (key rotated or share ended).
    pub fn reset_share(&self, share: &str) {
        self.failures.lock().retain(|(s, _), _| s != share);
    }

    /// Verify `input` against `phc` on a blocking thread behind the [`HASHING`] semaphore;
    /// [`Refusal::Busy`] past [`HASH_QUEUE`] waiters.
    pub async fn verify(&self, input: String, phc: String) -> Result<bool, Refusal> {
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= HASH_QUEUE {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
            return Err(Refusal::Busy);
        }
        let permit = self.hashing.acquire().await;
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        let _permit = permit.map_err(|_| Refusal::Busy)?;
        tokio::task::spawn_blocking(move || verify_key(&input, &phc))
            .await
            .map_err(|_| Refusal::Busy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_128_bits_and_only_its_hash_matches() {
        let (t, h) = new_token();
        assert_eq!(t.len(), 22);
        assert_eq!(token_hash(&t), Some(h));
        assert_ne!(new_token().0, t);
        assert_eq!(token_hash("short"), None);
        assert_eq!(token_hash(&format!("{t}AA")), None);
    }

    #[test]
    fn key_alphabet_and_shape() {
        for _ in 0..200 {
            let k = new_key();
            assert_eq!(k.len(), 9);
            assert_eq!(&k[4..5], "-");
            assert!(
                k.bytes()
                    .filter(|b| *b != b'-')
                    .all(|b| KEY_ALPHABET.contains(&b))
            );
            assert!(!k.contains(['0', 'O', '1', 'I']));
        }
        assert_eq!(normalize_key("abcd-efgh").as_deref(), Some("ABCDEFGH"));
        assert_eq!(normalize_key(" ab cd efgh ").as_deref(), Some("ABCDEFGH"));
        assert_eq!(normalize_key("ABCD-EFG0"), None, "0 is not in the alphabet");
        assert_eq!(normalize_key("ABCDEFGHJ"), None);
    }

    #[test]
    fn key_stored_as_argon2id_phc_only() {
        let k = new_key();
        let phc = hash_key(&k).unwrap();
        assert!(phc.starts_with("$argon2id$"), "{phc}");
        assert!(!phc.contains(&k) && !phc.contains(&k.replace('-', "")));
        assert!(verify_key(&k, &phc));
        assert!(verify_key(&k.to_lowercase().replace('-', ""), &phc));
        assert!(!verify_key("ABCD-EFGH", &phc) || k == "ABCD-EFGH");
        assert!(!verify_key("", &phc));
        assert!(!verify_key("not a key at all", &phc));
    }

    #[test]
    fn verify_uses_password_verifier() {
        // The comparison is argon2's (constant-time digest compare); a PHC from the share gate's
        // hasher verifies here, so both use the same scheme.
        let phc = share::gate::hash_password("ABCDEFGH").unwrap();
        assert!(verify_key("abcd-efgh", &phc));
    }

    #[test]
    fn five_wrong_keys_lock_the_bucket_for_an_hour() {
        let l = Limits::default();
        let now = Instant::now();
        for left in (1..5).rev() {
            assert!(l.check_bucket("s", "1.2.3.4", now).is_ok());
            assert_eq!(l.fail("s", "1.2.3.4", now), left);
        }
        assert_eq!(l.fail("s", "1.2.3.4", now), 0);
        assert!(
            matches!(l.check_bucket("s", "1.2.3.4", now), Err(Refusal::Locked(d)) if d == BUCKET_LOCK)
        );
        assert!(l.check_bucket("other", "1.2.3.4", now).is_ok(), "per share");
        assert!(l.check_bucket("s", "5.6.7.8", now).is_ok(), "per bucket");
        assert!(
            l.check_bucket("s", "1.2.3.4", now + BUCKET_LOCK).is_ok(),
            "expires"
        );
        l.fail("s", "9.9.9.9", now);
        l.reset_share("s");
        assert_eq!(l.fail("s", "9.9.9.9", now), 4, "rotate resets");
    }

    #[test]
    fn api_calls_are_rate_limited_per_bucket() {
        let l = Limits::default();
        let now = Instant::now();
        for _ in 0..ATTEMPTS_PER_MIN {
            assert!(l.call("b", now).is_ok());
        }
        assert!(matches!(l.call("b", now), Err(Refusal::RateLimited(_))));
        assert!(l.call("c", now).is_ok());
        assert!(l.call("b", now + Duration::from_secs(60)).is_ok());
    }

    #[test]
    fn v6_buckets_by_64_and_mapped_v4_by_address() {
        assert_eq!(
            ip_bucket("2001:db8:1:2:aaaa::1".parse().unwrap()),
            "2001:db8:1:2::/64"
        );
        assert_eq!(
            ip_bucket("2001:db8:1:2:bbbb::9".parse().unwrap()),
            ip_bucket("2001:db8:1:2:aaaa::1".parse().unwrap())
        );
        assert_eq!(ip_bucket("::ffff:1.2.3.4".parse().unwrap()), "1.2.3.4");
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Ana  ").as_deref(), Some("Ana"));
        assert_eq!(clean_name("A\u{202E}na\u{0007}").as_deref(), Some("Ana"));
        assert_eq!(clean_name("   "), None);
        assert_eq!(clean_name(&"x".repeat(50)).unwrap().chars().count(), 40);
    }

    #[test]
    fn grants_hash_keyed_and_dropped_per_share() {
        let g = Grants::default();
        let a = g.issue("s1", "g_1", "Ana", "b");
        let b = g.issue("s2", "g_2", "Bo", "b");
        assert_eq!(a.len(), 43);
        assert_eq!(g.get(&a).unwrap().share, "s1");
        assert!(!g.map.lock().keys().any(|k| BASE64URL_NOPAD.encode(k) == a));
        g.drop_share("s1");
        assert!(g.get(&a).is_none());
        assert!(g.get(&b).is_some());
        assert!(g.get("garbage").is_none());
    }

    #[tokio::test]
    async fn verification_queue_is_bounded() {
        let l = Limits::default();
        let phc = hash_key("ABCD-EFGH").unwrap();
        assert_eq!(l.verify("abcdefgh".into(), phc.clone()).await, Ok(true));
        l.waiting.store(HASH_QUEUE, Ordering::SeqCst);
        assert_eq!(l.verify("abcdefgh".into(), phc).await, Err(Refusal::Busy));
    }
}
