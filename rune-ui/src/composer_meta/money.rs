//! Port of `crates/desktop/ui/src/lib/money.ts`, `crates/desktop/ui/src/lib/costs/format.ts`
//! (`ago`, `when`), and `fmtBytes` from `crates/desktop/ui/src/lib/files.ts`.

use crate::wire::types::{CostBucket, Money};

const NANOS_PER_MILLI: i128 = 1_000_000;

/// Parse a decimal nanos string to `i128` without floating-point loss.
fn parse_nanos(s: &str) -> i128 {
    s.trim().parse::<i128>().unwrap_or(0)
}

/// Common ISO 4217 currency symbols matching English `Intl.NumberFormat` output (`$`, `€`, `£`,
/// `¥`, `CA$`, `A$`, `CN¥`, …). Returns `None` when the code itself should prefix the figure
/// (`XYZ 0.123`).
pub fn currency_symbol(currency: &str) -> Option<&'static str> {
    match currency {
        "USD" => Some("$"),
        "EUR" => Some("€"),
        "GBP" => Some("£"),
        "JPY" => Some("¥"),
        "CAD" => Some("CA$"),
        "AUD" => Some("A$"),
        "NZD" => Some("NZ$"),
        "HKD" => Some("HK$"),
        "TWD" => Some("NT$"),
        "CNY" => Some("CN¥"),
        "INR" => Some("₹"),
        "KRW" => Some("₩"),
        "BRL" => Some("R$"),
        "MXN" => Some("MX$"),
        "ILS" => Some("₪"),
        "VND" => Some("₫"),
        "PHP" => Some("₱"),
        _ => None,
    }
}

/// `$0.123`, `€0.123`, `CA$0.123`, else `XYZ 0.123`: integer nanos (decimal string) -> units with
/// 3 decimals, rounded half up; never a float.
pub fn format_money(m: &Money) -> String {
    let nanos = parse_nanos(&m.nanos);
    let milli = (nanos + NANOS_PER_MILLI / 2) / NANOS_PER_MILLI;
    let units = milli / 1000;
    let frac = (milli % 1000).abs();
    match currency_symbol(&m.currency) {
        Some(s) => format!("{s}{units}.{frac:03}"),
        None => format!("{} {units}.{frac:03}", m.currency),
    }
}

/// Nanos (decimal string) -> cents, rounded half up; never a float.
fn cents(m: &Money) -> i128 {
    (parse_nanos(&m.nanos) + 5_000_000) / 10_000_000
}

/// `$4.12`, `€4.12`, else `XYZ 4.12`: a session total at cents (a ballpark gauge), rounded half up.
pub fn format_cents(m: &Money) -> String {
    let c = cents(m);
    let units = c / 100;
    let frac = (c % 100).abs();
    match currency_symbol(&m.currency) {
        Some(s) => format!("{s}{units}.{frac:02}"),
        None => format!("{} {units}.{frac:02}", m.currency),
    }
}

/// `format_cents` split into `(prefix, value)`: symbol (or `XYZ `) and exact two-decimal units.
pub fn money_parts(m: &Money) -> (String, f64) {
    let prefix = match currency_symbol(&m.currency) {
        Some(s) => s.to_owned(),
        None => format!("{} ", m.currency),
    };
    (prefix, cents(m) as f64 / 100.0)
}

/// 51 §6.2 display strings. Returned money and estimates never appear in one string.
pub fn cost_lines(b: &CostBucket) -> (String, Option<String>) {
    if b.dispatched == 0 {
        return ("Returned cost —".to_owned(), None);
    }
    let returned = if b.returned.is_empty() {
        "—".to_owned()
    } else {
        b.returned
            .iter()
            .map(format_money)
            .collect::<Vec<_>>()
            .join(" + ")
    };
    let primary = if b.unavailable > 0 {
        format!("Returned cost {returned} · {} unavailable", b.unavailable)
    } else {
        format!("Returned cost {returned}")
    };
    if b.estimated_for_unavailable.is_empty() {
        return (primary, None);
    }
    let est = b
        .estimated_for_unavailable
        .iter()
        .map(|m| format!("~{}", format_money(m)))
        .collect::<Vec<_>>()
        .join(" + ");
    (primary, Some(format!("Estimated {est}")))
}

/// The terms of a bucket: returned money and the estimate. A known-zero returned entry is dropped
/// when an estimate or unavailable calls exist, so it never reads as the whole cost.
fn cost_parts(b: &CostBucket) -> (Vec<&Money>, Vec<&Money>) {
    let estimated: Vec<&Money> = b.estimated_for_unavailable.iter().collect();
    let hide_zero = !estimated.is_empty() || b.unavailable > 0;
    let returned: Vec<&Money> = b
        .returned
        .iter()
        .filter(|m| !hide_zero || parse_nanos(&m.nanos) != 0)
        .collect();
    (returned, estimated)
}

/// A session's cost as ONE figure: returned plus estimated money of every bucket summed; `approx`
/// when any part is an estimate. `None` when nothing is priced or the parts span currencies.
pub fn cost_total(buckets: &[&CostBucket]) -> Option<(Money, bool)> {
    let mut parts: Vec<(&Money, bool)> = Vec::new();
    for b in buckets {
        let (returned, estimated) = cost_parts(b);
        for m in returned {
            parts.push((m, false));
        }
        for m in estimated {
            parts.push((m, true));
        }
    }
    let currency = parts.first()?.0.currency.clone();
    if parts.iter().any(|(m, _)| m.currency != currency) {
        return None;
    }
    let nanos: i128 = parts.iter().map(|(m, _)| parse_nanos(&m.nanos)).sum();
    let approx = parts.iter().any(|(_, est)| *est);
    Some((
        Money {
            currency,
            nanos: nanos.to_string(),
        },
        approx,
    ))
}

/// The buckets' total as one string: `$4.12`, `~$4.12` when part of it is estimated, `—` when
/// nothing is priced. Mixed currencies keep the split (`€0.500 + ~$0.023`).
pub fn cost_short(buckets: &[&CostBucket]) -> String {
    if let Some((money, approx)) = cost_total(buckets) {
        return if approx {
            format!("~{}", format_cents(&money))
        } else {
            format_cents(&money)
        };
    }
    let mut terms: Vec<String> = Vec::new();
    for b in buckets {
        let (returned, estimated) = cost_parts(b);
        for m in returned {
            terms.push(format_money(m));
        }
        for m in estimated {
            terms.push(format!("~{}", format_money(m)));
        }
    }
    if terms.is_empty() {
        "—".to_owned()
    } else {
        terms.join(" + ")
    }
}

/// The tooltip beside `cost_short`: says why a `~` is there; mixed currencies keep `cost_lines`;
/// else `None`.
pub fn cost_title(b: &CostBucket) -> Option<String> {
    if let Some((_, approx)) = cost_total(&[b]) {
        return approx.then(|| "Approximate: part of this cost is estimated".to_owned());
    }
    let (returned, _) = cost_parts(b);
    if returned.is_empty() && b.estimated_for_unavailable.is_empty() {
        return None;
    }
    let (primary, secondary) = cost_lines(b);
    Some(match secondary {
        Some(sec) => format!("{primary}\n{sec}"),
        None => primary,
    })
}

/// The composer strip's cost: one ballpark figure, `~` always (it is a glance, the dialog has the
/// exact sum). Whole units from 1 up (`1.62` -> `~$2`, `44.09` -> `~$44`), cents only below
/// (`~$0.38`).
pub fn cost_ballpark(value: f64, prefix: &str) -> String {
    if value >= 1.0 {
        format!("~{prefix}{}", value.round() as i64)
    } else {
        format!("~{prefix}{value:.2}")
    }
}

/// `cost_ballpark` of a `session_cost` bucket, with the exact total for the tooltip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostGlance {
    pub short: String,
    pub exact: String,
}

pub fn cost_glance(bucket: &CostBucket) -> Option<CostGlance> {
    let (money, approx) = cost_total(&[bucket])?;
    let (prefix, value) = money_parts(&money);
    let exact = format!("{}{prefix}{value:.2}", if approx { "~" } else { "" });
    Some(CostGlance {
        short: cost_ballpark(value, &prefix),
        exact,
    })
}

/// Decimal bytes, matching `lib/files.ts` `fmtBytes`: `84 kB`, `1.2 MB`, `312 B`, `4.7 GB`.
pub fn fmt_bytes(n: u64) -> String {
    let f = n as f64;
    if f < 1e3 {
        format!("{n} B")
    } else if f < 1e6 {
        if f < 1e4 {
            format!("{:.1} kB", f / 1e3)
        } else {
            format!("{:.0} kB", f / 1e3)
        }
    } else if f < 1e9 {
        format!("{:.1} MB", f / 1e6)
    } else {
        format!("{:.1} GB", f / 1e9)
    }
}

/// `9 s ago`, `4 min ago`, `3 h ago`, `2 d ago`; `just now` under 5 s; future instants read `in …`.
pub fn ago(ms: u64, now_ms: u64) -> String {
    let diff_s = ((now_ms as i128 - ms as i128) as f64 / 1000.0).round() as i64;
    let a = diff_s.abs();
    if a < 5 {
        return "just now".to_owned();
    }
    let t = if a < 60 {
        format!("{a} s")
    } else if a < 3600 {
        format!("{} min", ((a as f64) / 60.0).round() as i64)
    } else if a < 86_400 {
        format!("{} h", ((a as f64) / 3600.0).round() as i64)
    } else {
        format!("{} d", ((a as f64) / 86_400.0).round() as i64)
    };
    if diff_s >= 0 {
        format!("{t} ago")
    } else {
        format!("in {t}")
    }
}

/// `16:40` today, `Thu 09:00` within a week, `12 Nov` later (UTC civil calculation without external
/// chrono dependency).
pub fn when(ms: u64, now_ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let now_secs = (now_ms / 1000) as i64;
    let day = secs.div_euclid(86_400);
    let now_day = now_secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let hh = tod / 3600;
    let mm = (tod % 3600) / 60;
    let hm = format!("{hh:02}:{mm:02}");
    if day == now_day {
        return hm;
    }
    if (secs - now_secs).abs() < 6 * 86_400 {
        // 1970-01-01 was Thursday (index 4 where Sun=0).
        const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let wd = WD[(day + 4).rem_euclid(7) as usize];
        return format!("{wd} {hm}");
    }
    let (_, m, d) = civil_from_days(day);
    const MO: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!("{d} {}", MO[(m - 1) as usize])
}

/// Howard Hinnant's civil date from Unix day count.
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

/// Current wall-clock Unix milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
