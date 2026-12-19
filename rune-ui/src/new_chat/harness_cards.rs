//! Utilities from `components/chat/HarnessCards.tsx` used by `NewChatPane`.

/// Shortens `/home/<user>/...` and `/Users/<user>/...` to `~/...` (or `~` when exact).
/// Mirrors `tilde` in `crates/desktop/ui/src/components/chat/HarnessCards.tsx`:
/// `path.replace(/^\/(?:home|Users)\/[^/]+(?=\/|$)/, '~')`.
pub fn tilde(path: &str) -> String {
    let rest = if let Some(r) = path.strip_prefix("/home/") {
        r
    } else if let Some(r) = path.strip_prefix("/Users/") {
        r
    } else {
        return path.to_owned();
    };

    if rest.is_empty() || rest.starts_with('/') {
        return path.to_owned();
    }

    match rest.find('/') {
        Some(slash) => {
            let mut out = String::with_capacity(1 + rest.len() - slash);
            out.push('~');
            out.push_str(&rest[slash..]);
            out
        }
        None => "~".to_owned(),
    }
}
