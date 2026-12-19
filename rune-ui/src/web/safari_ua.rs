//! Safari user-agent resolution for `WebSandbox::Browser` on macOS.
//!
//! Ported from `crates/desktop/src/web_rules.rs` (`safari` module): WKWebView's default user agent
//! omits `Version/x Safari/y`, causing sites like Slack, Google Meet, Teams, and banks to reject
//! the browser. Reads Safari's `Info.plist` once on a background thread at startup so the UI
//! thread never performs blocking disk IO.

#[cfg(target_os = "macos")]
use std::sync::OnceLock;

#[cfg(target_os = "macos")]
const FALLBACK_VERSION: &str = "18.0";

#[cfg(target_os = "macos")]
const INFO_PLISTS: [&str; 2] = [
    "/System/Cryptexes/App/System/Applications/Safari.app/Contents/Info.plist",
    "/Applications/Safari.app/Contents/Info.plist",
];

#[cfg(target_os = "macos")]
static CACHED_UA: OnceLock<String> = OnceLock::new();

/// Kick off a one-shot background read of Safari's `Info.plist` on macOS (non-blocking).
pub fn prewarm() {
    #[cfg(target_os = "macos")]
    {
        if CACHED_UA.get().is_some() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("theuth-safari-ua".into())
            .spawn(|| {
                let version = INFO_PLISTS
                    .iter()
                    .find_map(|path| std::fs::read_to_string(path).ok())
                    .and_then(|plist| version_from_plist(&plist));
                let _ = CACHED_UA.set(format_user_agent(version.as_deref()));
            });
    }
}

/// Return the macOS Safari user-agent string for `WebSandbox::Browser` (or `None` on other OSes,
/// where WebView2 / WebKitGTK keep their default UA).
pub fn browser_user_agent() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(ua) = CACHED_UA.get() {
            return Some(ua.clone());
        }
        Some(format_user_agent(None))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn version_from_plist(plist: &str) -> Option<String> {
    const KEY: &str = "<key>CFBundleShortVersionString</key>";
    let after = plist[plist.find(KEY)? + KEY.len()..].trim_start();
    let value = after.strip_prefix("<string>")?;
    let version = &value[..value.find("</string>")?];
    valid_version(version).then(|| version.to_owned())
}

#[cfg(target_os = "macos")]
fn valid_version(v: &str) -> bool {
    v.len() <= 16
        && v.split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(target_os = "macos")]
fn format_user_agent(version: Option<&str>) -> String {
    let v = version
        .filter(|v| valid_version(v))
        .unwrap_or(FALLBACK_VERSION);
    format!(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/{v} Safari/605.1.15"
    )
}
