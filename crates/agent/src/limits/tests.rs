use super::*;

const NOW: u64 = 1_793_629_470_000; // 2026-11-02T14:24:30Z

fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// Anthropic API-key buckets for one response.
fn anthropic(date: &str, remaining: u64, reset: &str) -> Vec<(String, String)> {
    let r = remaining.to_string();
    h(&[
        ("date", date),
        ("anthropic-ratelimit-tokens-limit", "1000"),
        ("anthropic-ratelimit-tokens-remaining", &r),
        ("anthropic-ratelimit-tokens-reset", reset),
    ])
}

fn row<'a>(snap: &'a UsageLimits, id: &str) -> &'a ProviderLimits {
    snap.providers
        .iter()
        .find(|p| p.id == id)
        .unwrap_or_else(|| panic!("no row {id} in {:?}", snap.providers))
}

const D1: &str = "Mon, 02 Nov 2026 14:24:30 GMT";
const D2: &str = "Mon, 02 Nov 2026 14:24:31 GMT";
const RESET: &str = "2026-11-02T14:25:30Z";

#[test]
fn header_merge_newest_date_wins_tie_goes_to_lowest_remaining() {
    let mut st = State::default();
    assert!(st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D2, 900, RESET),
        NOW
    ));
    // An older response arriving late does not overwrite the newer one.
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D1, 100, RESET),
        NOW + 5,
    );
    let remaining = |st: &State| row(&st.render(NOW + 10), "anthropic:api_key").rates[0].remaining;
    assert_eq!(remaining(&st), 900, "older date loses");
    // Same date: the lower remaining wins, a higher one does not.
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D2, 800, RESET),
        NOW + 6,
    );
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D2, 850, RESET),
        NOW + 7,
    );
    assert_eq!(remaining(&st), 800, "tie → lowest remaining");
    // Another model group is its own bucket.
    st.observe(
        "anthropic",
        "api_key",
        "claude-haiku-5-5",
        200,
        &anthropic(D1, 990, RESET),
        NOW + 8,
    );
    let snap = st.render(NOW + 10);
    let scopes: Vec<_> = row(&snap, "anthropic:api_key")
        .rates
        .iter()
        .map(|r| (r.scope.clone().unwrap(), r.remaining))
        .collect();
    assert_eq!(
        scopes,
        [
            ("claude-haiku".to_owned(), 990),
            ("claude-opus".to_owned(), 800)
        ]
    );
}

#[test]
fn a_passed_reset_reads_full_until_re_observed() {
    let mut st = State::default();
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D1, 100, RESET),
        NOW,
    );
    let reset_ms = 1_793_629_530_000;
    let before = st.render(reset_ms - 1);
    assert_eq!(row(&before, "anthropic:api_key").rates[0].remaining, 100);
    let after = st.render(reset_ms);
    assert_eq!(row(&after, "anthropic:api_key").rates[0].remaining, 1000);
}

#[test]
fn status_transitions_ok_warn_limited_ok_stale() {
    let mut st = State::default();
    let id = "anthropic:api_key";
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D1, 500, RESET),
        NOW,
    );
    assert_eq!(row(&st.render(NOW + 1), id).status, LimitStatus::Ok);

    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D2, 150, RESET),
        NOW + 1_000,
    );
    let s = st.render(NOW + 1_001);
    assert_eq!(row(&s, id).status, LimitStatus::Warn, "≤ 15 % left");
    assert!(
        row(&s, id)
            .message
            .as_deref()
            .unwrap()
            .contains("15 % left")
    );

    let mut limited = anthropic("Mon, 02 Nov 2026 14:24:32 GMT", 0, RESET);
    limited.push(("retry-after".into(), "30".into()));
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        429,
        &limited,
        NOW + 2_000,
    );
    let s = st.render(NOW + 2_001);
    assert_eq!(row(&s, id).status, LimitStatus::Limited);
    assert!(
        row(&s, id)
            .message
            .as_deref()
            .unwrap()
            .starts_with("limited until")
    );
    assert_eq!(
        row(&st.render(NOW + 32_001), id).status,
        LimitStatus::Warn,
        "retry-after passed; the bucket is still empty until its reset"
    );
    assert_eq!(
        row(&st.render(1_793_629_530_000), id).status,
        LimitStatus::Ok,
        "the bucket's reset passed: reads full"
    );

    // A success with no limit headers lifts a fresh 429 — of its own model
    // scope only (review 160-LIM #3: a Haiku 200 never clears an Opus 429).
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        429,
        &limited,
        NOW + 40_000,
    );
    let opus = "claude-opus-5-5";
    assert!(!st.observe("anthropic", "api_key", opus, 500, &[], NOW + 40_001));
    assert!(!st.observe(
        "anthropic",
        "api_key",
        "claude-haiku-5-5",
        200,
        &[],
        NOW + 40_001
    ));
    st.observe(
        "anthropic",
        "api_key",
        "claude-haiku-5-5",
        200,
        &anthropic("Mon, 02 Nov 2026 14:25:10 GMT", 900, RESET),
        NOW + 40_001,
    );
    assert_eq!(
        row(&st.render(NOW + 40_002), id).status,
        LimitStatus::Limited,
        "another scope's 200 keeps the Opus 429"
    );
    assert!(st.observe("anthropic", "api_key", opus, 200, &[], NOW + 40_002));
    assert_ne!(
        row(&st.render(NOW + 40_003), id).status,
        LimitStatus::Limited
    );

    // No call for > 15 minutes since the last observation: stale.
    let s = st.render(NOW + 40_001 + 15 * MIN + 1);
    assert_eq!(row(&s, id).status, LimitStatus::Stale);
}

#[test]
fn window_thresholds_warn_at_75_limited_at_100() {
    let mut st = State::default();
    let codex = |pct: &str| {
        h(&[
            ("x-codex-primary-used-percent", pct),
            ("x-codex-primary-window-minutes", "300"),
            ("x-codex-primary-reset-at", "1793640000"),
        ])
    };
    st.observe("openai", "oauth", "gpt-6.1-sol", 200, &codex("74"), NOW);
    assert_eq!(row(&st.render(NOW), "openai:oauth").status, LimitStatus::Ok);
    st.observe("openai", "oauth", "gpt-6.1-sol", 200, &codex("75"), NOW);
    assert_eq!(
        row(&st.render(NOW), "openai:oauth").status,
        LimitStatus::Warn
    );
    st.observe("openai", "oauth", "gpt-6.1-sol", 200, &codex("100"), NOW);
    let s = st.render(NOW);
    assert_eq!(row(&s, "openai:oauth").status, LimitStatus::Limited);
    assert!(
        row(&s, "openai:oauth")
            .message
            .as_deref()
            .unwrap()
            .starts_with("5-hour limit reached")
    );
    // After the window resets it reads as unused.
    let s = st.render(1_793_640_000_000);
    assert_eq!(row(&s, "openai:oauth").windows[0].used_fraction, 0.0);
}

#[test]
fn polls_fill_rows_failures_keep_last_good() {
    let mut st = State::default();
    let data = PollData {
        windows: vec![UsageWindow {
            id: "primary".into(),
            label: "5-hour".into(),
            used_fraction: 0.3,
            resets_at_ms: Some(NOW + 3_600_000),
            window_secs: Some(18_000),
            history: Vec::new(),
        }],
        plan: Some("pro".into()),
        account: Some("acct-1234".into()),
        ..PollData::default()
    };
    st.apply_poll(Source::Codex, NOW, Ok(data));
    let s = st.render(NOW + 1);
    let r = row(&s, "openai:oauth");
    assert_eq!(
        (r.status, r.plan.as_deref()),
        (LimitStatus::Ok, Some("pro"))
    );
    assert_eq!(r.source, "usage endpoint");

    st.apply_poll(Source::Codex, NOW + 10, Err(PollError::Throttled));
    let s = st.render(NOW + 11);
    let r = row(&s, "openai:oauth");
    assert_eq!(r.status, LimitStatus::Stale, "429: keep last values, stale");
    assert_eq!(r.windows[0].used_fraction, 0.3, "last-good kept");

    st.apply_poll(
        Source::Codex,
        NOW + 20,
        Err(PollError::Hard("login expired — run /login openai".into())),
    );
    let s = st.render(NOW + 21);
    let r = row(&s, "openai:oauth");
    assert_eq!(r.status, LimitStatus::Error);
    assert_eq!(
        r.message.as_deref(),
        Some("login expired — run /login openai")
    );
    assert_eq!(r.windows.len(), 1, "last-good kept on error too");

    // Headers flowing again clear the failure; the row now has both sources.
    st.observe(
        "openai",
        "oauth",
        "gpt-6.1-sol",
        200,
        &h(&[("x-codex-primary-used-percent", "31")]),
        NOW + 30,
    );
    let s = st.render(NOW + 31);
    let r = row(&s, "openai:oauth");
    assert_eq!(
        (r.status, r.source.as_str()),
        (LimitStatus::Ok, "headers + usage endpoint")
    );

    // Codex polls hourly: stale only after two missed polls.
    let s = st.render(NOW + 30 + 119 * MIN);
    assert_eq!(row(&s, "openai:oauth").status, LimitStatus::Ok);
    let s = st.render(NOW + 30 + 121 * MIN);
    assert_eq!(row(&s, "openai:oauth").status, LimitStatus::Stale);
}

fn present(id: &str, provider: &str, a: &'static str, configured: bool) -> Present {
    Present {
        id: id.into(),
        provider: provider.into(),
        label: label(provider, a),
        auth: a,
        configured,
        fixed: None,
        headers: true,
        poll: None,
        account: None,
    }
}

#[test]
fn presence_unavailable_and_not_configured_rows() {
    let mut st = State::default();
    st.apply_presence(vec![
        present("anthropic:api_key", "anthropic", "api_key", true),
        Present {
            fixed: Some("Bedrock exposes no usage meter".into()),
            headers: false,
            ..present("amazon-bedrock", "amazon-bedrock", "aws", true)
        },
        present("openai:oauth", "openai", "oauth", false),
        present("openai:api_key", "openai", "api_key", false),
        present("deepseek:api_key", "deepseek", "api_key", false),
    ]);
    let ids = |st: &State| -> Vec<(String, LimitStatus)> {
        st.render(NOW)
            .providers
            .into_iter()
            .map(|p| (p.id, p.status))
            .collect()
    };
    assert_eq!(
        ids(&st),
        [
            ("anthropic:api_key".into(), LimitStatus::Stale),
            ("amazon-bedrock".into(), LimitStatus::Unavailable),
        ],
        "unconfigured providers without recent calls are omitted"
    );
    st.recent = ["openai".to_owned()].into();
    assert_eq!(
        ids(&st)[2],
        ("openai:api_key".into(), LimitStatus::NotConfigured),
        "one not-configured row per provider with recent calls"
    );
    assert_eq!(ids(&st).len(), 3);
    let s = st.render(NOW);
    assert_eq!(row(&s, "amazon-bedrock").source, "none");
    assert_eq!(
        row(&s, "anthropic:api_key").message.as_deref(),
        Some("no calls observed yet; limits arrive with the next call")
    );
}

#[test]
fn snapshot_round_trip_serves_stale_until_refreshed() {
    let dir = crate::test_dir("limits-snap");
    let path = dir.path().join("limits").join("snapshot.json");
    let mut st = State::default();
    st.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D1, 500, RESET),
        NOW,
    );
    st.apply_poll(
        Source::Codex,
        NOW,
        Ok(PollData {
            plan: Some("plus".into()),
            ..PollData::default()
        }),
    );
    st.budgets = vec![BudgetLimit {
        id: "routine:dreaming".into(),
        label: "dreaming".into(),
        period: "night".into(),
        cap_usd: 25.0,
        spent_usd: 3.5,
        resets_at_ms: None,
    }];
    let before = st.render(NOW + 1);
    save(&path, &before).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "owner-only");
    }
    let restored = State::restore(load(&path).unwrap());
    let after = restored.render(NOW + 1);
    assert_eq!(after.budgets, before.budgets);
    for (a, b) in after.providers.iter().zip(&before.providers) {
        assert_eq!(
            (&a.id, &a.rates, &a.windows, &a.plan),
            (&b.id, &b.rates, &b.windows, &b.plan)
        );
        assert_eq!((&a.source, a.observed_at_ms), (&b.source, b.observed_at_ms));
        assert_eq!(a.status, LimitStatus::Stale, "{} restored → stale", a.id);
    }
    assert_eq!(after.providers.len(), before.providers.len());

    // Fresh data lifts the restored flag.
    let mut restored = restored;
    restored.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D2, 400, RESET),
        NOW + 2,
    );
    assert_eq!(
        row(&restored.render(NOW + 3), "anthropic:api_key").status,
        LimitStatus::Ok
    );
    assert!(load(&dir.path().join("missing.json")).is_none());
}

// region: window history

const HOUR: u64 = 60 * MIN;

fn win(used: f64, resets_at_ms: u64) -> UsageWindow {
    UsageWindow {
        id: "primary".into(),
        label: "5-hour".into(),
        used_fraction: used,
        resets_at_ms: Some(resets_at_ms),
        window_secs: Some(18_000),
        history: Vec::new(),
    }
}

/// `(at_ms, used_fraction)` of the one window.
fn samples(ws: &[UsageWindow]) -> Vec<(u64, f64)> {
    ws[0]
        .history
        .iter()
        .map(|s| (s.at_ms, s.used_fraction))
        .collect()
}

#[test]
fn history_appends_on_change_and_every_five_minutes() {
    let reset = NOW + 4 * HOUR;
    let mut ws = Vec::new();
    merge_windows(&mut ws, vec![win(0.1, reset)], NOW);
    merge_windows(&mut ws, vec![win(0.2, reset)], NOW + 1_000);
    // Unchanged within 5 minutes: skipped.
    merge_windows(&mut ws, vec![win(0.2, reset)], NOW + 4 * MIN);
    assert_eq!(samples(&ws), [(NOW, 0.1), (NOW + 1_000, 0.2)]);
    // Unchanged, 5 minutes after the last sample: recorded.
    merge_windows(&mut ws, vec![win(0.2, reset)], NOW + 1_000 + 5 * MIN);
    assert_eq!(samples(&ws).len(), 3);
    assert_eq!(samples(&ws)[2], (NOW + 1_000 + 5 * MIN, 0.2));
    // Small jitter of the reset (a relative `reset_after`) is the same window.
    merge_windows(&mut ws, vec![win(0.25, reset + 2_000)], NOW + 6 * MIN);
    assert_eq!(samples(&ws).len(), 4);
}

#[test]
fn history_clears_on_a_new_window() {
    let reset = NOW + HOUR;
    let mut ws = Vec::new();
    merge_windows(&mut ws, vec![win(0.5, reset)], NOW);
    merge_windows(&mut ws, vec![win(0.6, reset)], NOW + MIN);
    // The reset moved a whole window forward: fresh history.
    merge_windows(&mut ws, vec![win(0.6, reset + 18_000_000)], NOW + 2 * MIN);
    assert_eq!(samples(&ws), [(NOW + 2 * MIN, 0.6)]);
    // A drop of more than 5 points (same reset): fresh history.
    merge_windows(&mut ws, vec![win(0.58, reset + 18_000_000)], NOW + 3 * MIN);
    assert_eq!(samples(&ws).len(), 2, "a small drop stays");
    merge_windows(&mut ws, vec![win(0.02, reset + 18_000_000)], NOW + 4 * MIN);
    assert_eq!(samples(&ws), [(NOW + 4 * MIN, 0.02)]);
}

#[test]
fn history_caps_at_300_keeping_first_and_newest() {
    let reset = NOW + 1_000 * HOUR;
    let mut ws = Vec::new();
    for i in 0..1_000u64 {
        merge_windows(&mut ws, vec![win(i as f64 * 1e-4, reset)], NOW + i);
        assert!(ws[0].history.len() <= 300);
    }
    let s = samples(&ws);
    assert_eq!(s[0].0, NOW, "first kept");
    assert_eq!(s.last().unwrap().0, NOW + 999, "newest kept");
    assert!(s.windows(2).all(|p| p[0].0 < p[1].0), "oldest first");
    assert!(s.len() > 200, "thinning halves only the older half");
}

#[test]
fn header_and_poll_share_one_history() {
    let mut st = State::default();
    let reset_s = (NOW + 2 * HOUR) / 1_000;
    let header = |pct: &str| {
        h(&[
            ("anthropic-ratelimit-unified-5h-utilization", pct),
            ("anthropic-ratelimit-unified-5h-reset", &reset_s.to_string()),
        ])
    };
    st.observe(
        "anthropic",
        "oauth",
        "claude-opus-5-5",
        200,
        &header("0.2"),
        NOW,
    );
    let poll = PollData {
        windows: vec![UsageWindow {
            id: "five_hour".into(),
            label: "5-hour".into(),
            used_fraction: 0.25,
            resets_at_ms: Some(reset_s * 1_000),
            window_secs: Some(18_000),
            history: Vec::new(),
        }],
        ..PollData::default()
    };
    st.apply_poll(Source::Claude, NOW + MIN, Ok(poll));
    st.observe(
        "anthropic",
        "oauth",
        "claude-opus-5-5",
        200,
        &header("0.3"),
        NOW + 2 * MIN,
    );
    let s = st.render(NOW + 3 * MIN);
    let r = row(&s, "anthropic:oauth");
    let w = r.windows.iter().find(|w| w.id == "five_hour").unwrap();
    assert_eq!(
        samples(std::slice::from_ref(w)),
        [(NOW, 0.2), (NOW + MIN, 0.25), (NOW + 2 * MIN, 0.3)]
    );
    // Past the reset the window reads unused, without the old readings.
    let s = st.render(reset_s * 1_000);
    let w = &row(&s, "anthropic:oauth").windows[0];
    assert!(w.history.is_empty());
}

#[test]
fn history_survives_the_snapshot_and_an_old_snapshot_loads() {
    let dir = crate::test_dir("limits-history");
    let path = dir.path().join("limits").join("snapshot.json");
    let mut st = State::default();
    st.apply_poll(
        Source::Codex,
        NOW,
        Ok(PollData {
            windows: vec![win(0.1, NOW + HOUR)],
            ..PollData::default()
        }),
    );
    st.apply_poll(
        Source::Codex,
        NOW + MIN,
        Ok(PollData {
            windows: vec![win(0.2, NOW + HOUR)],
            ..PollData::default()
        }),
    );
    save(&path, &st.render(NOW + 2 * MIN)).unwrap();
    let mut restored = State::restore(load(&path).unwrap());
    let r = row(&restored.render(NOW + 2 * MIN), "openai:oauth").clone();
    assert_eq!(samples(&r.windows), [(NOW, 0.1), (NOW + MIN, 0.2)]);
    // Fresh data after the restart continues the same history.
    restored.apply_poll(
        Source::Codex,
        NOW + 3 * MIN,
        Ok(PollData {
            windows: vec![win(0.3, NOW + HOUR)],
            ..PollData::default()
        }),
    );
    let r = row(&restored.render(NOW + 3 * MIN), "openai:oauth").clone();
    assert_eq!(samples(&r.windows).len(), 3);

    // A snapshot written before `history` existed.
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for p in json["providers"].as_array_mut().unwrap() {
        for w in p["windows"].as_array_mut().unwrap() {
            w.as_object_mut().unwrap().remove("history");
        }
    }
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let old = load(&path).expect("old snapshot loads");
    let w = &row(&old, "openai:oauth").windows[0];
    assert_eq!((w.used_fraction, w.history.is_empty()), (0.2, true));
}

// endregion

#[test]
fn hub_api_observe_then_snapshot_and_kick_without_pollers() {
    let hub = LimitsHub::default();
    hub.kick(None);
    hub.kick(Some("openai"));
    hub.observe_headers(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D1, 500, RESET),
        now_ms(),
    );
    let snap = hub.snapshot();
    assert_eq!(snap.providers.len(), 1);
    assert_eq!(snap.providers[0].label, "Anthropic API");
    assert!(
        LimitsHub::default().snapshot().providers.is_empty(),
        "tests own their hubs"
    );
}

#[test]
fn limits_config_switches() {
    let cfg: LimitsConfig = serde_json::from_value(serde_json::json!({
        "openai": {"poll": false},
        "anthropic": {"probe": true}
    }))
    .unwrap();
    assert!(!cfg.poll("openai"));
    assert!(cfg.poll("anthropic") && cfg.poll("deepseek"));
    assert!(cfg.probe("anthropic"));
    assert!(
        !LimitsConfig::default().probe("anthropic"),
        "no paid probe by default"
    );
}

#[test]
fn auth_modes() {
    use genai::adapter::AdapterKind;
    use genai::resolver::AuthData;
    let over = AuthData::RequestOverride {
        url: "https://chatgpt.com/backend-api/codex/responses".into(),
        headers: genai::Headers::from(Vec::<(String, String)>::new()),
    };
    assert_eq!(auth_mode(AdapterKind::OpenAIResp, &over, false), "oauth");
    assert_eq!(
        auth_mode(AdapterKind::Anthropic, &AuthData::None, false),
        "api_key"
    );
    assert_eq!(
        auth_mode(AdapterKind::BedrockSigv4, &AuthData::None, false),
        "aws"
    );
    assert_eq!(
        auth_mode(AdapterKind::Xai, &AuthData::Key("t".into()), true),
        "oauth"
    );
}

/// 160 brief §9: ONE `max_tokens: 1` Haiku call through `Backend` (≈ $1.5e-6),
/// then the global hub holds Anthropic rate rows. Needs `ANTHROPIC_API_KEY`.
#[tokio::test]
#[ignore = "live: one paid Anthropic call"]
async fn live_backend_call_fills_anthropic_rows() {
    use futures::StreamExt;
    let dir = crate::test_dir("limits-live");
    let client = genai::Client::builder().build().unwrap();
    let backend = crate::backend::Backend::Genai {
        client,
        auth: crate::supervisor::Auth::stub(dir.path()),
    };
    let resolved = models::Resolved {
        id: "anthropic/claude-haiku-5-5".into(),
        genai: "anthropic::claude-haiku-5-5".into(),
        provider: Some("anthropic".into()),
        model: None,
    };
    let req = genai::chat::ChatRequest::from_user("hi");
    let opts = genai::chat::ChatOptions::default()
        .with_max_tokens(16)
        .with_reasoning_effort(genai::chat::ReasoningEffort::Zero);
    let mut stream = backend
        .stream(&resolved, req, &opts, runtime::SessionId::new())
        .await
        .unwrap();
    while let Some(ev) = stream.next().await {
        ev.unwrap();
    }
    let snap = LimitsHub::global().snapshot();
    let r = row(&snap, "anthropic:api_key");
    let ids: Vec<_> = r.rates.iter().map(|r| r.id.as_str()).collect();
    assert!(
        ids.contains(&"requests") && ids.contains(&"output_tokens"),
        "{r:?}"
    );
    assert!(
        r.rates
            .iter()
            .all(|x| x.scope.as_deref() == Some("claude-haiku"))
    );
    eprintln!(
        "live: {} buckets, requests limit {}",
        r.rates.len(),
        r.rates[0].limit
    );
}

/// B2: While `pause_all` is ON, network limits pollers (usage GETs and the paid
/// Anthropic Haiku probe) make ZERO requests even when kicked, and poll after resume.
#[tokio::test]
async fn pause_all_gates_limits_poller_and_probe() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "label": "sk-or-test",
                "usage": 1.25,
                "limit": 20.0,
                "limit_remaining": 18.75,
                "is_free_tier": false
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("date", D1)
                .insert_header("anthropic-ratelimit-tokens-limit", "1000")
                .insert_header("anthropic-ratelimit-tokens-remaining", "950")
                .insert_header("anthropic-ratelimit-tokens-reset", RESET)
                .set_body_json(serde_json::json!({"id": "msg_1"})),
        )
        .mount(&server)
        .await;

    let scratch = crate::test_dir("limits-pause-all");
    let dir = scratch.path().to_path_buf();
    let gate = runtime::PauseAllGate::load(&dir);
    gate.set(runtime::PauseAll::active(1_000, "test-engine"))
        .unwrap();

    let vault = Arc::new(
        secrets::Vault::open(&dir, secrets::KeyStore::File)
            .await
            .unwrap(),
    );
    vault
        .set("openrouter", "test-or-key", None, "test")
        .await
        .unwrap();
    vault
        .set("anthropic", "test-ant-key", None, "test")
        .await
        .unwrap();
    let auth = Auth::stub(&dir);
    auth.set_vault(Some(vault));

    let hub = LimitsHub::default();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let ctx = Arc::new(Ctx {
        auth,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
        db: open_db(&dir.join("sessions.sqlite")),
        data_dir: dir.clone(),
        pause_all: gate.clone(),
        test_base_url: Some(server.uri()),
    });

    let wake_or = Arc::new(Notify::new());
    let wake_probe = Arc::new(Notify::new());
    hub.inner
        .sources
        .lock()
        .push((Source::OpenRouter, wake_or.clone()));
    hub.inner
        .sources
        .lock()
        .push((Source::Probe, wake_probe.clone()));

    let t_or = tokio::spawn({
        let (hub, ctx, shutdown) = (hub.clone(), ctx.clone(), shutdown.clone());
        async move { hub.run(Source::OpenRouter, ctx, wake_or, shutdown).await }
    });
    let t_probe = tokio::spawn({
        let (hub, ctx, shutdown) = (hub.clone(), ctx.clone(), shutdown.clone());
        async move { hub.run(Source::Probe, ctx, wake_probe, shutdown).await }
    });

    // Yield once so both tasks enter their select loops, then kick both while paused.
    tokio::time::sleep(Duration::from_millis(50)).await;
    hub.kick(None);
    tokio::time::sleep(Duration::from_millis(300)).await;

    let paused_reqs = server.received_requests().await.unwrap();
    assert_eq!(
        paused_reqs.len(),
        0,
        "limits pollers must make ZERO network requests while pause_all is ON, got: {:?}",
        paused_reqs
            .iter()
            .map(|r| (&r.method, r.url.path()))
            .collect::<Vec<_>>()
    );

    // Resume: both OpenRouter usage GET and Anthropic probe POST must run.
    gate.set(runtime::PauseAll::inactive()).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let reqs = server.received_requests().await.unwrap();
        let saw_get = reqs.iter().any(|r| r.url.path() == "/api/v1/key");
        let saw_post = reqs.iter().any(|r| r.url.path() == "/v1/messages");
        if saw_get && saw_post {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected both OpenRouter GET and Probe POST after resume, saw: {:?}",
            reqs.iter()
                .map(|r| (&r.method, r.url.path()))
                .collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), t_or).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), t_probe).await;
}

#[test]
fn representative_claim_stored_rendered_and_restored() {
    let mut st = State::default();
    let hs = h(&[
        ("anthropic-ratelimit-unified-5h-utilization", "0.42"),
        ("anthropic-ratelimit-unified-5h-reset", "1793640000"),
        ("anthropic-ratelimit-unified-7d-utilization", "0.71"),
        ("anthropic-ratelimit-unified-7d-reset", "1794000000"),
        (
            "anthropic-ratelimit-unified-representative-claim",
            "five_hour",
        ),
    ]);
    assert!(st.observe("anthropic", "oauth", "claude-opus-5-5", 200, &hs, NOW));
    let snap = st.render(NOW);
    let r = row(&snap, "anthropic:oauth");
    assert_eq!(r.representative_claim.as_deref(), Some("five_hour"));

    // Persisted snapshot round-trips `representative_claim`.
    let json = serde_json::to_string(&snap).unwrap();
    assert!(json.contains("\"representative_claim\":\"five_hour\""));
    let restored = State::restore(serde_json::from_str(&json).unwrap()).render(NOW);
    assert_eq!(
        row(&restored, "anthropic:oauth")
            .representative_claim
            .as_deref(),
        Some("five_hour")
    );

    // Rows without a representative claim omit the field on the wire.
    let mut plain = State::default();
    plain.observe(
        "anthropic",
        "api_key",
        "claude-opus-5-5",
        200,
        &anthropic(D1, 500, RESET),
        NOW,
    );
    let plain_snap = plain.render(NOW);
    let plain_json = serde_json::to_string(&plain_snap).unwrap();
    assert!(!plain_json.contains("representative_claim"));
    let _: UsageLimits = serde_json::from_str(&plain_json).unwrap();
}

#[test]
fn agy_schedule_rate_limit_and_error_backoff() {
    let mut s = Schedule::new(Source::Agy, NOW, None);
    // Background cadence with worst-case -20% jitter stays >= 5 minutes.
    s.ran(NOW, Outcome::Done, -0.2);
    assert!(
        s.next_due - NOW >= AGY_MIN_INTERVAL_MS,
        "even -20% jitter must be >= 5 min, got {}ms",
        s.next_due - NOW
    );
    // Kicks never fire sooner than 5 minutes after the last run.
    s.kick(NOW + 10_000);
    assert_eq!(s.next_due, NOW + AGY_MIN_INTERVAL_MS);
    s.kick(NOW + 4 * MIN);
    assert_eq!(s.next_due, NOW + AGY_MIN_INTERVAL_MS);

    // Error backoff: 5 -> 10 -> 20 -> 30 -> 30 min; kicks wait out backoff.
    let mut t = NOW + 10 * MIN;
    let mut cool = Vec::new();
    for _ in 0..5 {
        s.ran(t, Outcome::Throttled, 0.0);
        s.kick(t + 1_000);
        cool.push(s.next_due - t);
        t = s.next_due;
    }
    assert_eq!(cool, [5 * MIN, 10 * MIN, 20 * MIN, 30 * MIN, 30 * MIN]);

    // Restart 2 min after last observation preserves >= 5 min spacing on kick.
    let start = NOW + 2 * MIN;
    let mut restarted = Schedule::new(Source::Agy, start + 20_000, Some(NOW));
    restarted.kick(start);
    assert_eq!(restarted.next_due, NOW + AGY_MIN_INTERVAL_MS);
}

#[cfg(unix)]
#[tokio::test]
async fn agy_poll_gating_rate_limit_and_stub_subprocess() {
    use std::os::unix::fs::PermissionsExt;

    let dir = crate::test_dir("limits-agy-poll");
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let count_file = dir.path().join("count");
    let stub = bin_dir.join("agy");
    let script = format!(
        "#!/bin/sh\necho x >> '{}'\nprintf 'Gemini Models\\tWeekly Limit Remaining\\t77%%\\t2026-12-21T10:34:23Z\\nGemini Models\\tFive Hour Limit Remaining\\t94%%\\t2026-12-16T14:36:13Z\\nClaude and GPT models\\tWeekly Limit Remaining\\t100%%\\t1970-01-01T00:00:00Z\\nClaude and GPT models\\tFive Hour Limit Remaining\\t100%%\\t1970-01-01T00:00:00Z\\n'\n",
        count_file.display()
    );
    std::fs::write(&stub, script).unwrap();
    let mut perms = std::fs::metadata(&stub).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stub, perms).unwrap();

    let invocations = || {
        std::fs::read_to_string(&count_file)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };

    let hub = LimitsHub::default();
    let path_env = Some(bin_dir.as_os_str());

    // 1. Neither active agy session nor recent Costs/agy kick -> does not spawn.
    assert_eq!(
        hub.poll_agy_once(dir.path(), path_env, NOW).await,
        Outcome::Done
    );
    assert_eq!(invocations(), 0);
    assert!(hub.snapshot().providers.is_empty());

    // 2. Registering an active agy session gates it on -> spawns once and populates `agy:cli`.
    hub.set_agy_plan("Google AI Ultra");
    let guard = hub.register_agy_session();
    assert_eq!(
        hub.poll_agy_once(dir.path(), path_env, NOW).await,
        Outcome::Done
    );
    assert_eq!(invocations(), 1);

    let snap = hub.inner.state.lock().render(NOW + 1_000);
    let r = row(&snap, "agy:cli");
    assert_eq!(r.provider, "agy");
    assert_eq!(r.label, "Antigravity");
    assert_eq!(r.auth, "cli");
    assert_eq!(r.source, "agy cli");
    assert_eq!(r.plan.as_deref(), Some("Google AI Ultra"));
    assert_eq!(r.status, LimitStatus::Ok);
    assert_eq!(r.observed_at_ms, Some(NOW));
    assert_eq!(r.windows.len(), 4);
    assert!((r.windows[0].used_fraction - 0.23).abs() < 1e-9);
    assert_eq!(r.windows[2].resets_at_ms, None, "epoch reset -> None");

    // 3. `apply_presence` (Source::Local tick) never unconfigures `agy:cli`.
    hub.inner.state.lock().apply_presence(Vec::new());
    let snap2 = hub.inner.state.lock().render(NOW + 2_000);
    assert_eq!(row(&snap2, "agy:cli").status, LimitStatus::Ok);

    // 4. Rate limit: polling again within 5 min skips spawning.
    assert_eq!(
        hub.poll_agy_once(dir.path(), path_env, NOW + 4 * MIN + 59_000)
            .await,
        Outcome::Done
    );
    assert_eq!(invocations(), 1, "must not re-poll before 5 minutes");

    // 5. After 5 minutes, polling runs again.
    assert_eq!(
        hub.poll_agy_once(dir.path(), path_env, NOW + 5 * MIN).await,
        Outcome::Done
    );
    assert_eq!(invocations(), 2);

    // 6. Snapshot restore preserves `agy:cli` source and windows as stale until refreshed.
    let json = serde_json::to_string(&snap).unwrap();
    let restored = State::restore(serde_json::from_str(&json).unwrap()).render(NOW + 5_000);
    let rr = row(&restored, "agy:cli");
    assert_eq!(rr.source, "agy cli");
    assert_eq!(rr.status, LimitStatus::Stale);
    assert_eq!(rr.windows.len(), 4);

    // 7. Dropping the session guard and letting activity expire stops polling.
    drop(guard);
    assert_eq!(
        hub.poll_agy_once(dir.path(), path_env, NOW + 20 * MIN)
            .await,
        Outcome::Done
    );
    assert_eq!(invocations(), 2, "inactive hub must not spawn agy");
}

#[cfg(unix)]
#[tokio::test]
async fn agy_absent_and_unparseable_are_silent_and_keep_cache() {
    use std::os::unix::fs::PermissionsExt;

    let empty_dir = crate::test_dir("limits-agy-absent");
    let hub = LimitsHub::default();
    let _guard = hub.register_agy_session();

    // Absent binary: backs off, sets warned flag once, shows nothing (no error banner).
    assert!(!hub.inner.agy_warned.load(Ordering::Relaxed));
    assert_eq!(
        hub.poll_agy_once(empty_dir.path(), Some(OsStr::new("")), NOW)
            .await,
        Outcome::Throttled
    );
    assert!(hub.inner.agy_warned.load(Ordering::Relaxed));
    assert!(
        hub.snapshot().providers.is_empty(),
        "absent agy must produce no row and no error banner"
    );

    // Unparseable output when cold: also silent (no row, no error banner).
    let bad_dir = crate::test_dir("limits-agy-garbage");
    let bin_dir = bad_dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let stub = bin_dir.join("agy");
    std::fs::write(&stub, "#!/bin/sh\necho 'completely unrelated text'\n").unwrap();
    let mut perms = std::fs::metadata(&stub).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stub, perms).unwrap();

    let hub2 = LimitsHub::default();
    let _g2 = hub2.register_agy_session();
    assert_eq!(
        hub2.poll_agy_once(bad_dir.path(), Some(bin_dir.as_os_str()), NOW)
            .await,
        Outcome::Throttled
    );
    assert!(
        hub2.snapshot().providers.is_empty(),
        "unparseable agy output when cold must show nothing"
    );

    // Unparseable output when warm: keeps last cached values + timestamp with NO error banner.
    let cached = agy::parse_usage_output(
        "Gemini Models\tWeekly Limit Remaining\t77%\t2026-12-21T10:34:23Z\n",
    )
    .unwrap();
    hub2.observe_agy(cached, "agy cli", NOW);
    assert!(!hub2.inner.agy_warned.load(Ordering::Relaxed));
    assert_eq!(
        hub2.poll_agy_once(bad_dir.path(), Some(bin_dir.as_os_str()), NOW + 6 * MIN)
            .await,
        Outcome::Throttled
    );
    let snap = hub2.inner.state.lock().render(NOW + 6 * MIN);
    let r = row(&snap, "agy:cli");
    assert_ne!(r.status, LimitStatus::Error, "never show an error banner");
    assert_eq!(
        r.observed_at_ms,
        Some(NOW),
        "keeps original cached timestamp"
    );
    assert_eq!(r.windows.len(), 1);
    assert!((r.windows[0].used_fraction - 0.23).abs() < 1e-9);
}
