//! Pure filtering, namespace grouping, validation, health, and time helpers for the Secrets Vault.
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/vaultFilter.ts` and `describeExpiry`
//! from `crates/desktop/ui/src/components/chat/secret-expiry.ts`. No Rune UI, no RPC, no secret values.
//!
//! Owned by lane `secrets-vault-list`.

use std::collections::BTreeMap;

use crate::wire::types::{ConnInfo, ExtEntry, SecretInfo, SendRecord};

use super::labels::{bytes_label, send_status_label};
use super::types::VaultListItem;

pub const DAY_MS: i64 = 86_400_000;
pub const EXPIRING_WINDOW_MS: i64 = 7 * DAY_MS;
pub const RECENT_WINDOW_MS: i64 = 7 * DAY_MS;

/// Validation result for a local secret name (`[A-Za-z0-9_.-]{1,64}`, no `/`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretNameValidation {
    Ok { name: String, exists: bool },
    Err(String),
}

/// Validate a local secret name against `[A-Za-z0-9_.-]{1,64}` (no `/`).
pub fn validate_secret_name(raw: &str, existing_names: &[String]) -> SecretNameValidation {
    let name = raw.trim();
    if name.is_empty() {
        return SecretNameValidation::Err("Enter a secret name.".to_owned());
    }
    if name.contains('/') {
        return SecretNameValidation::Err("Secret names cannot contain \"/\".".to_owned());
    }
    if name.len() > 64 {
        return SecretNameValidation::Err(
            "Secret names can be at most 64 characters.".to_owned(),
        );
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return SecretNameValidation::Err(
            "Use only letters, digits, \".\", \"_\" and \"-\".".to_owned(),
        );
    }
    let exists = existing_names.iter().any(|n| n == name);
    SecretNameValidation::Ok {
        name: name.to_owned(),
        exists,
    }
}

/// Health status derived strictly from real expiry data (`SecretInfo.expires`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretHealth {
    Expiring,
    Expired,
}

/// Compute expiry health for a local secret at `now_ms` (Unix ms).
pub fn secret_health(secret: &SecretInfo, now_ms: i64) -> Option<SecretHealth> {
    let expires = secret.expires.as_deref()?;
    let at = parse_rfc3339_ms(expires)?;
    let left = at - now_ms;
    if left <= 0 {
        Some(SecretHealth::Expired)
    } else if left <= EXPIRING_WINDOW_MS {
        Some(SecretHealth::Expiring)
    } else {
        None
    }
}

/// True when any local secret carries an expiry timestamp (`expires.is_some()`).
pub fn has_expiry_data(secrets: &[SecretInfo]) -> bool {
    secrets.iter().any(|s| s.expires.is_some())
}

/// True when `updated_iso` (RFC 3339) is within the last 7 days of `now_ms`.
pub fn is_recently_changed(updated_iso: &str, now_ms: i64) -> bool {
    let Some(at) = parse_rfc3339_ms(updated_iso) else {
        return false;
    };
    let age = now_ms - at;
    (-60_000..=RECENT_WINDOW_MS).contains(&age)
}

/// Namespace prefix before the first `.` (e.g. `porkbun.tunzip.api_key` -> `Some("porkbun")`),
/// or `None` when unprefixed or leading dot.
pub fn namespace_of(name: &str) -> Option<&str> {
    let dot = name.find('.')?;
    if dot == 0 {
        return None;
    }
    Some(&name[..dot])
}

/// One namespace-grouped bucket of local secrets.
#[derive(Clone, Debug, PartialEq)]
pub struct SecretGroup {
    /// Stable key: e.g. `porkbun.*` or `Other`.
    pub id: String,
    /// Display label: `porkbun.*` or `Other`.
    pub label: String,
    /// Whether this is the folded catch-all group.
    pub is_other: bool,
    pub secrets: Vec<SecretInfo>,
}

fn cmp_ci(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.cmp(b))
}

/// Group local secrets by namespace prefix (`<prefix>.*`, part before first `.`).
/// Any namespace with only 1 item (and any unprefixed secret) folds into `"Other"`.
/// Named groups are sorted alphabetically; `"Other"` is placed last when non-empty.
pub fn group_local_secrets(secrets: &[SecretInfo]) -> Vec<SecretGroup> {
    let mut buckets: BTreeMap<String, Vec<SecretInfo>> = BTreeMap::new();
    let mut other: Vec<SecretInfo> = Vec::new();

    for s in secrets {
        match namespace_of(&s.name) {
            Some(ns) => buckets.entry(ns.to_owned()).or_default().push(s.clone()),
            None => other.push(s.clone()),
        }
    }

    let mut groups: Vec<SecretGroup> = Vec::new();
    for (ns, mut items) in buckets {
        if items.len() <= 1 {
            other.extend(items);
        } else {
            items.sort_by(|a, b| cmp_ci(&a.name, &b.name));
            let label = format!("{ns}.*");
            groups.push(SecretGroup {
                id: label.clone(),
                label,
                is_other: false,
                secrets: items,
            });
        }
    }

    groups.sort_by(|a, b| cmp_ci(&a.label, &b.label));

    if !other.is_empty() {
        other.sort_by(|a, b| cmp_ci(&a.name, &b.name));
        groups.push(SecretGroup {
            id: "Other".to_owned(),
            label: "Other".to_owned(),
            is_other: true,
            secrets: other,
        });
    }

    groups
}

/// Active filter chip in the Vault left pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VaultFilter {
    #[default]
    All,
    Local,
    Conn(String),
    Expiring,
    Recent,
    Kind(String),
}

impl VaultFilter {
    /// Derive [`VaultFilter`] from `SecretsVaultState`'s frozen `category_filter` and
    /// `connection_filter` fields.
    pub fn from_state(
        category_filter: Option<&str>,
        connection_filter: Option<&str>,
    ) -> Self {
        if let Some(conn) = connection_filter.filter(|c| !c.is_empty()) {
            return Self::Conn(conn.to_owned());
        }
        match category_filter.filter(|c| !c.is_empty()) {
            None | Some("all") => Self::All,
            Some("local") => Self::Local,
            Some("expiring") => Self::Expiring,
            Some("recent") => Self::Recent,
            Some(other) => Self::Kind(other.to_owned()),
        }
    }
}

/// Active selection in the Vault split view.
#[derive(Clone, Debug, PartialEq)]
pub enum VaultSelection {
    Local {
        name: String,
    },
    External {
        conn: String,
        r#ref: String,
        deleted: bool,
        entry: ExtEntry,
    },
    Connection {
        conn: String,
    },
    Send {
        conn: String,
        id: String,
    },
}

/// Filter local secrets by active chip and search query (matches name, note, and namespace).
pub fn filter_local_secrets(
    secrets: &[SecretInfo],
    filter: &VaultFilter,
    query: &str,
    now_ms: i64,
) -> Vec<SecretInfo> {
    if matches!(filter, VaultFilter::Conn(_)) {
        return Vec::new();
    }
    let q = query.trim().to_ascii_lowercase();
    secrets
        .iter()
        .filter(|s| {
            match filter {
                VaultFilter::Expiring if secret_health(s, now_ms).is_none() => return false,
                VaultFilter::Recent if !is_recently_changed(&s.updated, now_ms) => return false,
                VaultFilter::Kind(k) => {
                    let kl = k.to_ascii_lowercase();
                    let name_l = s.name.to_ascii_lowercase();
                    let note_l = s.note.to_ascii_lowercase();
                    let source_l = s.source.to_ascii_lowercase();
                    if !matches_kind_hint(&kl, &name_l, &note_l, &source_l) {
                        return false;
                    }
                }
                _ => {}
            }
            if q.is_empty() {
                return true;
            }
            if s.name.to_ascii_lowercase().contains(&q) || s.note.to_ascii_lowercase().contains(&q)
            {
                return true;
            }
            if let Some(ns) = namespace_of(&s.name) {
                let ns_pat = format!("{ns}.*").to_ascii_lowercase();
                if ns_pat.contains(&q) {
                    return true;
                }
            }
            false
        })
        .cloned()
        .collect()
}

fn matches_kind_hint(kind: &str, name_l: &str, note_l: &str, source_l: &str) -> bool {
    match kind {
        "login" => {
            name_l.contains("login")
                || name_l.contains("password")
                || name_l.contains("user")
                || note_l.contains("login")
                || note_l.contains("password")
        }
        "api_key" | "apikey" | "api-key" => {
            name_l.contains("api")
                || name_l.contains("token")
                || name_l.contains("key")
                || note_l.contains("api")
                || note_l.contains("token")
        }
        "env" | "environment" => {
            name_l.contains("env")
                || name_l.contains(".env")
                || note_l.contains("env")
                || source_l == "env"
        }
        "note" | "secure_note" => {
            name_l.contains("note")
                || note_l.contains("note")
                || source_l == "note"
                || source_l == "secure_note"
        }
        other => name_l.contains(other) || note_l.contains(other) || source_l == other,
    }
}

/// Filter external connections by active chip.
pub fn filter_connections(conns: &[ConnInfo], filter: &VaultFilter) -> Vec<ConnInfo> {
    match filter {
        VaultFilter::All => conns.to_vec(),
        VaultFilter::Conn(name) => conns.iter().filter(|c| &c.conn == name).cloned().collect(),
        _ => Vec::new(),
    }
}

/// Filter external items within a connection by search query (matches name, location, kind, keys, ref).
pub fn filter_external_entries(entries: &[ExtEntry], query: &str) -> Vec<ExtEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return entries.to_vec();
    }
    entries
        .iter()
        .filter(|e| {
            e.name.to_ascii_lowercase().contains(&q)
                || e.location.to_ascii_lowercase().contains(&q)
                || e.kind.to_ascii_lowercase().contains(&q)
                || e.r#ref.to_ascii_lowercase().contains(&q)
                || e.keys.iter().any(|k| k.to_ascii_lowercase().contains(&q))
        })
        .cloned()
        .collect()
}

/// True if a connection's own metadata matches the search query.
pub fn connection_matches_query(conn: &ConnInfo, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    conn.conn.to_ascii_lowercase().contains(&q)
        || conn.backend.to_ascii_lowercase().contains(&q)
        || conn.summary.to_ascii_lowercase().contains(&q)
}

/// Filter Bitwarden Sends by active chip and search query.
pub fn filter_sends(sends: &[SendRecord], filter: &VaultFilter, query: &str) -> Vec<SendRecord> {
    let conn_only = match filter {
        VaultFilter::All => None,
        VaultFilter::Conn(c) => Some(c.as_str()),
        _ => return Vec::new(),
    };
    let q = query.trim().to_ascii_lowercase();
    sends
        .iter()
        .filter(|s| {
            if let Some(c) = conn_only
                && s.conn != c
            {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            s.name.to_ascii_lowercase().contains(&q)
                || s.file_name
                    .as_deref()
                    .is_some_and(|f| f.to_ascii_lowercase().contains(&q))
                || s.source_ref.to_ascii_lowercase().contains(&q)
                || send_status_label(s.status).contains(&q)
                || s.conn.to_ascii_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

/// Filter unified [`VaultListItem`] rows by query and optional kind (frozen seam).
pub fn filter_items(items: &[VaultListItem], query: &str, kind: Option<&str>) -> Vec<usize> {
    let q = query.trim().to_ascii_lowercase();
    let k = kind
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(|s| s.to_ascii_lowercase());

    items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let matches_kind = match (&k, item) {
                (None, _) => true,
                (Some(want), VaultListItem::Local { kind, .. }) => {
                    want == "local" || kind.to_ascii_lowercase() == *want
                }
                (Some(want), VaultListItem::External { conn_id, .. }) => {
                    want == "external" || conn_id.to_ascii_lowercase() == *want
                }
                (Some(want), VaultListItem::Send { .. }) => want == "send" || want == "sends",
            };
            if !matches_kind {
                return None;
            }
            if q.is_empty() {
                return Some(idx);
            }
            let matches_q = match item {
                VaultListItem::Local { key, title, kind } => {
                    key.to_ascii_lowercase().contains(&q)
                        || title.to_ascii_lowercase().contains(&q)
                        || kind.to_ascii_lowercase().contains(&q)
                }
                VaultListItem::External {
                    conn_id,
                    key,
                    title,
                } => {
                    conn_id.to_ascii_lowercase().contains(&q)
                        || key.to_ascii_lowercase().contains(&q)
                        || title.to_ascii_lowercase().contains(&q)
                }
                VaultListItem::Send { id, title } => {
                    id.to_ascii_lowercase().contains(&q) || title.to_ascii_lowercase().contains(&q)
                }
            };
            matches_q.then_some(idx)
        })
        .collect()
}

/// Compact relative timestamp (`Just now`, `14m ago`, `3h ago`, `4d ago`, or medium date).
pub fn format_relative_time(iso: &str, now_ms: i64) -> String {
    match parse_rfc3339_ms(iso) {
        Some(ms) => format_relative_time_ms(ms, now_ms),
        None => iso.to_owned(),
    }
}

/// Compact relative timestamp from Unix ms.
pub fn format_relative_time_ms(ms: i64, now_ms: i64) -> String {
    let diff = now_ms - ms;
    if diff < 0 {
        return "Just now".to_owned();
    }
    let mins = diff / 60_000;
    if mins < 1 {
        return "Just now".to_owned();
    }
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = diff / 3_600_000;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = diff / DAY_MS;
    if days < 365 {
        return format!("{days}d ago");
    }
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    format!("{} {d}, {y}", month_short(m))
}

/// Medium date-time string for tooltips and detail metadata.
pub fn format_date_time(iso: &str) -> String {
    match parse_rfc3339_ms(iso) {
        Some(ms) => format_date_time_ms(ms),
        None => iso.to_owned(),
    }
}

/// Medium date-time string from Unix ms (UTC).
pub fn format_date_time_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = tod / 3600;
    let mm = (tod % 3600) / 60;
    format!("{} {d}, {y}, {hh:02}:{mm:02}", month_short(m))
}

/// Short countdown for a Send's expiry or deletion timestamp
/// (`19h 14m`, `4d 2h`, `12m`, or `Expired`).
pub fn format_send_countdown(target_ms: Option<i64>, now_ms: i64) -> Option<String> {
    let target = target_ms?;
    let left = target - now_ms;
    if left <= 0 {
        return Some("Expired".to_owned());
    }
    let total_mins = (left + 59_999) / 60_000;
    if total_mins < 60 {
        return Some(format!("{total_mins}m"));
    }
    let total_hours = total_mins / 60;
    let rem_mins = total_mins % 60;
    if total_hours < 24 {
        return Some(if rem_mins > 0 {
            format!("{total_hours}h {rem_mins}m")
        } else {
            format!("{total_hours}h")
        });
    }
    let days = total_hours / 24;
    let rem_hours = total_hours % 24;
    Some(if rem_hours > 0 {
        format!("{days}d {rem_hours}h")
    } else {
        format!("{days}d")
    })
}

/// For lists (`SecretInfo.expires`, RFC 3339): `expires in 40 min` / `expires in 3 h` within a day,
/// else `expires Sun 22 Nov, 14:00`; `expired` once it passed.
///
/// Ports `describeExpiry` from `crates/desktop/ui/src/components/chat/secret-expiry.ts`.
pub fn describe_expiry(iso: &str, now_ms: i64) -> String {
    let Some(at) = parse_rfc3339_ms(iso) else {
        return format!("expires {iso}");
    };
    let left = at - now_ms;
    if left <= 0 {
        return "expired".to_owned();
    }
    if left < 3_600_000 {
        let mins = (left + 59_999) / 60_000;
        return format!("expires in {mins} min");
    }
    if left < DAY_MS {
        let hours = ((left as f64) / 3_600_000.0).round() as i64;
        return format!("expires in {hours} h");
    }
    format!("expires {}", format_expiry(at, now_ms))
}

/// `Sun 22 Nov, 14:00` (with year when it differs from `now_ms`'s year).
pub fn format_expiry(ms: i64, now_ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let (now_y, _, _) = civil_from_days(now_ms.div_euclid(DAY_MS));
    let wd = weekday_short(days);
    let hh = tod / 3600;
    let mm = (tod % 3600) / 60;
    if y == now_y {
        format!("{wd} {d} {}, {hh:02}:{mm:02}", month_short(m))
    } else {
        format!("{wd} {d} {} {y}, {hh:02}:{mm:02}", month_short(m))
    }
}

/// §12.5 Send title: a file Send (including text sent as a file) shows its `file_name`; size is
/// shown only when `file_bytes` is non-null.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendDisplayTitle {
    pub title: String,
    pub size: Option<String>,
}

pub fn send_display_title(s: &SendRecord) -> SendDisplayTitle {
    if s.kind == "file"
        && let Some(file_name) = s.file_name.as_deref().filter(|f| !f.is_empty())
    {
        return SendDisplayTitle {
            title: file_name.to_owned(),
            size: s
                .file_bytes
                .and_then(|b| u64::try_from(b).ok())
                .map(bytes_label),
        };
    }
    SendDisplayTitle {
        title: s.name.clone(),
        size: None,
    }
}

/// Key-store label for the Vault status pill (`keychain` -> `OS Keychain`, `file` -> `Key file`).
pub fn key_store_label(key_store: Option<&str>) -> String {
    match key_store.filter(|s| !s.is_empty()) {
        None => "Local vault".to_owned(),
        Some("keychain") => "OS Keychain".to_owned(),
        Some("file") => "Key file".to_owned(),
        Some(other) => other.to_owned(),
    }
}

/// Suggested local vault name when importing an external entry.
pub fn suggest_import_name(entry_name: &str) -> String {
    let mut out = String::with_capacity(entry_name.len().min(64));
    let mut prev_dot = false;
    for ch in entry_name.chars() {
        let low = ch.to_ascii_lowercase();
        let valid = low.is_ascii_lowercase()
            || low.is_ascii_digit()
            || matches!(low, '_' | '.' | '-');
        if valid {
            if low == '.' {
                if !prev_dot && !out.is_empty() {
                    out.push('.');
                    prev_dot = true;
                }
            } else {
                out.push(low);
                prev_dot = false;
            }
        } else if !prev_dot && !out.is_empty() {
            out.push('.');
            prev_dot = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    while out.ends_with('.') {
        out.pop();
    }
    out
}

/// Default field key for external Copy reference / Send actions: login's password, else first
/// field; AWS whole secret (`None`).
pub fn default_external_key(entry: &ExtEntry, backend: &str) -> Option<String> {
    if backend == "aws" {
        return None;
    }
    if entry.keys.iter().any(|k| k == "password") {
        Some("password".to_owned())
    } else {
        entry.keys.first().cloned()
    }
}

/// Parse an RFC 3339 / ISO-8601 timestamp into Unix epoch milliseconds without external crates.
pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    if bytes[4] != b'-' {
        return None;
    }
    let month: u32 = s.get(5..7)?.parse().ok()?;
    if bytes[7] != b'-' {
        return None;
    }
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ' {
        return None;
    }
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    if bytes[13] != b':' {
        return None;
    }
    let min: i64 = s.get(14..16)?.parse().ok()?;
    if bytes[16] != b':' {
        return None;
    }
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }

    let mut rest = &s[19..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let frac = &after_dot[..digits_len];
        let scale_str = match frac.len() {
            0 => "0".to_owned(),
            1 => format!("{frac}00"),
            2 => format!("{frac}0"),
            _ => frac[..3].to_owned(),
        };
        millis = scale_str.parse().ok()?;
        rest = &after_dot[digits_len..];
    }

    let offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        if rest.as_bytes().get(3) != Some(&b':') {
            return None;
        }
        let om: i64 = rest.get(4..6)?.parse().ok()?;
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - offset_secs;
    Some(secs * 1000 + millis)
}

/// Howard Hinnant's civil date -> Unix day count.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Howard Hinnant's Unix day count -> civil `(year, month, day)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

fn month_short(m: u32) -> &'static str {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .get(m.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan")
}

fn weekday_short(unix_days: i64) -> &'static str {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    DAYS[(unix_days + 4).rem_euclid(7) as usize]
}
