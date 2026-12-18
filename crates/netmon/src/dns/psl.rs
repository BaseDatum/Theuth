//! Registrable domain ("eTLD+1") from the Public Suffix List, via the `psl` crate (MIT OR Apache-2.0; the list
//! itself is MPL-2.0 data compiled into the crate, which is fine as runtime data for AGPL-3.0-or-later theuth).

/// The registrable domain of `name` (`a.b.example.co.uk` → `example.co.uk`), lower-cased, without the trailing
/// dot. Names that are a public suffix themselves, single labels and anything the list cannot split come back
/// unchanged (lower-cased), so the result is always usable as a grouping key.
pub fn registrable_domain(name: &str) -> String {
    let n = normalise(name);
    match psl::domain_str(&n) {
        Some(d) => d.to_owned(),
        None => n,
    }
}

/// Whether `name`'s suffix is on the Public Suffix List (`.com`, `.co.uk`, `github.io`) rather than unknown
/// (`.lan`, `.internal`, `.local`): only such names are "public" for the rebinding check.
pub fn has_public_suffix(name: &str) -> bool {
    let n = normalise(name);
    n.contains('.') && psl::suffix(n.as_bytes()).is_some_and(|s| s.is_known())
}

/// The leftmost label of the registrable domain (`example` for `www.example.co.uk`): what DGA scoring looks at.
pub fn registrable_label(name: &str) -> String {
    let reg = registrable_domain(name);
    reg.split('.').next().unwrap_or_default().to_owned()
}

fn normalise(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrable_domains_follow_the_public_suffix_list() {
        assert_eq!(registrable_domain("a.b.Example.co.uk."), "example.co.uk");
        assert_eq!(registrable_domain("www.google.com"), "google.com");
        assert_eq!(registrable_domain("x.y.github.io"), "y.github.io");
        assert_eq!(registrable_domain("com"), "com");
        assert_eq!(registrable_domain("localhost"), "localhost");
        assert_eq!(registrable_label("cdn.kxjwqpzrtmvb.net"), "kxjwqpzrtmvb");
        assert!(has_public_suffix("www.example.com"));
        assert!(!has_public_suffix("printer.lan"));
        assert!(!has_public_suffix("host.internal"));
    }
}
