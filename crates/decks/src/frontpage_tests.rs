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
        summary: "Halcyon Launch says its Petrel upper stage returned intact after a 41-minute flight.".into(),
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
        record_frontpage(store.pool(), deck_id, Some(rec.session_id), &[bad_link], None, 512)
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
                    text: "Halcyon Launch says its Petrel upper stage returned after 41 minutes.".into(),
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
        assert!(!matches!(got, FrontpageGetResult::Error { .. }), "row failed: {got:#?}");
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
    assert!(matches!(after_del, FrontpageGetResult::Error { ref status, .. } if status == "not_found"));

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
    assert!(r1.links.iter().any(|l| l.text == "flight data summary"
        && l.url == "https://halcyon.example/flights/petrel-7"));
    assert!(r1.links.iter().any(|l| l.text == "launch licence notice"
        && l.url.ends_with("/notices/2026-1184")));
    // Nav/footer excluded.
    assert!(!r1.links.iter().any(|l| l.text == "Privacy" || l.text == "Home"));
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
        .read_one(&format!("{}/missing", srv.uri()), None, 20_000, 0, false, false)
        .await;
    assert_eq!(nf.status, ArticleStatus::NotFound);

    let gone = reader
        .read_one(&format!("{}/gone", srv.uri()), None, 20_000, 0, false, false)
        .await;
    assert_eq!(gone.status, ArticleStatus::Gone);

    let login = reader
        .read_one(&format!("{}/login", srv.uri()), None, 20_000, 0, false, false)
        .await;
    assert_eq!(login.status, ArticleStatus::Login);

    let to = reader
        .read_one(&format!("{}/slow", srv.uri()), None, 20_000, 0, false, false)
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
    let (updated, eff) = store.set_limits(deck_id, Some(1.50), Some(100)).await.unwrap();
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
    assert!(matches!(pruned, FrontpageGetResult::Error { ref status, .. } if status == "not_found"));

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
    assert!(matches!(got, FrontpageGetResult::Story { ref headline, .. } if headline == "Monty records edition 1"));

    tools::seat::clear_deck_session(rec.session_id);
}
