//! Integration tests for Design 249 ENGINE lane:
//! - front-page link grammar & `clean_deck_id`
//! - `frontpage_record` validation, D13 retention, and record -> search -> get round-trips
//! - `article_read` against local wiremock fixtures (links, images, paywall, 404/410/login/timeout, cache, 2s pacer)
//! - revision `limits` and owner `set_limits`

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use runtime::SessionId;
use scrape::{ArticleStatus, Scrape, ScrapeConfig};
use tempfile::TempDir;
use web::fetch::Fetcher;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::article_cache::{ArticleCache, HostPacer};
use crate::article_read::ArticleReader;
use crate::frontpage::{
    FpFeedRef, FrontpageGetResult, FrontpageSearchQuery, FrontpageTarget,
    MAX_FRONTPAGE_RECORD_BYTES, RecordBriefInput, RecordEditionInput, RecordItemInput,
    RecordSentenceInput, RecordStoryInput, get_frontpage, parse_frontpage_ref, record_frontpage,
    search_frontpage,
};
use crate::model::{DeckInvokeLimits, ScriptMode};
use crate::store::DeckStore;
use crate::tools::clean_deck_id;

#[test]
fn link_grammar_and_clean_deck_id_cover_all_three_subpaths() {
    let deck = "fp7cq2mz9x4kd1rw8tbn3e6hya";
    let st = "st-8e41c0a2d7";
    let it = "it-5f0b9e13c2a47d68";

    assert_eq!(clean_deck_id(&format!("theuth://decks/{deck}#sec-1")), deck);
    assert_eq!(
        clean_deck_id(&format!("theuth://decks/{deck}/editions/41")),
        deck
    );
    assert_eq!(
        clean_deck_id(&format!("theuth://decks/{deck}/stories/{st}@41")),
        deck
    );
    assert_eq!(
        clean_deck_id(&format!("theuth://decks/{deck}/items/{it}")),
        deck
    );
    assert_eq!(clean_deck_id(&format!("/decks/{deck}/items/{it}")), deck);

    let p_ed = parse_frontpage_ref(&format!("theuth://decks/{deck}/editions/41")).unwrap();
    assert_eq!(p_ed.deck_id.as_deref(), Some(deck));
    assert_eq!(p_ed.target, FrontpageTarget::Edition { n: 41 });

    let p_st = parse_frontpage_ref(&format!("theuth://decks/{deck}/stories/{st}@41")).unwrap();
    assert_eq!(p_st.deck_id.as_deref(), Some(deck));
    assert_eq!(
        p_st.target,
        FrontpageTarget::Story {
            id: st.into(),
            edition: Some(41)
        }
    );

    // Attachment id form + route form + bare id form.
    let p_att = parse_frontpage_ref(&format!("{deck}/stories/{st}@41")).unwrap();
    assert_eq!(p_att, p_st);

    let p_route = parse_frontpage_ref(&format!("/decks/{deck}/items/{it}")).unwrap();
    assert_eq!(p_route.deck_id.as_deref(), Some(deck));
    assert_eq!(p_route.target, FrontpageTarget::Item { id: it.into() });

    let p_bare_st = parse_frontpage_ref(st).unwrap();
    assert_eq!(p_bare_st.deck_id, None);
    assert_eq!(
        p_bare_st.target,
        FrontpageTarget::Story {
            id: st.into(),
            edition: None
        }
    );

    let p_bare_it = parse_frontpage_ref(it).unwrap();
    assert_eq!(p_bare_it.deck_id, None);
    assert_eq!(p_bare_it.target, FrontpageTarget::Item { id: it.into() });

    // Invalid forms rejected.
    assert!(parse_frontpage_ref(&format!("theuth://decks/{deck}/editions/0")).is_none());
    assert!(parse_frontpage_ref(&format!("theuth://decks/{deck}/stories/st-short")).is_none());
    assert!(parse_frontpage_ref(&format!("theuth://decks/{deck}/items/it-xyz")).is_none());
    assert!(parse_frontpage_ref("https://example.org/decks/d/items/it-5f0b9e13c2a47d68").is_none());
}

#[tokio::test]
async fn frontpage_record_validation_and_search_get_roundtrip() {
    let dir = TempDir::new().unwrap();
    let store = DeckStore::open(dir.path()).await.unwrap();
    let deck_id = "fp7cq2mz9x4kd1rw8tbn3e6hya";
    let rec = store.ensure_deck(deck_id).await.unwrap();
    let other_sid = SessionId::new();
    tools::seat::set_deck_session(rec.session_id, deck_id);
    tools::seat::set_deck_session(other_sid, "other-deck");

    let item1 = RecordItemInput {
        id: "it-5f0b9e13c2a47d68".into(),
        feeds: vec![FpFeedRef {
            id: Some("f-orbit".into()),
            name: "Orbit Weekly".into(),
            url: "https://orbitweekly.example/feed.xml".into(),
        }],
        aliases: vec!["it-aaaa1111bbbb2222".into()],
        sources: Vec::new(),
        title: "Petrel upper stage returns to the pad after 41-minute flight".into(),
        link: "https://orbitweekly.example/petrel-flight?utm_source=rss".into(),
        summary:
            "Halcyon Launch says its Petrel upper stage returned intact after a 41-minute flight."
                .into(),
        summary_only: false,
        published: Some(Utc::now().to_rfc3339()),
        updated: None,
        first_seen: None,
    };
    let item2 = RecordItemInput {
        id: "it-91c2d3e4f5061728".into(),
        feeds: vec![FpFeedRef {
            id: Some("f-kestrel".into()),
            name: "Kestrel Science".into(),
            url: "https://kestrel.example/atom.xml".into(),
        }],
        aliases: Vec::new(),
        sources: Vec::new(),
        title: "Heat-shield inspection results still unreleased".into(),
        link: "https://kestrel.example/petrel-heatshield".into(),
        summary: "Kestrel Science notes the stage flew empty with no heat-shield data yet.".into(),
        summary_only: true,
        published: Some(Utc::now().to_rfc3339()),
        updated: None,
        first_seen: None,
    };
    let uncited_item = RecordItemInput {
        id: "it-7777888899990000".into(),
        feeds: vec![FpFeedRef {
            id: Some("f-harbor".into()),
            name: "Harbor Daily".into(),
            url: "https://harbordaily.example/local.rss".into(),
        }],
        aliases: Vec::new(),
        sources: Vec::new(),
        title: "Weekend road closures for bridge inspection".into(),
        link: "https://harbordaily.example/bridge".into(),
        summary: "City crews will inspect the north span on Saturday morning.".into(),
        summary_only: false,
        published: Some(Utc::now().to_rfc3339()),
        updated: None,
        first_seen: None,
    };

    // P1-6: reject non-http(s) link.
    let mut bad_link = item1.clone();
    bad_link.link = "javascript:alert(1)".into();
    assert!(
        record_frontpage(
            store.pool(),
            deck_id,
            Some(rec.session_id),
            &[bad_link],
            None,
            512
        )
        .await
        .is_err()
    );

    // P1-6: reject payload over 512 KiB.
    assert!(
        record_frontpage(
            store.pool(),
            deck_id,
            Some(rec.session_id),
            std::slice::from_ref(&item1),
            None,
            MAX_FRONTPAGE_RECORD_BYTES + 1,
        )
        .await
        .is_err()
    );

    // P1-6: reject call from any session other than deck's own.
    assert!(
        record_frontpage(
            store.pool(),
            deck_id,
            Some(other_sid),
            std::slice::from_ref(&item1),
            None,
            512,
        )
        .await
        .is_err()
    );

    // P1-6: reject citing an unknown item.
    let bad_ed = RecordEditionInput {
        n: 1,
        at: Utc::now().to_rfc3339(),
        model: Some("fake/haiku".into()),
        cost_usd: Some(0.03),
        lead: Some(RecordStoryInput {
            id: "st-8e41c0a2d7".into(),
            headline: "Petrel flies".into(),
            dek: None,
            sentences: vec![RecordSentenceInput {
                text: "Cites unknown item.".into(),
                items: vec!["it-deadbeefdeadbeef".into()],
            }],
            items: Vec::new(),
        }),
        stories: Vec::new(),
        briefs: Vec::new(),
        withheld: 0,
    };
    assert!(
        record_frontpage(
            store.pool(),
            deck_id,
            Some(rec.session_id),
            std::slice::from_ref(&item1),
            Some(&bad_ed),
            1024,
        )
        .await
        .is_err()
    );

    // Valid edition 1 recording.
    let ed1 = RecordEditionInput {
        n: 1,
        at: Utc::now().to_rfc3339(),
        model: Some("fake/haiku".into()),
        cost_usd: Some(0.031),
        lead: Some(RecordStoryInput {
            id: "st-8e41c0a2d7".into(),
            headline: "A reusable upper stage flies and lands for the first time".into(),
            dek: Some("Heat-shield wear has not been published.".into()),
            sentences: vec![
                RecordSentenceInput {
                    text: "Halcyon Launch says its Petrel upper stage returned after 41 minutes."
                        .into(),
                    items: vec![item1.id.clone()],
                },
                RecordSentenceInput {
                    text: "Kestrel Science notes the stage flew empty.".into(),
                    items: vec![item2.id.clone()],
                },
            ],
            items: vec![item1.id.clone(), item2.id.clone()],
        }),
        stories: Vec::new(),
        briefs: vec![RecordBriefInput {
            text: "Petrel flight brief.".into(),
            items: vec![item1.id.clone()],
        }],
        withheld: 1,
    };
    let receipt = record_frontpage(
        store.pool(),
        deck_id,
        Some(rec.session_id),
        &[item1.clone(), item2.clone(), uncited_item.clone()],
        Some(&ed1),
        2048,
    )
    .await
    .unwrap();
    assert_eq!(receipt.items_recorded, 3);
    assert_eq!(receipt.edition_recorded, Some(1));

    let mut readable = BTreeMap::new();
    readable.insert(deck_id.to_owned(), "My front page".to_owned());
    let mut all_known = HashSet::new();
    all_known.insert(deck_id.to_owned());
    all_known.insert("secret-deck".to_owned());

    // P3-1: search with no query lists newest first; query="Petrel" returns story + items.
    let all_rows = search_frontpage(
        store.pool(),
        None,
        &readable,
        &FrontpageSearchQuery::default(),
    )
    .await
    .unwrap();
    assert!(all_rows.total >= 4);
    assert_eq!(all_rows.kept_days, 90);

    let petrel = search_frontpage(
        store.pool(),
        None,
        &readable,
        &FrontpageSearchQuery {
            query: Some("Petrel".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(petrel.rows.iter().any(|r| r.kind == "story"));
    assert!(petrel.rows.iter().any(|r| r.kind == "item"));

    // Every returned row's `ref` resolves via `frontpage_get`.
    for row in &petrel.rows {
        let got = get_frontpage(store.pool(), None, &readable, &all_known, &row.ref_link)
            .await
            .unwrap();
        assert!(
            !matches!(got, FrontpageGetResult::Error { .. }),
            "row failed: {got:#?}"
        );
    }

    // `cited=false` returns only the uncited Harbor Daily item.
    let uncited = search_frontpage(
        store.pool(),
        None,
        &readable,
        &FrontpageSearchQuery {
            kind: Some("item".into()),
            cited: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(uncited.rows.len(), 1);
    assert!(uncited.rows[0].title.contains("bridge"));

    // P3-2: story@1 returns exact sentences, items, and history.
    let story = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        &format!("theuth://decks/{deck_id}/stories/st-8e41c0a2d7@1"),
    )
    .await
    .unwrap();
    match story {
        FrontpageGetResult::Story {
            headline,
            sentences,
            items,
            history,
            ..
        } => {
            assert_eq!(
                headline,
                "A reusable upper stage flies and lands for the first time"
            );
            assert_eq!(sentences.len(), 2);
            assert_eq!(sentences[0].items, vec![item1.id.clone()]);
            assert_eq!(items.len(), 2);
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].edition, 1);
        }
        other => panic!("expected Story, got {other:#?}"),
    }

    // Alias resolution sets `alias_of` and lists `cited_in`.
    let aliased = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        "it-aaaa1111bbbb2222",
    )
    .await
    .unwrap();
    match aliased {
        FrontpageGetResult::Item {
            ref_link,
            alias_of,
            cited_in,
            ..
        } => {
            assert_eq!(
                ref_link,
                format!("theuth://decks/{deck_id}/items/{}", item1.id)
            );
            assert_eq!(alias_of.as_deref(), Some(ref_link.as_str()));
            assert!(!cited_in.is_empty());
            assert_eq!(cited_in[0].edition, 1);
        }
        other => panic!("expected Item, got {other:#?}"),
    }

    // Unknown id -> `not_found`, unreadable known deck -> `forbidden`, neither raises.
    let nf = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        &format!("theuth://decks/{deck_id}/items/it-0000000000000000"),
    )
    .await
    .unwrap();
    assert!(matches!(nf, FrontpageGetResult::Error { ref status, .. } if status == "not_found"));

    let forb = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        "theuth://decks/secret-deck/editions/1",
    )
    .await
    .unwrap();
    assert!(matches!(forb, FrontpageGetResult::Error { ref status, .. } if status == "forbidden"));

    // Deleting deck deletes its front-page rows too.
    store.delete_deck_state(deck_id).await.unwrap();
    let after_del = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        &format!("theuth://decks/{deck_id}/editions/1"),
    )
    .await
    .unwrap();
    assert!(
        matches!(after_del, FrontpageGetResult::Error { ref status, .. } if status == "not_found")
    );

    tools::seat::clear_deck_session(rec.session_id);
    tools::seat::clear_deck_session(other_sid);
}

#[tokio::test]
async fn article_read_extracts_links_images_paywall_errors_and_uses_cache() {
    let srv = MockServer::start().await;

    let open_html = r#"<!doctype html><html lang="en"><head>
<title>Petrel Flies and Lands</title>
<meta name="author" content="Ada Vance">
<link rel="canonical" href="https://orbitweekly.example/petrel-flight">
</head><body>
<nav><a href="/">Home</a><a href="/about">About</a></nav>
<article>
<h1>Petrel Flies and Lands</h1>
<p>Halcyon Launch flew its Petrel upper stage to orbital velocity on Tuesday and returned it intact to the landing pad after 41 minutes. The company published the <a href="https://halcyon.example/flights/petrel-7">flight data summary</a> alongside a <a href="/notices/2026-1184">launch licence notice</a> confirming all trajectory limits were met during atmospheric reentry and powered touchdown.</p>
<figure><img src="/img/petrel-pad.jpg" alt="Petrel on the landing pad"><figcaption>Petrel standing on Pad B after recovery.</figcaption></figure>
</article>
<footer><a href="/privacy">Privacy</a></footer>
</body></html>"#;

    let paywalled_html = r#"<!doctype html><html lang="en"><head>
<title>Heat-Shield Inspection Unreleased</title>
<script type="application/ld+json">{"@type":"NewsArticle","isAccessibleForFree":false}</script>
</head><body><article><p>Subscribe to continue reading this report.</p></article></body></html>"#;

    Mock::given(method("GET"))
        .and(path("/open"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(open_html),
        )
        .expect(1) // second call MUST be served from cache!
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/paywalled"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(paywalled_html),
        )
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/gone"))
        .respond_with(ResponseTemplate::new(410))
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(
                    r#"<!doctype html><html><head><title>Sign in</title></head><body><h1>Sign in to continue</h1><form action="/login" method="post"><input type="email" name="email"><input type="password" name="password"><button>Sign in</button></form></body></html>"#,
                ),
        )
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/slow"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(3))
                .set_body_string("<html><body>too slow</body></html>"),
        )
        .mount(&srv)
        .await;

    let dir = TempDir::new().unwrap();
    let cache = ArticleCache::open(dir.path()).await.unwrap();
    let fetcher = Fetcher::new_with_timeouts(
        "theuth-test/1.0",
        2 * 1024 * 1024,
        5,
        Duration::from_secs(2),
        Duration::from_secs(1),
    )
    .unwrap()
    .allowing(vec![*srv.address()]);
    let scraper = Arc::new(Scrape::new(fetcher, ScrapeConfig::default()));
    let mut reader = ArticleReader::new(scraper, cache.clone());
    // Short pacer for fast fixture tests; we test the 2 s pacer directly below.
    reader.pacer = HostPacer::new(Duration::ZERO);
    reader.timeout = Duration::from_secs(1);

    let open_url = format!("{}/open", srv.uri());
    let binding = crate::frontpage::ResolvedItemBinding {
        deck_id: "fp-deck".into(),
        item_id: "it-5f0b9e13c2a47d68".into(),
        ref_link: "theuth://decks/fp-deck/items/it-5f0b9e13c2a47d68".into(),
        link: open_url.clone(),
        feed_name: "Orbit Weekly".into(),
        summary: "Feed summary fallback text.".into(),
    };

    // First read: live fetch -> ok, links with anchor text, images with caption.
    let r1 = reader
        .read_one(&open_url, Some(&binding), 20_000, 0, false, false)
        .await;
    assert_eq!(r1.status, ArticleStatus::Ok);
    assert!(!r1.cached);
    assert_eq!(r1.item.as_deref(), Some(binding.ref_link.as_str()));
    assert!(
        r1.links.iter().any(|l| l.text == "flight data summary"
            && l.url == "https://halcyon.example/flights/petrel-7")
    );
    assert!(
        r1.links
            .iter()
            .any(|l| l.text == "launch licence notice" && l.url.ends_with("/notices/2026-1184"))
    );
    // Nav/footer excluded.
    assert!(
        !r1.links
            .iter()
            .any(|l| l.text == "Privacy" || l.text == "Home")
    );
    assert_eq!(r1.images.len(), 1);
    assert_eq!(r1.images[0].alt, "Petrel on the landing pad");
    assert_eq!(
        r1.images[0].caption.as_deref(),
        Some("Petrel standing on Pad B after recovery.")
    );

    // Second read: served from cache (wiremock `expect(1)` proves zero second request!).
    let r2 = reader
        .read_one(&open_url, Some(&binding), 20_000, 0, false, false)
        .await;
    assert_eq!(r2.status, ArticleStatus::Ok);
    assert!(r2.cached);
    assert_eq!(r2.links, r1.links);

    // Cache badge visible via `badge_for_item`.
    let badge = cache
        .badge_for_item("fp-deck", "it-5f0b9e13c2a47d68", Some(&open_url))
        .await
        .unwrap()
        .expect("cached badge");
    assert_eq!(badge.status, ArticleStatus::Ok);

    // Paywalled article returns `paywalled` + feed summary fallback.
    let pw = reader
        .read_one(
            &format!("{}/paywalled", srv.uri()),
            Some(&binding),
            20_000,
            0,
            false,
            false,
        )
        .await;
    assert_eq!(pw.status, ArticleStatus::Paywalled);
    assert_eq!(
        pw.issue.as_deref(),
        Some("paywall: isAccessibleForFree=false")
    );
    let fb = pw.fallback.expect("paywall fallback");
    assert_eq!(fb.summary, "Feed summary fallback text.");
    assert_eq!(fb.from, "Orbit Weekly feed");

    // 404 -> not_found, 410 -> gone, stall -> timeout (none raises).
    let nf = reader
        .read_one(
            &format!("{}/missing", srv.uri()),
            None,
            20_000,
            0,
            false,
            false,
        )
        .await;
    assert_eq!(nf.status, ArticleStatus::NotFound);

    let gone = reader
        .read_one(
            &format!("{}/gone", srv.uri()),
            None,
            20_000,
            0,
            false,
            false,
        )
        .await;
    assert_eq!(gone.status, ArticleStatus::Gone);

    let login = reader
        .read_one(
            &format!("{}/login", srv.uri()),
            None,
            20_000,
            0,
            false,
            false,
        )
        .await;
    assert_eq!(login.status, ArticleStatus::Login);

    let to = reader
        .read_one(
            &format!("{}/slow", srv.uri()),
            None,
            20_000,
            0,
            false,
            false,
        )
        .await;
    assert_eq!(to.status, ArticleStatus::Timeout);

    // Deleting deck bindings leaves shared article entry intact.
    cache.delete_deck_bindings("fp-deck").await.unwrap();
    let key = web::feed::url_cache_key(&open_url);
    assert!(cache.get(&key).await.unwrap().is_some());
}

#[tokio::test]
async fn host_pacer_enforces_gap_per_host() {
    let pacer = HostPacer::new(Duration::from_millis(120));
    let t0 = Instant::now();
    pacer.wait("orbitweekly.example").await;
    // Different host is not blocked by the first host.
    pacer.wait("kestrel.example").await;
    assert!(t0.elapsed() < Duration::from_millis(80));
    // Same host waits for the gap.
    pacer.wait("orbitweekly.example").await;
    assert!(t0.elapsed() >= Duration::from_millis(100));
}

#[tokio::test]
async fn revision_limits_and_owner_override_work_without_rereview() {
    let dir = TempDir::new().unwrap();
    let store = DeckStore::open(dir.path()).await.unwrap();
    let deck_id = "fp-limits-deck";
    let rec = store.ensure_deck(deck_id).await.unwrap();

    // Default D6 limits when no revision/override is set.
    let def = rec.effective_limits(None);
    assert!((def.invoke_usd_per_day - 0.50).abs() < 1e-9);
    assert_eq!(def.invoke_calls_per_day, 60);

    // Propose with explicit limits (0.25 USD / 20 calls).
    let proposed = store
        .propose_script_with_limits(
            deck_id,
            "async def collect():\n    pass\n".into(),
            Vec::new(),
            Vec::new(),
            Some(DeckInvokeLimits {
                invoke_usd_per_day: 0.25,
                invoke_calls_per_day: 20,
            }),
            ScriptMode::Oneshot,
            Some(1800),
            None,
            "agent:test".into(),
            "front page limits".into(),
        )
        .await
        .unwrap();
    assert_eq!(
        proposed.revision.limits,
        Some(DeckInvokeLimits {
            invoke_usd_per_day: 0.25,
            invoke_calls_per_day: 20
        })
    );
    // Round-trip through SQLite preserves limits and verifies v=3 revision_sha256.
    let loaded = store
        .get_script_revision(deck_id, proposed.revision.rev)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.limits, proposed.revision.limits);

    // Owner `set_limits` overrides without creating a new script revision.
    let (updated, eff) = store
        .set_limits(deck_id, Some(1.50), Some(100))
        .await
        .unwrap();
    assert!((eff.invoke_usd_per_day - 1.50).abs() < 1e-9);
    assert_eq!(eff.invoke_calls_per_day, 100);
    assert_eq!(updated.effective_limits(Some(&loaded)), eff);
}

#[tokio::test]
async fn d13_retention_prunes_old_uncited_items_and_keeps_cited_ones() {
    let dir = TempDir::new().unwrap();
    let store = DeckStore::open(dir.path()).await.unwrap();
    let deck_id = "fp-retention-deck";
    let rec = store.ensure_deck(deck_id).await.unwrap();
    tools::seat::set_deck_session(rec.session_id, deck_id);

    let old_ts = (Utc::now() - chrono::Duration::days(120)).to_rfc3339();
    let fresh_ts = Utc::now().to_rfc3339();

    let old_uncited = RecordItemInput {
        id: "it-1111111111111111".into(),
        feeds: vec![FpFeedRef {
            id: None,
            name: "Archive".into(),
            url: "https://archive.example/rss".into(),
        }],
        aliases: Vec::new(),
        sources: Vec::new(),
        title: "Old uncited item".into(),
        link: "https://archive.example/old-uncited".into(),
        summary: "Should be pruned after 90 days.".into(),
        summary_only: false,
        published: Some(old_ts.clone()),
        updated: None,
        first_seen: Some(old_ts.clone()),
    };
    let old_but_cited = RecordItemInput {
        id: "it-2222222222222222".into(),
        feeds: vec![FpFeedRef {
            id: None,
            name: "Archive".into(),
            url: "https://archive.example/rss".into(),
        }],
        aliases: Vec::new(),
        sources: Vec::new(),
        title: "Old cited item".into(),
        link: "https://archive.example/old-cited".into(),
        summary: "Cited by a kept recent edition, so must be kept.".into(),
        summary_only: false,
        published: Some(old_ts.clone()),
        updated: None,
        first_seen: Some(old_ts),
    };
    let fresh_ed = RecordEditionInput {
        n: 1,
        at: fresh_ts,
        model: None,
        cost_usd: None,
        lead: Some(RecordStoryInput {
            id: "st-1234567890".into(),
            headline: "Kept edition citing old item".into(),
            dek: None,
            sentences: vec![RecordSentenceInput {
                text: "Referenced old item.".into(),
                items: vec![old_but_cited.id.clone()],
            }],
            items: vec![old_but_cited.id.clone()],
        }),
        stories: Vec::new(),
        briefs: Vec::new(),
        withheld: 0,
    };

    record_frontpage(
        store.pool(),
        deck_id,
        Some(rec.session_id),
        &[old_uncited.clone(), old_but_cited.clone()],
        Some(&fresh_ed),
        2048,
    )
    .await
    .unwrap();

    let mut readable = BTreeMap::new();
    readable.insert(deck_id.to_owned(), "Retention deck".to_owned());
    let all_known: HashSet<String> = readable.keys().cloned().collect();

    let pruned = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        &format!("theuth://decks/{deck_id}/items/{}", old_uncited.id),
    )
    .await
    .unwrap();
    assert!(
        matches!(pruned, FrontpageGetResult::Error { ref status, .. } if status == "not_found")
    );

    let kept = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        &format!("theuth://decks/{deck_id}/items/{}", old_but_cited.id),
    )
    .await
    .unwrap();
    assert!(matches!(kept, FrontpageGetResult::Item { .. }));

    tools::seat::clear_deck_session(rec.session_id);
}

#[cfg(feature = "inproc-monty")]
#[tokio::test]
async fn monty_deck_builtins_deck_spend_and_frontpage_record_roundtrip() {
    let _lock = crate::TEST_LOCK.lock().await;
    crate::evict_actor::<tools::ToolRegistry>(tools::REGISTRY_ACTOR).await;
    crate::evict_actor::<tools::Approval>(tools::APPROVAL_ACTOR).await;
    crate::evict_actor::<tools::AskUser>(tools::ASK_ACTOR).await;
    crate::evict_actor::<tools::Jobs>(tools::JOBS_ACTOR).await;

    let dir = TempDir::new().unwrap();
    let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let registry = tools::registry::start(&rt).await.unwrap();
    let store = DeckStore::open(dir.path()).await.unwrap();
    let deck_id = "fp-monty-deck";
    let rec = store.ensure_deck(deck_id).await.unwrap();
    tools::seat::set_deck_session(rec.session_id, deck_id);
    tools::seat::set_deck_invoke_limits(
        rec.session_id,
        DeckInvokeLimits {
            invoke_usd_per_day: 0.75,
            invoke_calls_per_day: 30,
        },
    );

    let code = r#"
async def collect():
    sp = deck_spend()
    res = frontpage_record(
        items=[{
            "id": "it-abcdef0123456789",
            "feeds": [{"name": "Orbit Weekly", "url": "https://orbitweekly.example/feed.xml"}],
            "title": "Monty built-in test story",
            "link": "https://orbitweekly.example/monty-story",
            "summary": "Recorded directly from a Monty deck script.",
        }],
        edition={
            "n": 1,
            "at": "2026-12-16T14:00:00Z",
            "model": "fake/model",
            "cost_usd": 0.02,
            "lead": {
                "cluster": "st-0123456789",
                "headline": "Monty records edition 1",
                "sentences": [{"text": "Orbit Weekly reports.", "refs": ["it-abcdef0123456789"]}],
            },
            "stories": [],
            "briefs": [],
            "withheld": 0,
        },
    )
    deck_emit({"spend": sp, "record": res}, durable=True)
"#;

    let proposed = store
        .propose_script_with_limits(
            deck_id,
            code.to_owned(),
            Vec::new(),
            Vec::new(),
            None,
            ScriptMode::Oneshot,
            Some(60),
            None,
            "owner".into(),
            "test builtins".into(),
        )
        .await
        .unwrap();

    let cwd = store.deck_work_dir(deck_id).unwrap();
    let dump_path = store.monty_dump_path(rec.session_id);
    let pool = agent::repl::test_pool(2).await.unwrap();
    let cx = crate::runtime::TurnContext {
        last_state: serde_json::Value::Null,
        last_snapshot: serde_json::Value::Null,
        deck_id: Some(deck_id.to_owned()),
        store: Some(store.clone()),
        dry_run: false,
        trigger: crate::runtime::RunTrigger::Scheduled,
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut emitted = Vec::new();
    let mut sink = |p: &crate::runtime::EmittedPayload| emitted.push(p.data.clone());
    let (mut checkout, _, _) = crate::runtime::DeckCheckout::open_or_restore(
        pool,
        registry,
        rec.session_id,
        &cwd,
        &store.spill_dir(),
        dump_path,
        &proposed.revision,
        None,
        false,
        &cx,
        &cancel,
        &mut sink,
    )
    .await
    .unwrap();
    checkout.run_step(&cx, &cancel, &mut sink).await.unwrap();

    assert_eq!(emitted.len(), 1);
    assert!((emitted[0]["spend"]["cap_usd"].as_f64().unwrap() - 0.75).abs() < 1e-9);
    assert_eq!(emitted[0]["spend"]["cap_calls"].as_u64(), Some(30));
    assert_eq!(emitted[0]["record"]["items_recorded"].as_u64(), Some(1));
    assert_eq!(emitted[0]["record"]["edition_recorded"].as_u64(), Some(1));

    let mut readable = BTreeMap::new();
    readable.insert(deck_id.to_owned(), "Monty FP".to_owned());
    let all_known: HashSet<String> = readable.keys().cloned().collect();
    let got = get_frontpage(
        store.pool(),
        None,
        &readable,
        &all_known,
        &format!("theuth://decks/{deck_id}/stories/st-0123456789@1"),
    )
    .await
    .unwrap();
    assert!(
        matches!(got, FrontpageGetResult::Story { ref headline, .. } if headline == "Monty records edition 1")
    );

    tools::seat::clear_deck_session(rec.session_id);
}

// ===========================================================================
// Design 249 P2 — Front-page deck template tests (inproc-monty + wiremock)
// ===========================================================================

#[cfg(feature = "inproc-monty")]
mod template_tests {
    use std::collections::{BTreeMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use document::actor::DocumentActor;
    use document::deck::SectionKind;
    use document::{DocumentsConfig, Principal};
    use kameo::actor::{ActorRef, Spawn};
    use parking_lot::Mutex;
    use scrape::{Scrape, ScrapeConfig};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tools::{RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};
    use web::feed::{FeedFetchTool, MAX_BYTES, feed_user_agent};
    use web::fetch::Fetcher;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::article_cache::{ArticleCache, HostPacer};
    use crate::article_read::{ArticleReadTool, ArticleReader};
    use crate::frontpage::{
        FrontpageGetResult, FrontpageSearchQuery, get_frontpage, search_frontpage,
    };
    use crate::model::{
        BindStatus, DeckInvokeLimits, DeckRuntimeEvent, RuntimeControlOp, ScriptMode, ScriptStatus,
    };
    use crate::owner::{
        ApproveScriptMsg, CreateDeckMsg, DeckSupervisor, GetDeck, InteractMsg, RuntimeControlMsg,
        ScheduleSetMsg, ScriptCheckMsg, SubscribeDeckMsg,
    };
    use crate::store::DeckStore;

    type InvokeResponder =
        Arc<dyn Fn(usize, &agent::invoke::InvokeArgs) -> Result<Value, String> + Send + Sync>;

    struct RecordedInvoke {
        instruction: String,
        model: Option<String>,
        items: Value,
        previous: Value,
        brief: Value,
        timeout_secs: Option<u64>,
    }

    struct FakeInvokeTool {
        calls: Arc<AtomicUsize>,
        delay_ms: Arc<AtomicU64>,
        recorded: Arc<Mutex<Vec<RecordedInvoke>>>,
        responder: Mutex<InvokeResponder>,
    }

    impl FakeInvokeTool {
        fn new(responder: InvokeResponder) -> Arc<Self> {
            Arc::new(Self {
                calls: Arc::new(AtomicUsize::new(0)),
                delay_ms: Arc::new(AtomicU64::new(0)),
                recorded: Arc::new(Mutex::new(Vec::new())),
                responder: Mutex::new(responder),
            })
        }

        fn set_responder(&self, responder: InvokeResponder) {
            *self.responder.lock() = responder;
        }

        fn set_delay_ms(&self, ms: u64) {
            self.delay_ms.store(ms, Ordering::SeqCst);
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl Tool for FakeInvokeTool {
        const NAME: &'static str = "invoke";
        const RISK: Risk = Risk::ReadOnly;
        const RETURNS: &'static str = "dict";
        type Args = agent::invoke::InvokeArgs;

        fn description(&self) -> String {
            "Test fake for one-shot structured invoke.".into()
        }

        async fn call(
            &self,
            a: agent::invoke::InvokeArgs,
            _cx: ToolCx,
        ) -> anyhow::Result<ToolOutput> {
            let idx = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let delay = self.delay_ms.load(Ordering::SeqCst);
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            self.recorded.lock().push(RecordedInvoke {
                instruction: a.instruction.clone(),
                model: a.model.clone(),
                items: a.vars.get("items").cloned().unwrap_or(Value::Null),
                previous: a.vars.get("previous").cloned().unwrap_or(Value::Null),
                brief: a.vars.get("brief").cloned().unwrap_or(Value::Null),
                timeout_secs: a.timeout_secs,
            });
            let resp_fn = self.responder.lock().clone();
            match resp_fn(idx, &a) {
                Ok(val) => Ok(ToolOutput {
                    is_error: false,
                    structured: Some(val),
                    ..ToolOutput::ok("invoke ok")
                }),
                Err(msg) => Ok(ToolOutput::err(msg)),
            }
        }
    }

    struct TemplateHarness {
        _lock: tokio::sync::MutexGuard<'static, ()>,
        _tmp: TempDir,
        sup: ActorRef<DeckSupervisor>,
        store: DeckStore,
        srv: MockServer,
        invoke: Arc<FakeInvokeTool>,
    }

    async fn setup_template_harness(responder: InvokeResponder) -> TemplateHarness {
        let _lock = crate::TEST_LOCK.lock().await;
        crate::evict_actor::<ToolRegistry>(tools::REGISTRY_ACTOR).await;
        crate::evict_actor::<tools::Approval>(tools::APPROVAL_ACTOR).await;
        crate::evict_actor::<tools::AskUser>(tools::ASK_ACTOR).await;
        crate::evict_actor::<tools::Jobs>(tools::JOBS_ACTOR).await;

        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let rt = runtime::Runtime::new(figment::Figment::new(), data_dir.clone());
        let registry = tools::registry::start(&rt).await.unwrap();

        let srv = MockServer::start().await;
        let fetcher = Fetcher::new_with_timeouts(
            &feed_user_agent(),
            MAX_BYTES,
            5,
            Duration::from_secs(5),
            Duration::from_secs(2),
        )
        .unwrap()
        .allowing(vec![*srv.address()]);
        let feed_tool = Arc::new(FeedFetchTool {
            fetcher: Arc::new(fetcher),
            deadline: Duration::from_secs(5),
        });
        let invoke = FakeInvokeTool::new(responder);

        let _ = registry.ask(RegisterTool(feed_tool)).send().await;
        let _ = registry.ask(RegisterTool(invoke.clone())).send().await;

        let doc_store = document::store::Store::open(&data_dir).await.unwrap();
        let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let helper = document::helper::Helper::new(ev_tx, rt.shutdown.clone());
        let doc_actor = DocumentActor::spawn(DocumentActor::new(
            doc_store,
            helper,
            DocumentsConfig::default(),
            rt.clone(),
        ));

        let store = DeckStore::open(&data_dir).await.unwrap();
        let pool = agent::repl::test_pool(4).await.expect("inproc test pool");
        let (sup_inst, _shared) = DeckSupervisor::new(
            store.clone(),
            rt.clone(),
            doc_actor,
            registry.clone(),
            Some(pool),
        );
        let sup = DeckSupervisor::spawn(sup_inst);

        // Register `article_read` pointing at our mock server so summary-only enrichment works in tests.
        let art_fetcher = Fetcher::new_with_timeouts(
            "theuth-test/1.0",
            2 * 1024 * 1024,
            5,
            Duration::from_secs(3),
            Duration::from_secs(2),
        )
        .unwrap()
        .allowing(vec![*srv.address()]);
        let art_cache = ArticleCache::open(&data_dir).await.unwrap();
        let mut art_reader = ArticleReader::new(
            Arc::new(Scrape::new(art_fetcher, ScrapeConfig::default())),
            art_cache,
        );
        art_reader.pacer = HostPacer::new(Duration::ZERO);
        art_reader.timeout = Duration::from_secs(2);
        let _ = registry
            .ask(RegisterTool(Arc::new(ArticleReadTool {
                actor: sup.clone(),
                reader: art_reader,
            })))
            .send()
            .await;

        TemplateHarness {
            _lock,
            _tmp: tmp,
            sup,
            store,
            srv,
            invoke,
        }
    }

    fn rss_feed(title: &str, items: &[(&str, &str, &str, &str, &str)]) -> String {
        let mut out = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel><title>{title}</title><link>https://example.org</link><description>{title}</description>"#
        );
        for (guid, link, ititle, desc, pub_date) in items {
            out.push_str(&format!(
                "<item><guid>{guid}</guid><link>{link}</link><title>{ititle}</title><description>{desc}</description><pubDate>{pub_date}</pubDate></item>"
            ));
        }
        out.push_str("</channel></rss>");
        out
    }

    fn latest_data(detail: &crate::model::DeckDetail) -> &Value {
        match (&detail.live_frame, &detail.last_snapshot) {
            (Some(f), Some(s)) => {
                if (f.run_epoch, f.seq) >= (s.run_epoch, s.seq) {
                    &f.data
                } else {
                    &s.data
                }
            }
            (Some(f), None) => &f.data,
            (None, Some(s)) => &s.data,
            (None, None) => panic!("expected live_frame or last_snapshot"),
        }
    }

    async fn create_and_approve_front_page(h: &TemplateHarness) -> String {
        let detail = h
            .sup
            .ask(CreateDeckMsg {
                title: None,
                description: None,
                example: false,
                template: Some("front-page".into()),
                project: None,
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .expect("create front-page deck");
        let deck_id = detail.doc.doc_id.clone();
        let pending = detail.pending_script.expect("pending rev 1");
        h.sup
            .ask(ApproveScriptMsg {
                deck_id: deck_id.clone(),
                rev: pending.rev,
                expected_digest: pending.revision_sha256,
                approved_by: "owner".into(),
            })
            .send()
            .await
            .expect("approve script");
        deck_id
    }

    async fn interact(h: &TemplateHarness, deck_id: &str, action: &str, args: Value) -> Value {
        let resp = h
            .sup
            .ask(InteractMsg {
                deck_id: deck_id.to_owned(),
                action: action.to_owned(),
                args,
                request_id: format!("req-{}", uuid::Uuid::now_v7().simple()),
                caller_id: "owner".into(),
                expected_rev: None,
                timeout_ms: None,
                allow_mutating: true,
            })
            .send()
            .await
            .expect("interact call");
        assert!(resp.ok, "action `{action}` failed: {:?}", resp.error);
        resp.result.unwrap_or(Value::Null)
    }

    async fn wait_for_deck<F>(
        h: &TemplateHarness,
        deck_id: &str,
        timeout: Duration,
        mut pred: F,
    ) -> crate::model::DeckDetail
    where
        F: FnMut(&crate::model::DeckDetail) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let d = h
                .sup
                .ask(GetDeck {
                    deck_id: deck_id.to_owned(),
                    by: Principal::Owner { device: None },
                })
                .send()
                .await
                .expect("get deck");
            if pred(&d) {
                return d;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for deck condition; last detail: {:?}",
                d.runtime
            );
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    fn schema_kind(a: &agent::invoke::InvokeArgs) -> &'static str {
        let props = a
            .schema
            .as_ref()
            .and_then(|s| s.get("properties"))
            .and_then(Value::as_object);
        let Some(p) = props else {
            return "unknown";
        };
        if p.contains_key("lead") && p.contains_key("stories") {
            "plan"
        } else if p.contains_key("dek") {
            "lead"
        } else if p.contains_key("headline") {
            "story"
        } else if p.contains_key("briefs") {
            "briefs"
        } else {
            "unknown"
        }
    }

    /// Build a strictly grounded response matching the progressive stage schema (`plan`, `lead`, `story`, `briefs`).
    fn build_grounded_edition(a: &agent::invoke::InvokeArgs) -> Value {
        let items = a
            .vars
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let prev_lead_cluster = a
            .vars
            .get("previous")
            .and_then(|p| p.get("lead"))
            .and_then(|l| l.get("cluster"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let prev_story_cluster = a
            .vars
            .get("previous")
            .and_then(|p| p.get("stories"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("cluster"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let ref_of = |idx: usize| -> String {
            items
                .get(idx)
                .and_then(|it| it.get("ref"))
                .and_then(Value::as_str)
                .unwrap_or("i1")
                .to_owned()
        };
        let title_of = |idx: usize| -> String {
            items
                .get(idx)
                .and_then(|it| it.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("Update")
                .to_owned()
        };
        let src_of = |idx: usize| -> String {
            items
                .get(idx)
                .and_then(|it| it.get("source"))
                .and_then(Value::as_str)
                .unwrap_or("Feed")
                .to_owned()
        };

        match schema_kind(a) {
            "plan" => {
                let mut stories = Vec::new();
                if items.len() >= 2 {
                    stories.push(json!({
                        "cluster": prev_story_cluster.unwrap_or_else(|| "new-2".into()),
                        "topic": title_of(1),
                        "refs": [ref_of(1)],
                    }));
                }
                if items.len() >= 3 {
                    stories.push(json!({
                        "cluster": "new-3",
                        "topic": title_of(2),
                        "refs": [ref_of(2)],
                    }));
                }
                let mut briefs = Vec::new();
                if items.len() >= 4 {
                    briefs.push(ref_of(3));
                }
                json!({
                    "lead": {
                        "cluster": prev_lead_cluster.unwrap_or_else(|| "new-1".into()),
                        "topic": title_of(0),
                        "refs": [ref_of(0)],
                    },
                    "stories": stories,
                    "briefs": briefs,
                    "skipped": [],
                })
            }
            "lead" => {
                let r0 = ref_of(0);
                json!({
                    "headline": title_of(0),
                    "dek": format!("Covered by {}.", src_of(0)),
                    "sentences": [{"text": format!("{} reports {}.", src_of(0), title_of(0)), "refs": [r0]}],
                })
            }
            "story" => {
                let r0 = ref_of(0);
                json!({
                    "headline": title_of(0),
                    "sentences": [{"text": format!("{} covers {}.", src_of(0), title_of(0)), "refs": [r0]}],
                })
            }
            "briefs" => {
                let briefs: Vec<Value> = (0..items.len())
                    .map(|idx| {
                        json!({
                            "text": format!("{}: {}.", src_of(idx), title_of(idx)),
                            "refs": [ref_of(idx)],
                        })
                    })
                    .collect();
                json!({ "briefs": briefs })
            }
            other => panic!(
                "unexpected schema kind in fake invoke: {other} ({:?})",
                a.schema
            ),
        }
    }

    #[tokio::test]
    async fn template_creates_front_page_deck_with_sections_limits_and_actions() {
        let h = setup_template_harness(Arc::new(|_, a| Ok(build_grounded_edition(a)))).await;

        let detail = h
            .sup
            .ask(CreateDeckMsg {
                title: None,
                description: None,
                example: false,
                template: Some("front-page".into()),
                project: None,
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .expect("create front-page template deck");

        assert_eq!(detail.doc.title, "My front page");
        assert_eq!(detail.doc.sections.len(), 5);
        assert_eq!(detail.doc.sections[0].kind, SectionKind::Note);
        assert_eq!(detail.doc.sections[0].col_span, 12);
        assert!(detail.doc.sections[0].content.contains("{{page.banner_md"));
        assert!(
            detail.doc.sections[0]
                .content
                .contains("{{page.masthead_md")
        );
        assert!(detail.doc.sections[0].content.contains("{{page.lead_md"));
        assert_eq!(detail.doc.sections[1].kind, SectionKind::Note);
        assert_eq!(detail.doc.sections[1].col_span, 8);
        assert!(detail.doc.sections[1].content.contains("{{page.stories_md"));
        assert_eq!(detail.doc.sections[2].kind, SectionKind::Note);
        assert_eq!(detail.doc.sections[2].col_span, 4);
        assert!(detail.doc.sections[2].content.contains("{{page.briefs_md"));
        assert!(detail.doc.sections[2].content.contains("{{raw.also_md"));
        assert_eq!(detail.doc.sections[3].kind, SectionKind::JsonRender);
        assert_eq!(detail.doc.sections[3].col_span, 12);
        assert_eq!(detail.doc.sections[4].kind, SectionKind::Openui);
        assert_eq!(detail.doc.sections[4].col_span, 12);
        assert_eq!(detail.doc.sections[4].data_key.as_deref(), Some("config"));

        let pending = detail
            .pending_script
            .as_ref()
            .expect("pending_review script");
        assert_eq!(pending.status, ScriptStatus::PendingReview);
        assert_eq!(pending.mode, ScriptMode::Oneshot);
        assert_eq!(pending.interval_secs, Some(1800));
        assert_eq!(
            pending.limits,
            Some(DeckInvokeLimits {
                invoke_usd_per_day: 0.50,
                invoke_calls_per_day: 240,
            })
        );
        let action_names: HashSet<&str> = pending
            .declared_actions
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        for expected in [
            "add_feed",
            "set_feed",
            "remove_feed",
            "import_opml",
            "set_model",
            "set_brief",
            "set_limits",
            "write_now",
            "retry_feed",
            "export_config",
        ] {
            assert!(
                action_names.contains(expected),
                "missing declared action `{expected}`"
            );
        }

        // Dry-run type check + 1 step must succeed with zero type errors, zero exceptions,
        // zero real invoke calls, and zero `missing_key` sections (empty-state placeholders).
        let check = h
            .sup
            .ask(ScriptCheckMsg {
                deck_id: detail.doc.doc_id.clone(),
                code: pending.code.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .expect("script check");
        assert!(
            check.ok,
            "front-page script failed check: type_errors={:?}, exception={:?}",
            check.type_errors, check.exception
        );
        assert_eq!(
            h.invoke.call_count(),
            0,
            "deck_script_check must make zero real invoke calls"
        );
        assert!(
            check
                .bind_report
                .iter()
                .all(|b| b.status != BindStatus::MissingKey),
            "fresh front-page deck must never report missing_key: {:?}",
            check.bind_report
        );

        // Unknown template slug returns a clear error.
        let err = h
            .sup
            .ask(CreateDeckMsg {
                title: None,
                description: None,
                example: false,
                template: Some("does-not-exist".into()),
                project: None,
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown deck template"),
            "unexpected err: {err}"
        );
    }

    #[tokio::test]
    async fn front_page_unchanged_feeds_zero_model_calls_and_changed_feeds_record_and_render() {
        let h = setup_template_harness(Arc::new(|_, a| Ok(build_grounded_edition(a)))).await;
        let deck_id = create_and_approve_front_page(&h).await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let f1_v1 = rss_feed(
            "Orbit Weekly",
            &[(
                "orb-1",
                "https://orbitweekly.example/petrel-flight",
                "Petrel upper stage returns to pad after 41-minute flight",
                "Halcyon Launch completed its 41-minute orbital flight test of Petrel.",
                pub_now,
            )],
        );
        let f2 = rss_feed(
            "Kestrel Science",
            &[(
                "kes-1",
                "https://kestrel.example/perovskite",
                "Perovskite tandem cell hits 31 percent efficiency",
                "Researchers measured 31 percent efficiency in lab trials.",
                pub_now,
            )],
        );
        let f3 = rss_feed(
            "Open Source Wire",
            &[(
                "osw-1",
                "https://oswire.example/rust-async",
                "Rust stabilizes async closures in traits",
                "Trait methods can now accept async closures without boxing.",
                pub_now,
            )],
        );
        let f4 = rss_feed(
            "Harbor Daily",
            &[(
                "har-1",
                "https://harbordaily.example/ferry",
                "Harbor ferries trial contactless fares",
                "Two regional ferry routes start contactless tap payments on Monday.",
                pub_now,
            )],
        );
        let f5 = rss_feed(
            "The Ledger",
            &[(
                "led-1",
                "https://ledger.example/grid-auction",
                "Grid operator shifts battery auction to Q2",
                "Fourteen bidders requested extra time for the 1.2 GW battery auction.",
                pub_now,
            )],
        );

        // Conditional GET (304) matcher mounted with higher priority than 200.
        for (p, body, etag) in [
            ("/f1.xml", f1_v1.clone(), "\"e1-v1\""),
            ("/f2.xml", f2.clone(), "\"e2-v1\""),
            ("/f3.xml", f3.clone(), "\"e3-v1\""),
            ("/f4.xml", f4.clone(), "\"e4-v1\""),
            ("/f5.xml", f5.clone(), "\"e5-v1\""),
        ] {
            Mock::given(method("GET"))
                .and(path(p))
                .and(header("if-none-match", etag))
                .respond_with(ResponseTemplate::new(304).insert_header("etag", etag))
                .mount(&h.srv)
                .await;
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "application/rss+xml")
                        .insert_header("etag", etag)
                        .set_body_string(body),
                )
                .mount(&h.srv)
                .await;
        }

        // Configure via declared actions (D8) — must create ZERO new script revisions!
        let uri = h.srv.uri();
        let _ = interact(
            &h,
            &deck_id,
            "import_opml",
            json!({
                "feeds": [
                    {"url": format!("{uri}/f1.xml"), "title": "Orbit Weekly"},
                    {"url": format!("{uri}/f2.xml"), "title": "Kestrel Science"},
                    {"url": format!("{uri}/f3.xml"), "title": "Open Source Wire"},
                    {"url": format!("{uri}/f4.xml"), "title": "Harbor Daily"},
                    {"url": format!("{uri}/f5.xml"), "title": "The Ledger"}
                ]
            }),
        )
        .await;
        let _ = interact(
            &h,
            &deck_id,
            "set_brief",
            json!({"brief": "Prioritize aerospace, Rust, and clean energy."}),
        )
        .await;

        // Tick 1: fetches 5 feeds -> progressive invoke calls (plan + lead + stories + briefs) -> edition 1 recorded & rendered.
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();

        let calls_after_t1 = h.invoke.call_count();
        assert!(
            calls_after_t1 >= 2,
            "tick 1 should run progressive plan + section calls (got {calls_after_t1})"
        );
        {
            let recs = h.invoke.recorded.lock();
            assert_eq!(recs[0].model, None);
            assert_eq!(
                recs[0].brief.as_str(),
                Some("Prioritize aerospace, Rust, and clean energy.")
            );
            // Model must never see URLs in `items` (§5.3) and every call must carry a scaled timeout.
            for r in recs.iter() {
                assert!(
                    r.timeout_secs.unwrap_or(0) >= 45,
                    "expected scaled timeout_secs, got {:?}",
                    r.timeout_secs
                );
                let items_json = serde_json::to_string(&r.items).unwrap();
                assert!(
                    !items_json.contains("https://") && !items_json.contains("http://"),
                    "model items must never contain URLs: {items_json}"
                );
            }
        }
        let d1 = h
            .sup
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            d1.runtime.active_rev,
            Some(1),
            "declared actions must not bump script rev"
        );
        assert!(d1.pending_script.is_none());

        let data1 = latest_data(&d1);
        let lead_md = data1["page"]["lead_md"].as_str().expect("lead_md");
        let stories_md = data1["page"]["stories_md"].as_str().expect("stories_md");
        assert!(
            lead_md.contains(&format!("theuth://decks/{deck_id}/stories/st-")),
            "lead_md missing Ask-about-this story link: {lead_md}"
        );
        assert!(
            lead_md.contains("https://")
                && lead_md.contains(&format!("theuth://decks/{deck_id}/items/it-")),
            "lead_md missing source chip with item deep-link title: {lead_md}"
        );
        assert!(
            stories_md.contains(&format!("theuth://decks/{deck_id}/stories/st-")),
            "stories_md missing story link: {stories_md}"
        );

        // Verify frontpage_record wrote edition 1, stories, and items into SQLite.
        let mut readable = BTreeMap::new();
        readable.insert(deck_id.clone(), "My front page".to_owned());
        let all_known: HashSet<String> = readable.keys().cloned().collect();
        let search1 = search_frontpage(
            h.store.pool(),
            None,
            &readable,
            &FrontpageSearchQuery {
                query: Some("Petrel".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            !search1.rows.is_empty(),
            "expected Petrel in frontpage_search"
        );
        let ed1 = get_frontpage(
            h.store.pool(),
            None,
            &readable,
            &all_known,
            &format!("theuth://decks/{deck_id}/editions/1"),
        )
        .await
        .unwrap();
        let lead_story_id_ed1 = match ed1 {
            FrontpageGetResult::Edition {
                lead: Some(l), n, ..
            } => {
                assert_eq!(n, 1);
                l.id
            }
            other => panic!("expected Edition 1 with lead, got {other:#?}"),
        };

        // Tick 2: feeds unchanged (304 Not Modified) -> ZERO new model calls!
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            h.invoke.call_count(),
            calls_after_t1,
            "unchanged feeds MUST trigger zero invoke calls"
        );

        // Update feed 1 with a new item + materially edited summary on existing orb-1 (new ETag).
        h.srv.reset().await;
        let f1_v2 = rss_feed(
            "Orbit Weekly",
            &[
                (
                    "orb-2",
                    "https://orbitweekly.example/march-manifest",
                    "Halcyon books commercial satellite for March flight",
                    "Orbit Weekly reports Halcyon signed a customer for March.",
                    "Wed, 16 Dec 2026 14:30:00 GMT",
                ),
                (
                    "orb-1",
                    "https://orbitweekly.example/petrel-flight",
                    "Petrel upper stage returns to pad after 41-minute flight",
                    "Updated summary: Halcyon Launch published telemetry from the 41-minute Petrel test.",
                    pub_now,
                ),
            ],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .insert_header("etag", "\"e1-v2\"")
                    .set_body_string(f1_v2),
            )
            .mount(&h.srv)
            .await;
        for (p, etag) in [
            ("/f2.xml", "\"e2-v1\""),
            ("/f3.xml", "\"e3-v1\""),
            ("/f4.xml", "\"e4-v1\""),
            ("/f5.xml", "\"e5-v1\""),
        ] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(304).insert_header("etag", etag))
                .mount(&h.srv)
                .await;
        }

        // Tick 3: within default min_gap_min=60 -> zero new model calls, but raw.also_md lists orb-2!
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            h.invoke.call_count(),
            calls_after_t1,
            "min_gap_min=60 must suppress immediate second edition"
        );
        let d_gap = h
            .sup
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap();
        let also_gap = latest_data(&d_gap)["raw"]["also_md"].as_str().unwrap_or("");
        assert!(
            also_gap.contains("Halcyon books commercial satellite"),
            "new item should appear in raw.also_md during min_gap: {also_gap}"
        );

        // `write_now` is fire-and-forget: returns immediately with status="queued", then background steps
        // bypass min_gap_min and stream edition 2, preserving continuing story id!
        let wn = interact(&h, &deck_id, "write_now", json!({})).await;
        assert_eq!(wn["status"].as_str(), Some("queued"));
        assert_eq!(wn["queued"].as_bool(), Some(true));

        let _d2 = wait_for_deck(&h, &deck_id, Duration::from_secs(10), |d| {
            d.last_snapshot
                .as_ref()
                .and_then(|s| s.data["page"]["masthead_md"].as_str())
                .is_some_and(|m| m.contains("Edition 2") && !m.contains("writing…"))
        })
        .await;
        assert!(
            h.invoke.call_count() > calls_after_t1,
            "write_now should produce edition 2"
        );
        {
            let recs = h.invoke.recorded.lock();
            let ed2_plan = recs
                .iter()
                .skip(calls_after_t1)
                .find(|r| r.previous.is_object())
                .expect("edition 2 plan call with previous");
            assert_eq!(
                ed2_plan.previous["lead"]["cluster"].as_str(),
                Some(lead_story_id_ed1.as_str()),
                "edition 2 invoke must pass previous edition lead cluster id"
            );
        }
        let ed2 = get_frontpage(
            h.store.pool(),
            None,
            &readable,
            &all_known,
            &format!("theuth://decks/{deck_id}/editions/2"),
        )
        .await
        .unwrap();
        match ed2 {
            FrontpageGetResult::Edition {
                lead: Some(l), n, ..
            } => {
                assert_eq!(n, 2);
                assert_eq!(
                    l.id, lead_story_id_ed1,
                    "continuing story must preserve stable st- id across editions"
                );
            }
            other => panic!("expected Edition 2, got {other:#?}"),
        }
    }

    #[tokio::test]
    async fn front_page_model_down_and_dead_feed_fallback() {
        let h = setup_template_harness(Arc::new(|_, a| Ok(build_grounded_edition(a)))).await;
        let deck_id = create_and_approve_front_page(&h).await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let f1_v1 = rss_feed(
            "Orbit Weekly",
            &[(
                "orb-1",
                "https://orbitweekly.example/petrel",
                "Petrel completes 41-minute flight",
                "Halcyon Launch brought Petrel back to the pad.",
                pub_now,
            )],
        );
        let f2_v1 = rss_feed(
            "Pixel Almanac",
            &[(
                "pix-1",
                "https://pixelalmanac.example/issue-1",
                "Pixel Almanac winter issue",
                "Graphics programming essays from independent studios.",
                pub_now,
            )],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f1_v1),
            )
            .mount(&h.srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/f2.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f2_v1),
            )
            .mount(&h.srv)
            .await;

        let uri = h.srv.uri();
        let _ = interact(
            &h,
            &deck_id,
            "import_opml",
            json!({
                "feeds": [
                    {"url": format!("{uri}/f1.xml"), "title": "Orbit Weekly"},
                    {"url": format!("{uri}/f2.xml"), "title": "Pixel Almanac"}
                ]
            }),
        )
        .await;

        // Tick 1: writes edition 1 cleanly.
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();
        let d1 = h
            .sup
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap();
        let p1 = latest_data(&d1)["page"].clone();
        let lead1 = p1["lead_md"].as_str().unwrap().to_owned();
        let stories1 = p1["stories_md"].as_str().unwrap().to_owned();
        let briefs1 = p1["briefs_md"].as_str().unwrap().to_owned();
        let masthead1 = p1["masthead_md"].as_str().unwrap().to_owned();

        // Now feed 1 gets a new item, feed 2 returns 410 Gone, and model endpoint fails!
        h.srv.reset().await;
        let f1_v2 = rss_feed(
            "Orbit Weekly",
            &[
                (
                    "orb-2",
                    "https://orbitweekly.example/pad-photos",
                    "Night launch photos from Pad B",
                    "Three vantage points of the Petrel landing burn.",
                    "Wed, 16 Dec 2026 14:35:00 GMT",
                ),
                (
                    "orb-1",
                    "https://orbitweekly.example/petrel",
                    "Petrel completes 41-minute flight",
                    "Halcyon Launch brought Petrel back to the pad.",
                    pub_now,
                ),
            ],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f1_v2),
            )
            .mount(&h.srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/f2.xml"))
            .respond_with(ResponseTemplate::new(410))
            .mount(&h.srv)
            .await;

        h.invoke
            .set_responder(Arc::new(|_, _| Err("InvokeError: provider timeout".into())));

        // Run write_now (fire-and-forget) -> returns queued immediately, background step must NOT crash,
        // must keep edition 1 byte-identical, show banner + raw new items + dead feed!
        let res = interact(&h, &deck_id, "write_now", json!({})).await;
        assert_eq!(res["status"].as_str(), Some("queued"));

        let d2 = wait_for_deck(&h, &deck_id, Duration::from_secs(10), |d| {
            let b = latest_data(d)["page"]["banner_md"].as_str().unwrap_or("");
            b.contains("Couldn't write a new edition")
        })
        .await;
        assert!(
            !d2.runtime.stale,
            "model failure is data, must not mark deck stale"
        );

        let data2 = latest_data(&d2);
        assert_eq!(data2["page"]["lead_md"].as_str().unwrap(), lead1);
        assert_eq!(data2["page"]["stories_md"].as_str().unwrap(), stories1);
        assert_eq!(data2["page"]["briefs_md"].as_str().unwrap(), briefs1);
        assert_eq!(data2["page"]["masthead_md"].as_str().unwrap(), masthead1);

        let banner = data2["page"]["banner_md"].as_str().unwrap_or("");
        assert!(
            banner.contains("Couldn't write a new edition") && banner.contains("provider timeout"),
            "unexpected fallback banner: {banner}"
        );
        let also = data2["raw"]["also_md"].as_str().unwrap_or("");
        assert!(
            also.contains("Night launch photos from Pad B"),
            "fallback raw.also_md missing new item: {also}"
        );

        let feeds = data2["config"]["feeds"].as_array().expect("config.feeds");
        let f2_row = feeds
            .iter()
            .find(|f| f["title"].as_str() == Some("Pixel Almanac"))
            .expect("Pixel Almanac feed row");
        assert_eq!(f2_row["outcome"].as_str(), Some("gone"));
        assert!(
            f2_row["dead_since"].as_str().is_some(),
            "410 must set dead_since"
        );

        // Fallback MUST NOT record edition 2.
        let mut readable = BTreeMap::new();
        readable.insert(deck_id.clone(), "My front page".to_owned());
        let all_known: HashSet<String> = readable.keys().cloned().collect();
        let ed2 = get_frontpage(
            h.store.pool(),
            None,
            &readable,
            &all_known,
            &format!("theuth://decks/{deck_id}/editions/2"),
        )
        .await
        .unwrap();
        assert!(
            matches!(ed2, FrontpageGetResult::Error { ref status, .. } if status == "not_found")
        );
    }

    #[tokio::test]
    async fn front_page_validator_drops_ungrounded_and_retries_then_falls_back() {
        let lead_attempts = Arc::new(AtomicUsize::new(0));
        let lead_attempts_cb = lead_attempts.clone();
        let h = setup_template_harness(Arc::new(move |_, a| {
            let items = a.vars.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            let r1 = items.first().and_then(|v| v["ref"].as_str()).unwrap_or("i1");
            match schema_kind(a) {
                "plan" => Ok(build_grounded_edition(a)),
                "lead" => {
                    let n = lead_attempts_cb.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        // Attempt 1: 100% ungrounded lead -> rejected & retried with findings!
                        Ok(json!({
                            "headline": "Petrel upper stage returns",
                            "dek": "Halcyon test flight.",
                            "sentences": [
                                {"text": "Senator Vance praised the Petrel launch.", "refs": [r1]},
                                {"text": "Unknown ref sentence.", "refs": ["i999"]}
                            ]
                        }))
                    } else if n == 2 {
                        // Attempt 2 (retry): 2 bad + 1 good (67% dropped > 30%) -> STILL publishes partial edition
                        // dropping only the unsupported sentences and showing findings on the page!
                        Ok(json!({
                            "headline": "Petrel upper stage returns",
                            "dek": "Halcyon test flight.",
                            "sentences": [
                                {"text": "Halcyon Launch returned Petrel after 41 minutes.", "refs": [r1]},
                                {"text": "Senator Vance also visited the pad.", "refs": [r1]},
                                {"text": "Director Zephyr signed off on 999 tests.", "refs": [r1]}
                            ]
                        }))
                    } else {
                        // Second edition attempt: 100% fabricated -> triggers unsupported claims fallback!
                        Ok(json!({
                            "headline": "Fabricated headline about Mars",
                            "dek": "Fabricated.",
                            "sentences": [
                                {"text": "Admiral Kestrel landed on Mars with 999 crew.", "refs": [r1]}
                            ]
                        }))
                    }
                }
                "story" | "briefs" => {
                    if lead_attempts_cb.load(Ordering::SeqCst) >= 3 {
                        // Second edition: also fabricate stories/briefs so 0 grounded sentences survive -> fallback!
                        if schema_kind(a) == "story" {
                            Ok(json!({
                                "headline": "Fabricated story about Neptune",
                                "sentences": [
                                    {"text": "Captain Orion flew to Neptune with 888 ships.", "refs": [r1]}
                                ]
                            }))
                        } else {
                            Ok(json!({
                                "briefs": [
                                    {"text": "Captain Orion landed on Pluto with 777 bots.", "refs": [r1]}
                                ]
                            }))
                        }
                    } else {
                        Ok(build_grounded_edition(a))
                    }
                }
                _ => Ok(build_grounded_edition(a)),
            }
        }))
        .await;

        let deck_id = create_and_approve_front_page(&h).await;
        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let f1 = rss_feed(
            "Orbit Weekly",
            &[(
                "orb-1",
                "https://orbitweekly.example/petrel",
                "Petrel upper stage returns",
                "Halcyon Launch returned Petrel after 41 minutes.",
                pub_now,
            )],
        );
        let f2 = rss_feed(
            "Open Source Wire",
            &[(
                "osw-1",
                "https://oswire.example/rust",
                "Rust async closures stabilize",
                "Open Source Wire says Rust stabilizes async closures.",
                pub_now,
            )],
        );
        let f3 = rss_feed(
            "Harbor Daily",
            &[(
                "har-1",
                "https://harbordaily.example/ferry",
                "Harbor ferries test contactless fares",
                "Harbor ferries test contactless fares on two routes.",
                pub_now,
            )],
        );
        for (p, body) in [("/f1.xml", f1), ("/f2.xml", f2), ("/f3.xml", f3)] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "application/rss+xml")
                        .set_body_string(body),
                )
                .mount(&h.srv)
                .await;
        }
        let uri = h.srv.uri();
        let _ = interact(
            &h,
            &deck_id,
            "import_opml",
            json!({
                "feeds": [
                    {"url": format!("{uri}/f1.xml"), "title": "Orbit Weekly"},
                    {"url": format!("{uri}/f2.xml"), "title": "Open Source Wire"},
                    {"url": format!("{uri}/f3.xml"), "title": "Harbor Daily"}
                ]
            }),
        )
        .await;

        // Tick 1: attempt 1 lead rejected -> retries once with findings -> attempt 2 accepted as partial edition!
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();

        assert_eq!(
            lead_attempts.load(Ordering::SeqCst),
            2,
            "rejected lead attempt 1 must trigger 1 retry"
        );
        {
            let recs = h.invoke.recorded.lock();
            assert!(
                recs.iter()
                    .any(|r| r.instruction.contains("Vance") || r.instruction.contains("i999")),
                "retry instruction must include validator findings"
            );
        }

        let d1 = h
            .sup
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap();
        let lead_md = latest_data(&d1)["page"]["lead_md"].as_str().unwrap();
        let banner1 = latest_data(&d1)["page"]["banner_md"].as_str().unwrap_or("");
        assert!(
            !lead_md.contains("Vance"),
            "ungrounded name must be dropped: {lead_md}"
        );
        assert!(
            !lead_md.contains("Zephyr"),
            "second ungrounded name must be dropped: {lead_md}"
        );
        assert!(
            lead_md.contains("Halcyon Launch returned Petrel"),
            "grounded sentence must be published in partial edition: {lead_md}"
        );
        assert!(
            lead_md.contains("withheld"),
            "withheld count must be shown in footer: {lead_md}"
        );
        assert!(
            banner1.contains("Grounding check")
                && (banner1.contains("Vance") || banner1.contains("Zephyr")),
            "validator findings must be visible on the page: {banner1}"
        );

        // Now force write_now -> all sections 100% fabricated -> keeps edition 1 intact and shows findings + unsupported claims!
        let res = interact(&h, &deck_id, "write_now", json!({})).await;
        assert_eq!(res["status"].as_str(), Some("queued"));
        let d2 = wait_for_deck(&h, &deck_id, Duration::from_secs(10), |d| {
            let b = latest_data(d)["page"]["banner_md"].as_str().unwrap_or("");
            b.contains("unsupported claims")
        })
        .await;
        let banner2 = latest_data(&d2)["page"]["banner_md"].as_str().unwrap_or("");
        assert!(
            banner2.contains("unsupported claims")
                && (banner2.contains("Orion") || banner2.contains("Kestrel")),
            "full rejection must show 'unsupported claims' and validator findings: {banner2}"
        );
    }

    #[tokio::test]
    async fn front_page_checkpoint_stays_under_400kb_with_60_feeds_50_items() {
        let h = setup_template_harness(Arc::new(|_, a| Ok(build_grounded_edition(a)))).await;
        let deck_id = create_and_approve_front_page(&h).await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let mut opml_feeds = Vec::with_capacity(60);
        let uri = h.srv.uri();
        for f_idx in 0..60 {
            let path_s = format!("/bulk-{f_idx}.xml");
            let mut items = Vec::with_capacity(50);
            for i_idx in 0..50 {
                items.push((
                    format!("g-{f_idx}-{i_idx}"),
                    format!("https://feed-{f_idx}.example/post-{i_idx}"),
                    format!("Feed {f_idx} report number {i_idx} on local-first systems"),
                    format!(
                        "Detailed summary for feed {f_idx} item {i_idx} covering distributed protocols and engineering benchmarks. {}",
                        "Background context for size stress testing. ".repeat(8)
                    ),
                ));
            }
            let refs: Vec<(&str, &str, &str, &str, &str)> = items
                .iter()
                .map(|(g, l, t, d)| (g.as_str(), l.as_str(), t.as_str(), d.as_str(), pub_now))
                .collect();
            let xml = rss_feed(&format!("Feed {f_idx}"), &refs);
            Mock::given(method("GET"))
                .and(path(path_s.as_str()))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "application/rss+xml")
                        .set_body_string(xml),
                )
                .mount(&h.srv)
                .await;
            opml_feeds.push(json!({
                "url": format!("{uri}{path_s}"),
                "title": format!("Feed {f_idx}")
            }));
        }

        let _ = interact(&h, &deck_id, "import_opml", json!({ "feeds": opml_feeds })).await;
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();

        let cp = h
            .store
            .get_checkpoint(&deck_id)
            .await
            .unwrap()
            .expect("checkpoint persisted");
        let bytes = serde_json::to_vec(&cp.state).unwrap().len();
        assert!(
            bytes < 400 * 1024,
            "checkpoint ({bytes} bytes) must stay under 400 KiB for 60 feeds x 50 items"
        );
    }

    #[tokio::test]
    async fn front_page_declared_actions_and_daily_budget_cap_fallback() {
        let h = setup_template_harness(Arc::new(|_, a| Ok(build_grounded_edition(a)))).await;
        let deck_id = create_and_approve_front_page(&h).await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let rss = rss_feed(
            "Orbit Weekly",
            &[(
                "orb-1",
                "https://orbitweekly.example/petrel",
                "Petrel completes 41-minute flight",
                "Halcyon Launch completed its 41-minute flight.",
                pub_now,
            )],
        );
        let site_html = r#"<!doctype html><html><head>
            <link rel="alternate" type="application/rss+xml" href="/discovered.xml" />
        </head><body><p>Blog home</p></body></html>"#;

        Mock::given(method("GET"))
            .and(path("/site"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html")
                    .set_body_string(site_html),
            )
            .mount(&h.srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/discovered.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(rss),
            )
            .mount(&h.srv)
            .await;

        // `add_feed` on a site URL discovers `/discovered.xml` via <link rel="alternate">.
        let uri = h.srv.uri();
        let added = interact(
            &h,
            &deck_id,
            "add_feed",
            json!({ "url": format!("{uri}/site") }),
        )
        .await;
        assert_eq!(added["status"].as_str(), Some("added"));
        let feed_id = added["feed_id"].as_str().unwrap().to_owned();
        assert!(added["url"].as_str().unwrap().ends_with("/discovered.xml"));

        // `set_feed` updates weight & mute, `set_model`, `set_limits`, `export_config` (private).
        let _ = interact(
            &h,
            &deck_id,
            "set_feed",
            json!({ "feed_id": feed_id, "weight": "more", "muted": true }),
        )
        .await;
        let _ = interact(
            &h,
            &deck_id,
            "set_model",
            json!({ "model": "openai/gpt-5.2-mini" }),
        )
        .await;
        let _ = interact(
            &h,
            &deck_id,
            "set_limits",
            json!({ "min_gap_min": 30, "usd_per_edition": 0.04, "editions_per_day": 12 }),
        )
        .await;
        let exported = interact(&h, &deck_id, "export_config", json!({})).await;
        assert_eq!(
            exported["config"]["model"].as_str(),
            Some("openai/gpt-5.2-mini")
        );
        assert_eq!(exported["config"]["min_gap_min"].as_u64(), Some(30));
        assert_eq!(
            exported["config"]["feeds"][0]["weight"].as_str(),
            Some("more")
        );
        assert_eq!(
            exported["config"]["feeds"][0]["muted"].as_bool(),
            Some(true)
        );

        // Muted feed produces ZERO model calls on tick!
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            h.invoke.call_count(),
            0,
            "muted feed must not trigger model call"
        );

        // Unmute + retry_feed + daily budget error from invoke -> budget_reached banner, never crashes.
        let _ = interact(
            &h,
            &deck_id,
            "set_feed",
            json!({ "feed_id": feed_id, "muted": false }),
        )
        .await;
        let retried = interact(&h, &deck_id, "retry_feed", json!({ "feed_id": feed_id })).await;
        assert_eq!(retried["status"].as_str(), Some("ok"));

        h.invoke.set_responder(Arc::new(|_, _| {
            Err("InvokeError: deck daily budget reached ($0.50)".into())
        }));
        let res = interact(&h, &deck_id, "write_now", json!({})).await;
        assert_eq!(res["status"].as_str(), Some("queued"));

        let d = wait_for_deck(&h, &deck_id, Duration::from_secs(10), |d| {
            let b = latest_data(d)["page"]["banner_md"].as_str().unwrap_or("");
            b.contains("Daily budget reached")
        })
        .await;
        let banner = latest_data(&d)["page"]["banner_md"].as_str().unwrap_or("");
        assert!(
            banner.contains("Daily budget reached"),
            "expected daily budget banner: {banner}"
        );

        // `remove_feed` removes the feed cleanly and script rev stayed at 1 throughout!
        let rem = interact(&h, &deck_id, "remove_feed", json!({ "feed_id": feed_id })).await;
        assert_eq!(rem["status"].as_str(), Some("removed"));
        let d_after = h
            .sup
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap();
        assert_eq!(d_after.runtime.active_rev, Some(1));
        assert_eq!(
            latest_data(&d_after)["config"]["feeds"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[tokio::test]
    async fn front_page_streams_progress_mid_turn_and_readonly_action_bypasses_busy_checkout() {
        let h = setup_template_harness(Arc::new(|_, a| Ok(build_grounded_edition(a)))).await;
        let deck_id = create_and_approve_front_page(&h).await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let f1 = rss_feed(
            "Orbit Weekly",
            &[
                (
                    "orb-1",
                    "https://orbitweekly.example/petrel",
                    "Petrel completes 41-minute flight",
                    "Halcyon Launch brought Petrel back to the pad.",
                    pub_now,
                ),
                (
                    "orb-2",
                    "https://orbitweekly.example/dock",
                    "Station docking test succeeds",
                    "Cargo module berthed on schedule after 12 orbits.",
                    pub_now,
                ),
            ],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f1),
            )
            .mount(&h.srv)
            .await;

        let uri = h.srv.uri();
        let _ = interact(
            &h,
            &deck_id,
            "import_opml",
            json!({ "feeds": [{ "url": format!("{uri}/f1.xml"), "title": "Orbit Weekly" }] }),
        )
        .await;

        // Subscribe to live events before firing write_now.
        let (_hub, _sub_id, mut rx) = h
            .sup
            .ask(SubscribeDeckMsg {
                deck_id: deck_id.clone(),
            })
            .send()
            .await
            .expect("subscribe");

        // Make each invoke slow (450 ms) so a full edition takes >1.3 s across stages.
        h.invoke.set_delay_ms(450);

        // `write_now` MUST return immediately (< 500 ms), never hitting the 15 s interact cap!
        let t0 = Instant::now();
        let wn = interact(&h, &deck_id, "write_now", json!({})).await;
        assert_eq!(wn["status"].as_str(), Some("queued"));
        assert!(
            t0.elapsed() < Duration::from_millis(800),
            "write_now must return immediately, took {:?}",
            t0.elapsed()
        );

        // While the slow invoke step is in flight, a read-only config action (`export_config`)
        // MUST bypass the busy checkout and return immediately without queuing!
        tokio::time::sleep(Duration::from_millis(180)).await;
        let t_ro = Instant::now();
        let exported = interact(&h, &deck_id, "export_config", json!({})).await;
        assert_eq!(exported["deck_id"].as_str(), Some(deck_id.as_str()));
        assert!(
            t_ro.elapsed() < Duration::from_millis(400),
            "export_config must not queue behind busy checkout, took {:?}",
            t_ro.elapsed()
        );

        // Wait for edition 1 to finish streaming.
        let _done = wait_for_deck(&h, &deck_id, Duration::from_secs(12), |d| {
            d.last_snapshot
                .as_ref()
                .and_then(|s| s.data["page"]["masthead_md"].as_str())
                .is_some_and(|m| m.contains("Edition 1") && !m.contains("writing…"))
        })
        .await;

        // Collect all live frames observed on the stream and assert progressive streaming happened!
        let mut saw_writing_banner = false;
        let mut saw_streamed_lead = false;
        while let Ok(ev) = rx.try_recv() {
            if let DeckRuntimeEvent::LiveFrame { frame } = ev {
                let banner = frame.data["page"]["banner_md"].as_str().unwrap_or("");
                let masthead = frame.data["page"]["masthead_md"].as_str().unwrap_or("");
                let lead = frame.data["page"]["lead_md"].as_str().unwrap_or("");
                if banner.contains("Writing edition 1") || masthead.contains("writing…") {
                    saw_writing_banner = true;
                }
                if lead.contains("Petrel completes 41-minute flight")
                    && masthead.contains("writing…")
                {
                    saw_streamed_lead = true;
                }
            }
        }
        assert!(
            saw_writing_banner,
            "expected mid-edition writing progress live frames"
        );
        assert!(
            saw_streamed_lead,
            "expected lead story to stream in before final durable snapshot"
        );
    }

    #[tokio::test]
    async fn front_page_deck_script_check_stubs_invoke_and_propose_preserves_cadence() {
        let h = setup_template_harness(Arc::new(|_, a| Ok(build_grounded_edition(a)))).await;
        let deck_id = create_and_approve_front_page(&h).await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let f1 = rss_feed(
            "Orbit Weekly",
            &[(
                "orb-1",
                "https://orbitweekly.example/petrel",
                "Petrel completes 41-minute flight",
                "Halcyon Launch brought Petrel back to the pad.",
                pub_now,
            )],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f1),
            )
            .mount(&h.srv)
            .await;

        let uri = h.srv.uri();
        let _ = interact(
            &h,
            &deck_id,
            "import_opml",
            json!({ "feeds": [{ "url": format!("{uri}/f1.xml"), "title": "Orbit Weekly" }] }),
        )
        .await;
        // Pause the deck so `import_opml`'s automatic first-edition timer does not fire
        // concurrently while we test `deck_script_check` in isolation.
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::Pause,
            })
            .send()
            .await
            .unwrap();
        let calls_before_check = h.invoke.call_count();

        // Dry-run check on the live deck with feeds present MUST NOT invoke the real model!
        let active = h.store.get_active_script(&deck_id).await.unwrap().unwrap();
        let check = h
            .sup
            .ask(ScriptCheckMsg {
                deck_id: deck_id.clone(),
                code: active.code.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .expect("script check");
        assert!(
            check.ok,
            "script check failed: {:?} {:?}",
            check.type_errors, check.exception
        );
        assert_eq!(
            h.invoke.call_count(),
            calls_before_check,
            "deck_script_check must make zero real invoke calls"
        );

        // Even an arbitrary custom script calling `invoke(...)` directly must be stubbed during dry-run check!
        let custom_invoke_script = r#"
async def collect():
    res = await invoke(
        "Summarize",
        schema={
            "type": "object",
            "properties": {"headline": {"type": "string"}},
            "required": ["headline"],
            "additionalProperties": False,
        },
    )
    deck_emit({"headline": res["headline"]}, durable=False)
"#;
        let custom_check = h
            .sup
            .ask(ScriptCheckMsg {
                deck_id: deck_id.clone(),
                code: custom_invoke_script.to_owned(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .expect("custom script check");
        assert!(
            custom_check.ok,
            "custom invoke dry-run should succeed with stubbed response: {:?} {:?}",
            custom_check.type_errors, custom_check.exception
        );
        assert_eq!(
            h.invoke.call_count(),
            0,
            "stubbed invoke in dry-run must never hit real invoke tool"
        );

        // Proposing rev 2 WITHOUT interval_secs or schedule_cron MUST preserve existing 1800s cadence!
        let prop2 = h
            .store
            .propose_script_with_limits(
                &deck_id,
                active.code.clone(),
                active.declared_actions.clone(),
                Vec::new(),
                None,
                ScriptMode::Oneshot,
                None,
                None,
                "agent:test".into(),
                "preserve cadence test".into(),
            )
            .await
            .unwrap();
        assert_eq!(
            prop2.revision.interval_secs,
            Some(1800),
            "omitting interval_secs on propose must inherit existing 1800s cadence"
        );
        assert_eq!(
            prop2.revision.limits, active.limits,
            "omitting limits on propose must inherit existing limits"
        );
    }

    #[tokio::test]
    async fn front_page_enriches_summary_only_feeds_and_never_leaves_first_edition_empty() {
        // Test 1: Summary-only feed enrichment via `article_read` grounds claims from full article text!
        let h = setup_template_harness(Arc::new(|_, a| {
            let items = a.vars.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            let r0 = items.first().and_then(|v| v["ref"].as_str()).unwrap_or("i1");
            match schema_kind(a) {
                "plan" => Ok(build_grounded_edition(a)),
                "lead" => Ok(json!({
                    "headline": "Petrel telemetry confirms 41-minute burn",
                    "dek": "Full article confirms Pad B recovery.",
                    "sentences": [
                        {
                            "text": "Engineers at Pad B confirmed the 41-minute Petrel burn reached Mach 22.",
                            "refs": [r0]
                        }
                    ]
                })),
                _ => Ok(build_grounded_edition(a)),
            }
        }))
        .await;
        let deck_id = create_and_approve_front_page(&h).await;

        let article_url = format!("{}/articles/petrel-full", h.srv.uri());
        let article_html = r#"<!doctype html><html><head><title>Petrel telemetry confirms 41-minute burn</title></head>
<body><article><h1>Petrel telemetry confirms 41-minute burn</h1>
<p>Engineers at Pad B confirmed the 41-minute Petrel burn reached Mach 22 before returning safely to the recovery deck. Full telemetry packets were released by Halcyon Launch alongside flight recorder charts.</p>
</article></body></html>"#;
        Mock::given(method("GET"))
            .and(path("/articles/petrel-full"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html")
                    .set_body_string(article_html),
            )
            .mount(&h.srv)
            .await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        // Notice RSS description is super short (summary_only) and does NOT mention "Pad B" or "Mach 22"!
        let f1 = rss_feed(
            "Orbit Weekly",
            &[(
                "orb-1",
                &article_url,
                "Petrel telemetry confirms 41-minute burn",
                "Short teaser.",
                pub_now,
            )],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f1),
            )
            .mount(&h.srv)
            .await;

        let uri = h.srv.uri();
        let _ = interact(
            &h,
            &deck_id,
            "import_opml",
            json!({ "feeds": [{ "url": format!("{uri}/f1.xml"), "title": "Orbit Weekly" }] }),
        )
        .await;

        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();

        let d1 = h
            .sup
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap();
        let lead_md = latest_data(&d1)["page"]["lead_md"].as_str().unwrap_or("");
        assert!(
            lead_md.contains("Mach 22") && lead_md.contains("Pad B"),
            "enriched article text must ground claims missing from thin RSS summary: {lead_md}"
        );
        // Verify zero URLs leaked into invoke inputs even after enrichment!
        {
            let recs = h.invoke.recorded.lock();
            for r in recs.iter() {
                let s = serde_json::to_string(&r.items).unwrap();
                assert!(
                    !s.contains("http://") && !s.contains("https://"),
                    "URL leaked to invoke: {s}"
                );
            }
        }
    }

    #[tokio::test]
    async fn front_page_backoff_cleared_by_set_model_and_first_edition_reject_publishes_verified_digest()
     {
        let h = setup_template_harness(Arc::new(|_, a| {
            let items = a
                .vars
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let r0 = items
                .first()
                .and_then(|v| v["ref"].as_str())
                .unwrap_or("i1");
            match schema_kind(a) {
                "plan" => Ok(build_grounded_edition(a)),
                "lead" => Ok(json!({
                    "headline": "Totally made up Mars colony",
                    "dek": "Fabricated.",
                    "sentences": [
                        {"text": "Admiral Kestrel landed on Mars with 999 crew.", "refs": [r0]}
                    ]
                })),
                _ => Ok(build_grounded_edition(a)),
            }
        }))
        .await;
        let deck_id = create_and_approve_front_page(&h).await;

        let pub_now = "Wed, 16 Dec 2026 14:00:00 GMT";
        let f1 = rss_feed(
            "Orbit Weekly",
            &[(
                "orb-1",
                "https://orbitweekly.example/petrel",
                "Petrel completes 41-minute flight",
                "Halcyon Launch brought Petrel back to the pad.",
                pub_now,
            )],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f1),
            )
            .mount(&h.srv)
            .await;

        let uri = h.srv.uri();
        let _ = interact(
            &h,
            &deck_id,
            "import_opml",
            json!({ "feeds": [{ "url": format!("{uri}/f1.xml"), "title": "Orbit Weekly" }] }),
        )
        .await;

        // First edition with 100% rejected draft MUST publish a verified feed digest with findings (never empty)!
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();
        let d1 = h
            .sup
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .unwrap();
        let lead1 = latest_data(&d1)["page"]["lead_md"].as_str().unwrap_or("");
        let banner1 = latest_data(&d1)["page"]["banner_md"].as_str().unwrap_or("");
        assert!(
            lead1.contains("Petrel completes 41-minute flight"),
            "first edition reject must publish grounded feed digest rather than empty page: {lead1}"
        );
        assert!(
            banner1.contains("Partial digest published") && banner1.contains("Kestrel"),
            "validator findings must be shown on verified digest: {banner1}"
        );

        // Now force provider failure -> sets backoff -> scheduled tick with new item emits "Skipped: retrying at"!
        h.invoke
            .set_responder(Arc::new(|_, _| Err("InvokeError: provider down".into())));
        let _ = interact(&h, &deck_id, "write_now", json!({})).await;
        let _d_fail = wait_for_deck(&h, &deck_id, Duration::from_secs(10), |d| {
            let b = latest_data(d)["page"]["banner_md"].as_str().unwrap_or("");
            b.contains("provider down")
        })
        .await;

        // Add a second item to feed 1 and trigger a fast scheduled tick while in backoff.
        h.srv.reset().await;
        let f1_v2 = rss_feed(
            "Orbit Weekly",
            &[
                (
                    "orb-2",
                    "https://orbitweekly.example/dock-2",
                    "Docking adapter passes thermal check",
                    "Thermal vacuum check completed over 6 hours.",
                    "Wed, 16 Dec 2026 14:40:00 GMT",
                ),
                (
                    "orb-1",
                    "https://orbitweekly.example/petrel",
                    "Petrel completes 41-minute flight",
                    "Halcyon Launch brought Petrel back to the pad.",
                    pub_now,
                ),
            ],
        );
        Mock::given(method("GET"))
            .and(path("/f1.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .set_body_string(f1_v2),
            )
            .mount(&h.srv)
            .await;
        // Force feed to be fetched via retry_feed so orb-2 enters pending while backoff is active.
        let feeds = latest_data(&_d_fail)["config"]["feeds"]
            .as_array()
            .unwrap()
            .clone();
        let fid = feeds[0]["id"].as_str().unwrap().to_owned();
        let _ = interact(&h, &deck_id, "retry_feed", json!({ "feed_id": fid })).await;

        // Start deck on a 5s cadence -> scheduled tick fires immediately, hits backoff, and shows visible "Skipped: retrying at" banner!
        h.sup
            .ask(ScheduleSetMsg {
                deck_id: deck_id.clone(),
                interval_secs: Some(5),
                cron: None,
            })
            .send()
            .await
            .unwrap();
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::Start,
            })
            .send()
            .await
            .unwrap();

        let d_skip = wait_for_deck(&h, &deck_id, Duration::from_secs(8), |d| {
            let b = latest_data(d)["page"]["banner_md"].as_str().unwrap_or("");
            b.contains("Skipped:") && b.contains("retrying at")
        })
        .await;
        let skip_banner = latest_data(&d_skip)["page"]["banner_md"]
            .as_str()
            .unwrap_or("");
        assert!(
            skip_banner.contains("Skipped:") && skip_banner.contains("retrying at"),
            "scheduled tick during backoff must emit visible skipped banner: {skip_banner}"
        );
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::Stop,
            })
            .send()
            .await
            .unwrap();

        // Changing model clears backoff immediately!
        let sm = interact(
            &h,
            &deck_id,
            "set_model",
            json!({ "model": "anthropic/claude-haiku-4-5" }),
        )
        .await;
        assert_eq!(sm["backoff_cleared"].as_bool(), Some(true));
        let cp = h.store.get_checkpoint(&deck_id).await.unwrap().unwrap();
        assert_eq!(cp.state["model_fail"]["count"].as_u64(), Some(0));

        // Force failure again, then verify manual RunOnce clears backoff and writes edition 2!
        let _ = interact(&h, &deck_id, "write_now", json!({})).await;
        let _d_fail2 = wait_for_deck(&h, &deck_id, Duration::from_secs(10), |d| {
            let b = latest_data(d)["page"]["banner_md"].as_str().unwrap_or("");
            b.contains("provider down")
        })
        .await;
        h.invoke
            .set_responder(Arc::new(|_, a| Ok(build_grounded_edition(a))));
        let _ = interact(&h, &deck_id, "set_limits", json!({ "min_gap_min": 0 })).await;
        h.sup
            .ask(RuntimeControlMsg {
                deck_id: deck_id.clone(),
                op: RuntimeControlOp::RunOnce,
            })
            .send()
            .await
            .unwrap();
        let cp_after = h.store.get_checkpoint(&deck_id).await.unwrap().unwrap();
        assert_eq!(cp_after.state["model_fail"]["count"].as_u64(), Some(0));
        assert_eq!(
            cp_after.state["edition"]["n"].as_u64(),
            Some(2),
            "manual RunOnce must clear backoff and write edition 2"
        );
    }
}
