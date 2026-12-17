//! Where the Microsoft 365 sign-in webview may take a token from, and where it may go (ported from
//! opencalendarcompanion `M365Origins.cs`, MIT).
//!
//! A captured `Authorization` header is ours only when both ends are known: the top-level page is a known
//! Outlook origin (which means something only because [`may_navigate`] pins the page, `mod.rs`), and the
//! request is addressed to a known Outlook, Graph or Teams presence host. Nothing is read while the
//! document is a sign-in page.
//!
//! Host matching is exact host or a dot-anchored subdomain, https only: `mail.outlook.office.com` is
//! Outlook, `outlook.office.com.evil.test`, `notoutlook.office.com` and `outlook.office.com@evil.test`
//! (userinfo, real host `evil.test`) are not. `url::Url` lowercases scheme and host.

use tauri::Url;

use super::{Resource, Site};

/// The hosts of one Microsoft cloud (commercial only today, [`CLOUDS`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Cloud {
    pub name: &'static str,
    /// Outlook on the web entry points (all current host names).
    pub outlook: &'static [&'static str],
    /// Microsoft sign-in hosts: the webview must reach them or MFA, consent and conditional access never
    /// finish. Allowed to load, never trusted for tokens.
    pub sign_in: &'static [&'static str],
    /// Called by name: Graph is not same-origin with Outlook.
    pub graph: &'static [&'static str],
    /// Teams presence.
    pub presence: &'static [&'static str],
    /// Teams on the web entry points (new Teams lives on `teams.cloud.microsoft`, the old host redirects).
    pub teams: &'static [&'static str],
    /// Substrate: the Teams page's search and working-set calls (crates/m365/TEAMS-TOKENS.md §3).
    pub substrate: &'static [&'static str],
}

pub(crate) const COMMERCIAL: Cloud = Cloud {
    name: "commercial",
    outlook: &[
        "outlook.office.com",
        "outlook.office365.com",
        "outlook.cloud.microsoft",
    ],
    sign_in: &[
        "login.microsoftonline.com",
        "login.windows.net",
        "login.microsoft.com",
        "guest.login.microsoft.com",
        "account.live.com",
    ],
    graph: &["graph.microsoft.com"],
    presence: &["presence.teams.microsoft.com"],
    teams: &["teams.cloud.microsoft", "teams.microsoft.com"],
    substrate: &["substrate.office.com"],
};

/// The clouds the engine's Graph and Outlook clients can call: commercial (and GCC) only, by decision
/// (crates/m365/CONTRACT.md §2). [`unsupported`] names the others so they fail with a reason.
pub(crate) const CLOUDS: &[&Cloud] = &[&COMMERCIAL];

/// Hosts of services m365 tools cannot use, with the sentence the user reads. A top-level page on one
/// of them ends every wait at once instead of timing out.
const UNSUPPORTED: &[(&[&str], &str)] = &[
    (
        &["mcas.ms", "mcas-gov.us", "mcas.cn"],
        "Your organisation routes Outlook on the web through a Microsoft Defender for Cloud Apps session proxy (*.mcas.ms); theuth's Microsoft 365 tools cannot work through it.",
    ),
    (
        &[
            "office365.us",
            "webmail.apps.mil",
            "login.microsoftonline.us",
        ],
        "This account is in a US Government Microsoft 365 cloud (GCC High or DoD); theuth's Microsoft 365 tools support the commercial cloud only.",
    ),
    (
        &[
            "outlook.cn",
            "login.partner.microsoftonline.cn",
            "login.chinacloudapi.cn",
        ],
        "This account is in Microsoft 365 operated by 21Vianet (China); theuth's Microsoft 365 tools support the commercial cloud only.",
    ),
    (
        &["outlook.live.com"],
        "This is a personal Microsoft account (Outlook.com); theuth's Microsoft 365 tools need a work or school account.",
    ),
];

/// Why a top-level page at `url` means m365 tools cannot work, if it does.
pub(crate) fn unsupported(url: &Url) -> Option<&'static str> {
    UNSUPPORTED
        .iter()
        .find(|(hosts, _)| on(url, hosts))
        .map(|(_, why)| *why)
}

/// The well-known first-party application ids that stand for our resources in `aud`.
const AUDIENCE_IDS: &[(&str, Resource)] = &[
    ("00000003-0000-0000-c000-000000000000", Resource::Graph),
    ("00000002-0000-0ff1-ce00-000000000000", Resource::Outlook),
];

impl Cloud {
    /// The cloud whose Outlook hosts serve `owa`, if any.
    pub(crate) fn for_owa(owa: &Url) -> Option<&'static Cloud> {
        CLOUDS.iter().copied().find(|c| on(owa, c.outlook))
    }

    fn resources(&self) -> [(Resource, &'static [&'static str]); 3] {
        [
            (Resource::Outlook, self.outlook),
            (Resource::Graph, self.graph),
            (Resource::Presence, self.presence),
        ]
    }

    /// A Microsoft sign-in host (allowed to load, never a token source).
    pub(crate) fn is_sign_in(&self, url: &Url) -> bool {
        on(url, self.sign_in)
    }

    /// The hosts of `site`'s own pages: the only page origins its tokens are read on.
    pub(crate) fn pages(&self, site: Site) -> &'static [&'static str] {
        match site {
            Site::Outlook => self.outlook,
            Site::Teams => self.teams,
        }
    }

    /// A page of `site` itself (not a sign-in page).
    pub(crate) fn is_page(&self, site: Site, url: &Url) -> bool {
        on(url, self.pages(site))
    }

    /// What a sign-in webview may load in its top frame without further reason: Outlook, Teams,
    /// Microsoft sign-in, or `about:` (we navigate to `about:blank` ourselves to release a page's
    /// memory). Every other scheme is refused.
    pub(crate) fn may_navigate(&self, url: &Url) -> bool {
        url.scheme() == "about"
            || on(url, self.outlook)
            || on(url, self.teams)
            || on(url, self.sign_in)
    }

    /// The resource a bearer token sent to `request` from `site`'s window is for, or `None` when it is
    /// not ours. Both ends must be known: the page must be one of `site`'s own pages and the request must
    /// go to a host of a resource that site serves (Outlook: Outlook, Graph, presence; Teams: Substrate,
    /// chosen by host, not by audience). Outlook page and request need not be the same host (Outlook is
    /// mid-migration between its host names).
    pub(crate) fn classify(&self, site: Site, request: &Url, page: &Url) -> Option<Resource> {
        if !on(page, self.pages(site)) {
            return None;
        }
        if site == Site::Teams {
            return on(request, self.substrate).then_some(Resource::Teams);
        }
        if on(request, self.graph) {
            Some(Resource::Graph)
        } else if on(request, self.presence) {
            Some(Resource::Presence)
        } else if on(request, self.outlook) {
            Some(Resource::Outlook)
        } else {
            None
        }
    }

    /// The Outlook REST authority (`https://host[:port]`) to call with an Outlook token, or `None` when
    /// the page or the request is not a known Outlook origin.
    pub(crate) fn api_base_for(&self, request: &Url, page: &Url) -> Option<String> {
        (on(page, self.outlook) && on(request, self.outlook))
            .then(|| request.origin().ascii_serialization())
    }

    /// Judge URL-shaped audiences; anything else is [`AudienceMatch::Unknown`]. One matching audience wins.
    pub(crate) fn audience_for(&self, resource: Resource, audiences: &[String]) -> AudienceMatch {
        let mut verdict = AudienceMatch::Unknown;
        if resource == Resource::Teams {
            // Substrate tokens carry several audiences, `outlook.office.com/search` among them: chosen by
            // request host only (TEAMS-TOKENS.md §3).
            return verdict;
        }
        for aud in audiences {
            if let Some((_, named)) = AUDIENCE_IDS
                .iter()
                .find(|(id, _)| aud.eq_ignore_ascii_case(id))
            {
                if *named == resource {
                    return AudienceMatch::Matches;
                }
                verdict = AudienceMatch::Contradicts;
                continue;
            }
            let Ok(url) = Url::parse(aud) else { continue };
            if !matches!(url.scheme(), "http" | "https") {
                continue;
            }
            for (name, hosts) in self.resources() {
                if !on(&url, hosts) {
                    continue;
                }
                if name == resource {
                    return AudienceMatch::Matches;
                }
                verdict = AudienceMatch::Contradicts;
            }
        }
        verdict
    }

    /// WebView2 `AddWebResourceRequestedFilter` patterns, anchored to the hosts above (bare and subdomain,
    /// wildcard in front of a dot) and to the Outlook paths that carry a token we use; Graph and presence
    /// are called by name, so their whole host is theirs.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn capture_filters(&self, site: Site) -> Vec<String> {
        let mut filters = Vec::new();
        if site == Site::Teams {
            for host in self.substrate {
                filters.push(format!("https://{host}/*"));
                filters.push(format!("https://*.{host}/*"));
            }
            return filters;
        }
        for host in self.outlook {
            for path in ["/owa/service.svc*", "/api/v2.0/*", "/search/api/*"] {
                filters.push(format!("https://{host}{path}"));
                filters.push(format!("https://*.{host}{path}"));
            }
        }
        for host in self.graph.iter().chain(self.presence) {
            filters.push(format!("https://{host}/*"));
            filters.push(format!("https://*.{host}/*"));
        }
        filters
    }
}

/// Exact host or a subdomain of one of `hosts`; https only.
pub(crate) fn on(url: &Url, hosts: &[&str]) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    hosts.iter().any(|h| {
        host == *h
            || (host.len() > h.len()
                && host.ends_with(h)
                && host.as_bytes()[host.len() - h.len() - 1] == b'.')
    })
}

/// How well a token's audience fits the resource it would be used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AudienceMatch {
    /// An audience names the resource asked for.
    Matches,
    /// An audience names a different one of our resources (and none names this one).
    Contradicts,
    /// No URL-shaped audience we know: most Microsoft audiences are service ids, so this is the usual answer.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &Cloud = &COMMERCIAL;

    const OUTLOOK_PAGE: &str = "https://outlook.office.com/calendar/view/day";

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn takes_outlook_tokens_from_an_outlook_page() {
        for url in [
            "https://outlook.office.com/api/v2.0/me/calendarview",
            "https://outlook.office.com/search/api/v1/suggestions",
            "https://outlook.office.com/PeopleGraphVx/v1.0/people/SMTP:a@b.test/fetchResizedPhoto/$value",
        ] {
            assert_eq!(
                C.classify(Site::Outlook, &u(url), &u(OUTLOOK_PAGE)),
                Some(Resource::Outlook),
                "{url}"
            );
        }
    }

    #[test]
    fn takes_graph_and_presence_tokens_by_host_while_outlook_is_loaded() {
        let page = u(OUTLOOK_PAGE);
        assert_eq!(
            C.classify(
                Site::Outlook,
                &u("https://graph.microsoft.com/v1.0/me"),
                &page
            ),
            Some(Resource::Graph)
        );
        assert_eq!(
            C.classify(
                Site::Outlook,
                &u("https://presence.teams.microsoft.com/v1/me/presence"),
                &page
            ),
            Some(Resource::Presence)
        );
    }

    #[test]
    fn accepts_the_known_outlook_hosts_together_during_the_migration() {
        for (page, request) in [
            (
                "https://outlook.office.com/calendar/view/day",
                "https://outlook.cloud.microsoft/api/v2.0/me",
            ),
            (
                "https://outlook.cloud.microsoft/people/",
                "https://outlook.office365.com/api/v2.0/me",
            ),
        ] {
            assert_eq!(
                C.classify(Site::Outlook, &u(request), &u(page)),
                Some(Resource::Outlook)
            );
        }
    }

    #[test]
    fn reads_nothing_while_a_document_we_did_not_pin_is_loaded() {
        for page in [
            "https://login.microsoftonline.com/common/oauth2/authorize",
            "https://login.windows.net/tenant/oauth2/authorize",
            "about:blank",
            "https://evil.test/phishing",
        ] {
            let p = u(page);
            assert_eq!(
                C.classify(
                    Site::Outlook,
                    &u("https://outlook.office.com/api/v2.0/me"),
                    &p
                ),
                None,
                "{page}"
            );
            assert_eq!(
                C.classify(Site::Outlook, &u("https://graph.microsoft.com/v1.0/me"), &p),
                None,
                "{page}"
            );
            assert_eq!(
                C.api_base_for(&u("https://outlook.office.com/api/v2.0/me"), &p),
                None,
                "{page}"
            );
        }
    }

    #[test]
    fn ignores_tokens_addressed_to_any_other_origin() {
        for url in [
            "https://outlook.office.com.evil.test/api",
            "https://notoutlook.office.com/api",
            "https://outlook.office.com@evil.test/api",
            "https://evil.test/?next=https://outlook.office.com/api/v2.0/me",
            "http://outlook.office.com/api/v2.0/me",
            "https://graph.microsoft.com.evil.test/v1.0/me",
            "https://evil.test/presence.teams.microsoft.com",
        ] {
            assert_eq!(
                C.classify(Site::Outlook, &u(url), &u(OUTLOOK_PAGE)),
                None,
                "{url}"
            );
        }
    }

    #[test]
    fn userinfo_on_the_page_is_not_the_host_either() {
        assert_eq!(
            C.classify(
                Site::Outlook,
                &u("https://graph.microsoft.com/v1.0/me"),
                &u("https://outlook.office.com@evil.test/mail/")
            ),
            None
        );
        assert!(!C.may_navigate(&u("https://outlook.office.com@evil.test/mail/")));
        assert!(!C.may_navigate(&u("https://login.microsoftonline.com@evil.test/")));
    }

    #[test]
    fn api_base_is_the_origin_without_path_or_query() {
        assert_eq!(
            C.api_base_for(
                &u("https://outlook.office.com/api/v2.0/me/calendarview?startDateTime=2026-05-04T00:00:00"),
                &u(OUTLOOK_PAGE)
            )
            .as_deref(),
            Some("https://outlook.office.com")
        );
    }

    #[test]
    fn sign_in_window_navigates_only_where_we_allow_it() {
        for (url, allowed) in [
            ("https://outlook.office.com/calendar/view/day", true),
            ("https://outlook.office365.com/people/", true),
            ("https://outlook.cloud.microsoft/calendar/view/day", true),
            (
                "https://login.microsoftonline.com/common/oauth2/authorize",
                true,
            ),
            ("https://login.windows.net/common/oauth2/authorize", true),
            ("https://login.microsoftonline.com/tenant-id/saml2", true),
            ("about:blank", true),
            ("https://evil.test/", false),
            ("https://outlook.office.com.evil.test/", false),
            ("https://login.microsoftonline.com.evil.test/", false),
            ("http://outlook.office.com/calendar/", false),
            ("file:///C:/Users/you/x.html", false),
            ("data:text/html,<script>alert(1)</script>", false),
            ("javascript:alert(1)", false),
        ] {
            assert_eq!(C.may_navigate(&u(url)), allowed, "{url}");
        }
    }

    #[test]
    fn schemes_and_hosts_are_compared_without_case() {
        assert!(C.may_navigate(&u("HTTPS://Outlook.Office.com/calendar/")));
        assert_eq!(
            C.classify(
                Site::Outlook,
                &u("HTTPS://OUTLOOK.office.com/api/v2.0/me"),
                &u(OUTLOOK_PAGE)
            ),
            Some(Resource::Outlook)
        );
    }

    #[test]
    fn recognises_a_url_audience_named_for_the_resource() {
        for (r, aud) in [
            (Resource::Outlook, "https://outlook.office.com"),
            (Resource::Outlook, "https://outlook.cloud.microsoft"),
            (Resource::Graph, "https://graph.microsoft.com"),
            (Resource::Presence, "https://presence.teams.microsoft.com"),
        ] {
            assert_eq!(
                C.audience_for(r, &[aud.into()]),
                AudienceMatch::Matches,
                "{aud}"
            );
        }
    }

    #[test]
    fn spots_a_url_audience_named_for_another_resource() {
        for (r, aud) in [
            (Resource::Outlook, "https://graph.microsoft.com"),
            (Resource::Graph, "https://outlook.office.com"),
            (Resource::Graph, "https://presence.teams.microsoft.com"),
        ] {
            assert_eq!(
                C.audience_for(r, &[aud.into()]),
                AudienceMatch::Contradicts,
                "{aud}"
            );
        }
    }

    #[test]
    fn one_matching_audience_outweighs_others() {
        assert_eq!(
            C.audience_for(
                Resource::Outlook,
                &[
                    "https://graph.microsoft.com".into(),
                    "https://outlook.office.com".into()
                ]
            ),
            AudienceMatch::Matches
        );
    }

    #[test]
    fn says_unknown_rather_than_guessing() {
        assert_eq!(
            C.audience_for(Resource::Outlook, &[]),
            AudienceMatch::Unknown
        );
        assert_eq!(
            C.audience_for(
                Resource::Outlook,
                &["00000004-0000-0ff1-ce00-000000000000".into()]
            ),
            AudienceMatch::Unknown
        );
        assert_eq!(
            C.audience_for(
                Resource::Outlook,
                &["https://some-service.we-do-not-model.test".into()]
            ),
            AudienceMatch::Unknown
        );
    }

    #[test]
    fn capture_filters_stay_anchored_to_the_allowlists() {
        let filters = C.capture_filters(Site::Outlook);
        assert!(filters.contains(&"https://graph.microsoft.com/*".to_string()));
        assert!(filters.contains(&"https://*.outlook.office.com/owa/service.svc*".to_string()));
        for f in &filters {
            let rest = f.strip_prefix("https://").expect("https only");
            let host = rest.split('/').next().unwrap().trim_start_matches("*.");
            assert!(
                C.outlook.contains(&host) || C.graph.contains(&host) || C.presence.contains(&host),
                "{f} names a host outside the allowlists"
            );
        }
    }

    #[test]
    fn the_configured_outlook_url_picks_the_cloud() {
        assert_eq!(
            Cloud::for_owa(&u("https://outlook.office.com/mail/")),
            Some(&COMMERCIAL)
        );
        assert_eq!(
            Cloud::for_owa(&u("https://outlook.office365.us/mail/")),
            None
        );
        assert_eq!(
            Cloud::for_owa(&u("https://outlook.office.com.evil.test/mail/")),
            None
        );
        assert_eq!(Cloud::for_owa(&u("http://outlook.office.com/mail/")), None);
    }

    #[test]
    fn teams_tokens_come_from_a_teams_page_to_substrate_only() {
        let page = u("https://teams.cloud.microsoft/v2/");
        let substrate = u("https://substrate.office.com/search/api/v1/suggestions");
        assert_eq!(
            C.classify(Site::Teams, &substrate, &page),
            Some(Resource::Teams)
        );
        assert_eq!(
            C.classify(Site::Teams, &substrate, &u("https://teams.microsoft.com/")),
            Some(Resource::Teams)
        );
        // Not from an Outlook page, not Graph from a Teams page, not from a look-alike page.
        assert_eq!(
            C.classify(Site::Outlook, &substrate, &u(OUTLOOK_PAGE)),
            None
        );
        assert_eq!(
            C.classify(
                Site::Teams,
                &u("https://graph.microsoft.com/v1.0/me"),
                &page
            ),
            None
        );
        assert_eq!(
            C.classify(
                Site::Teams,
                &substrate,
                &u("https://teams.cloud.microsoft.evil.test/")
            ),
            None
        );
        assert_eq!(C.classify(Site::Teams, &substrate, &u(OUTLOOK_PAGE)), None);
        assert_eq!(
            C.classify(
                Site::Teams,
                &u("https://substrate.office.com.evil.test/x"),
                &page
            ),
            None
        );
        assert_eq!(
            C.audience_for(
                Resource::Teams,
                &["https://outlook.office.com/search".into()]
            ),
            AudienceMatch::Unknown
        );
        assert!(C.may_navigate(&u("https://teams.microsoft.com/v2/")));
        assert_eq!(
            C.capture_filters(Site::Teams),
            vec![
                "https://substrate.office.com/*",
                "https://*.substrate.office.com/*"
            ]
        );
    }

    #[test]
    fn audience_ids_count_like_their_urls() {
        let graph = ["00000003-0000-0000-C000-000000000000".to_owned()];
        assert_eq!(
            C.audience_for(Resource::Graph, &graph),
            AudienceMatch::Matches
        );
        assert_eq!(
            C.audience_for(Resource::Outlook, &graph),
            AudienceMatch::Contradicts
        );
        let exo = ["00000002-0000-0ff1-ce00-000000000000".to_owned()];
        assert_eq!(
            C.audience_for(Resource::Outlook, &exo),
            AudienceMatch::Matches
        );
        assert_eq!(
            C.audience_for(Resource::Graph, &exo),
            AudienceMatch::Contradicts
        );
    }

    #[test]
    fn unsupported_clouds_proxies_and_personal_accounts_are_named() {
        for url in [
            "https://outlook.office.com.mcas.ms/mail/",
            "https://outlook.office365.us/mail/",
            "https://login.microsoftonline.us/x",
            "https://partner.outlook.cn/owa/",
            "https://outlook.live.com/mail/",
        ] {
            assert!(unsupported(&u(url)).is_some(), "{url}");
        }
        for url in [
            "https://outlook.office.com/mail/",
            "https://login.microsoftonline.com/common/",
            "https://login.live.com/oauth20_authorize.srf",
            "https://account.live.com/",
            "https://evil-mcas.ms/",
        ] {
            assert_eq!(unsupported(&u(url)), None, "{url}");
        }
    }

    #[test]
    fn the_capability_grants_capture_to_exactly_the_outlook_hosts() {
        let cap: serde_json::Value =
            serde_json::from_str(include_str!("../../capabilities/m365.json")).unwrap();
        let mut urls: Vec<String> = cap["remote"]["urls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u.as_str().unwrap().to_owned())
            .collect();
        urls.sort();
        let mut want: Vec<String> = CLOUDS
            .iter()
            .flat_map(|c| c.outlook.iter().chain(c.teams))
            .flat_map(|h| [format!("https://{h}/*"), format!("https://*.{h}/*")])
            .collect();
        want.sort();
        assert_eq!(urls, want);
        assert_eq!(
            cap["windows"],
            serde_json::json!([Site::Outlook.label(), Site::Teams.label()])
        );
        assert_eq!(
            cap["permissions"],
            serde_json::json!(["m365:allow-capture"])
        );
    }
}
