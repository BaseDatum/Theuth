//! `article_read` read-only agent tool (design doc 249 §9.6, §9.7, §9.8, D12, D16, D17, D18).
//!
//! Fetches full article text on demand using `scrape::Scrape`, extracts main-content links
//! with anchor text & sentence context plus images, classifies paywall/login/partial/error
//! statuses without raising, caches entries in `<data_dir>/cache/articles.sqlite`, binds
//! items, and paces live requests with a 2 s per-host gap.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use kameo::actor::ActorRef;
use schemars::JsonSchema;
use scrape::{
    ArticleImage, ArticleLink, ArticleStatus, Scrape, classify_article, classify_scrape_error,
    extract_article_images, extract_article_links,
};
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use url::Url;
use web::compact::{CompactOptions, compact};
use web::fetch::cut;
use web::tools::Source;

use crate::article_cache::{ArticleCache, CachedArticle, HostPacer, is_fresh};
use crate::frontpage::ResolvedItemBinding;
use crate::owner::{DeckSupervisor, ResolveArticleRefMsg, ResolveArticleUrlMsg};

/// Default character cap per article (249 §9.6, §9.8).
pub const DEFAULT_ARTICLE_MAX_CHARS: usize = 20_000;
/// Maximum items read in a single story `article_read(ref=story)` call (249 §9.6, D17).
pub const MAX_STORY_ARTICLES: usize = 6;
/// Timeout for a single live article scrape (30 s, 249 P3-4).
pub const ARTICLE_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Arguments for [`ArticleReadTool`] (249 §9.6).
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ArticleReadArgs {
    /// A front-page item or story reference (link, attachment id, or bare `it-`/`st-` id).
    /// Provide exactly one of `ref` or `url`.
    #[serde(default, rename = "ref")]
    pub ref_link: Option<String>,
    /// Any `http(s)` URL (e.g. a link an article mentions). Provide exactly one of `ref` or `url`.
    #[serde(default)]
    pub url: Option<String>,
    /// Text cap in characters per article (default 20 000; stories share 3 × this).
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Character offset for paging through a long article (`next_offset`).
    #[serde(default)]
    pub offset: Option<usize>,
    /// When true, bypass cache freshness and revalidate via conditional GET / live fetch.
    #[serde(default)]
    pub refresh: Option<bool>,
    /// When true, force the embedded browser render tier (as `scrape_url` does).
    #[serde(default)]
    pub rendered: Option<bool>,
}

/// Feed summary fallback attached when a known feed item is not `ok` (249 §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArticleFallback {
    pub summary: String,
    pub from: String,
}

/// One article result returned by `article_read` (249 §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SingleArticleResult {
    pub status: ArticleStatus,
    pub url: String,
    pub final_url: String,
    pub canonical: Option<String>,
    /// Canonical `theuth://decks/<deck>/items/<it-id>` link when the URL is a known feed item.
    pub item: Option<String>,
    pub title: Option<String>,
    pub byline: Option<String>,
    pub published: Option<String>,
    pub site: Option<String>,
    pub lang: Option<String>,
    pub text: String,
    pub chars: usize,
    pub next_offset: Option<usize>,
    pub links: Vec<ArticleLink>,
    pub images: Vec<ArticleImage>,
    pub issue: Option<String>,
    pub fallback: Option<ArticleFallback>,
    pub cached: bool,
    pub fetched_at: String,
    pub tier: String,
}

/// Multi-article result when `article_read` is given a story ref (249 §9.6, D17).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoryArticlesResult {
    pub status: String,
    pub story: String,
    pub articles: Vec<SingleArticleResult>,
}

/// Core article-reading engine shared by [`ArticleReadTool`] and unit tests.
#[derive(Clone)]
pub struct ArticleReader {
    pub scrape: Arc<Scrape>,
    pub cache: ArticleCache,
    pub pacer: HostPacer,
    pub timeout: Duration,
}

impl ArticleReader {
    /// Construct an [`ArticleReader`] with the standard 2 s per-host gap and 30 s timeout.
    #[must_use]
    pub fn new(scrape: Arc<Scrape>, cache: ArticleCache) -> Self {
        Self {
            scrape,
            cache,
            pacer: HostPacer::default(),
            timeout: ARTICLE_READ_TIMEOUT,
        }
    }

    /// Read one article URL (with optional front-page item binding), using the cache
    /// first and enforcing the per-host gap on live fetches. Never raises for HTTP,
    /// paywall, timeout, or extraction outcomes.
    pub async fn read_one(
        &self,
        raw_url: &str,
        binding: Option<&ResolvedItemBinding>,
        max_chars: usize,
        offset: usize,
        refresh: bool,
        rendered: bool,
    ) -> SingleArticleResult {
        let now = Utc::now();
        let trimmed = raw_url.trim();
        let fallback_for = |status: ArticleStatus| -> Option<ArticleFallback> {
            if status == ArticleStatus::Ok {
                return None;
            }
            binding.map(|b| ArticleFallback {
                summary: b.summary.clone(),
                from: format!("{} feed", b.feed_name),
            })
        };

        let parsed_url = match Url::parse(trimmed) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => u,
            _ => {
                return SingleArticleResult {
                    status: ArticleStatus::Blocked,
                    url: trimmed.to_owned(),
                    final_url: trimmed.to_owned(),
                    canonical: None,
                    item: binding.map(|b| b.ref_link.clone()),
                    title: None,
                    byline: None,
                    published: None,
                    site: None,
                    lang: None,
                    text: String::new(),
                    chars: 0,
                    next_offset: None,
                    links: Vec::new(),
                    images: Vec::new(),
                    issue: Some(format!("invalid or non-http(s) URL: {trimmed:?}")),
                    fallback: fallback_for(ArticleStatus::Blocked),
                    cached: false,
                    fetched_at: now.to_rfc3339(),
                    tier: "fetch".to_owned(),
                };
            }
        };

        let url_key = web::feed::url_cache_key(parsed_url.as_str());
        if let Some(b) = binding {
            let _ = self.cache.bind_item(&url_key, &b.deck_id, &b.item_id).await;
        }

        // 1. Check cache when not refreshing and not forcing rendered over a fetch-tier entry.
        let cached_entry = self.cache.get(&url_key).await.ok().flatten();
        if !refresh
            && let Some(ref entry) = cached_entry
            && (!rendered || entry.tier == "render")
            && is_fresh(entry.status, &entry.fetched_at, now)
        {
            return build_result_from_cached(entry, binding, max_chars, offset, true);
        }

        // 2. Pace live request per host (2 s gap, 249 §9.8).
        if let Some(host) = parsed_url.host_str() {
            self.pacer.wait(host).await;
        }

        // 3. On `refresh=true`, attempt conditional GET revalidation if we have validators.
        if refresh
            && !rendered
            && let Some(ref prev) = cached_entry
            && (prev.etag.is_some() || prev.last_modified.is_some())
            && let Ok(Ok(raw)) = tokio::time::timeout(
                self.timeout,
                self.scrape.fetcher().request_feed(
                    parsed_url.as_str(),
                    prev.etag.as_deref(),
                    prev.last_modified.as_deref(),
                ),
            )
            .await
            && raw.status == 304
        {
            let refreshed_at = Utc::now().to_rfc3339();
            let _ = self.cache.mark_revalidated(&url_key, &refreshed_at).await;
            let mut updated = prev.clone();
            updated.fetched_at = refreshed_at;
            return build_result_from_cached(&updated, binding, max_chars, offset, true);
        }

        // 4. Live scrape via `Scrape::scrape_url` (no cookies; anonymous fetch, D18).
        let fetched_at = Utc::now().to_rfc3339();
        let scrape_out = tokio::time::timeout(
            self.timeout,
            self.scrape
                .scrape_url(&parsed_url, rendered, true, Source::Auto, None),
        )
        .await;

        let entry = match scrape_out {
            Err(_) => CachedArticle {
                url_key: url_key.clone(),
                url: parsed_url.to_string(),
                final_url: parsed_url.to_string(),
                canonical: None,
                status: ArticleStatus::Timeout,
                title: None,
                byline: None,
                published: None,
                site: None,
                lang: None,
                text: String::new(),
                chars: 0,
                links: Vec::new(),
                images: Vec::new(),
                issue: Some("request timed out".to_owned()),
                etag: None,
                last_modified: None,
                tier: if rendered { "render" } else { "fetch" }.to_owned(),
                fetched_at,
            },
            Ok(Err(e)) => {
                let (status, issue) = classify_scrape_error(&e.to_string());
                CachedArticle {
                    url_key: url_key.clone(),
                    url: parsed_url.to_string(),
                    final_url: parsed_url.to_string(),
                    canonical: None,
                    status,
                    title: None,
                    byline: None,
                    published: None,
                    site: None,
                    lang: None,
                    text: String::new(),
                    chars: 0,
                    links: Vec::new(),
                    images: Vec::new(),
                    issue: Some(issue),
                    etag: None,
                    last_modified: None,
                    tier: if rendered { "render" } else { "fetch" }.to_owned(),
                    fetched_at,
                }
            }
            Ok(Ok(page)) => {
                let feed_sum_len = binding.map(|b| b.summary.chars().count());
                let (status, issue) = classify_article(&page, feed_sum_len);
                let final_base = Url::parse(&page.url).unwrap_or_else(|_| parsed_url.clone());
                let compacted = compact(
                    &page.markdown,
                    &CompactOptions {
                        fold_links: false,
                        keep_images: true,
                    },
                );
                let text = compacted.text;
                let links = extract_article_links(&text, &final_base);
                let images = extract_article_images(&text, &page.html, &final_base);
                let chars = text.chars().count();
                let canonical = page.meta.canonical.clone();
                let site = page
                    .meta
                    .site_name
                    .clone()
                    .or_else(|| binding.map(|b| b.feed_name.clone()));

                CachedArticle {
                    url_key: url_key.clone(),
                    url: parsed_url.to_string(),
                    final_url: page.url,
                    canonical,
                    status,
                    title: page.title.or(page.meta.title),
                    byline: page.meta.author,
                    published: page.meta.published,
                    site,
                    lang: page.meta.lang,
                    text,
                    chars,
                    links,
                    images,
                    issue,
                    etag: None,
                    last_modified: None,
                    tier: page.tier.to_owned(),
                    fetched_at,
                }
            }
        };

        let _ = self.cache.put(&entry).await;
        if let Some(canon) = entry.canonical.as_deref() {
            let canon_key = web::feed::url_cache_key(canon);
            if canon_key != url_key
                && let Some(b) = binding
            {
                let _ = self
                    .cache
                    .bind_item(&canon_key, &b.deck_id, &b.item_id)
                    .await;
            }
        }
        build_result_from_cached(&entry, binding, max_chars, offset, false)
    }
}

fn build_result_from_cached(
    entry: &CachedArticle,
    binding: Option<&ResolvedItemBinding>,
    max_chars: usize,
    offset: usize,
    cached: bool,
) -> SingleArticleResult {
    let cap = max_chars.max(200);
    let windowed = cut(&entry.text, offset, cap);
    let fallback = if entry.status == ArticleStatus::Ok {
        None
    } else {
        binding.map(|b| ArticleFallback {
            summary: b.summary.clone(),
            from: format!("{} feed", b.feed_name),
        })
    };
    SingleArticleResult {
        status: entry.status,
        url: entry.url.clone(),
        final_url: entry.final_url.clone(),
        canonical: entry.canonical.clone(),
        item: binding.map(|b| b.ref_link.clone()),
        title: entry.title.clone(),
        byline: entry.byline.clone(),
        published: entry.published.clone(),
        site: entry.site.clone(),
        lang: entry.lang.clone(),
        text: windowed.text,
        chars: entry.chars,
        next_offset: windowed.next_offset,
        links: entry.links.clone(),
        images: entry.images.clone(),
        issue: entry.issue.clone(),
        fallback,
        cached,
        fetched_at: entry.fetched_at.clone(),
        tier: entry.tier.clone(),
    }
}

/// Format untrusted article content for the text half of `ToolOutput` (quoted material, 249 §9.6).
fn format_single_text(r: &SingleArticleResult) -> String {
    let title = r.title.as_deref().unwrap_or(&r.final_url);
    let mut out = format!(
        "ARTICLE [{}] {} ({}) — {} chars, {} links, {} images, cached={}",
        r.status.as_str(),
        title,
        r.final_url,
        r.chars,
        r.links.len(),
        r.images.len(),
        r.cached
    );
    if let Some(issue) = &r.issue {
        out.push_str(&format!("\nISSUE: {issue}"));
    }
    if let Some(fb) = &r.fallback {
        out.push_str(&format!("\nFALLBACK ({}): {}", fb.from, fb.summary));
    }
    if !r.text.is_empty() {
        out.push_str("\n<article_content untrusted=\"true\">\n");
        out.push_str(&r.text);
        out.push_str("\n</article_content>");
    }
    out
}

/// `article_read` agent tool (read-only, registered beside `frontpage_search` and `frontpage_get`).
pub struct ArticleReadTool {
    pub actor: ActorRef<DeckSupervisor>,
    pub reader: ArticleReader,
}

#[async_trait::async_trait]
impl Tool for ArticleReadTool {
    const NAME: &'static str = "article_read";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = ArticleReadArgs;

    fn description(&self) -> String {
        "Read the full text, body links (with anchor text and sentence context), and images of \
         a front-page item, story (reads up to 6 items in cite order), or any http(s) URL on demand. \
         Pass exactly one of `ref` or `url`. Serves from the engine-local article cache when fresh \
         and enforces a 2 s per-host gap on live fetches. Never sends user cookies; paywalled \
         articles return status=\"paywalled\" with the feed summary in `fallback`. Never raises \
         for HTTP, paywall, or not-found outcomes."
            .to_owned()
    }

    async fn call(&self, a: ArticleReadArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let has_ref = a
            .ref_link
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let has_url = a
            .url
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if has_ref == has_url {
            let err_val = serde_json::json!({
                "status": "error",
                "issue": "pass exactly one of `ref` or `url`",
            });
            return Ok(ToolOutput {
                is_error: false,
                structured: Some(err_val),
                ..ToolOutput::ok("article_read error: pass exactly one of `ref` or `url`")
            });
        }

        let max_chars = a
            .max_chars
            .unwrap_or(DEFAULT_ARTICLE_MAX_CHARS)
            .clamp(200, 200_000);
        let offset = a.offset.unwrap_or(0);
        let refresh = a.refresh.unwrap_or(false);
        let rendered = a.rendered.unwrap_or(false);

        if let Some(raw_ref) = a
            .ref_link
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let resolved = self
                .actor
                .ask(ResolveArticleRefMsg {
                    raw_ref: raw_ref.to_owned(),
                })
                .send()
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            match resolved {
                Err((status, why)) => {
                    let payload = serde_json::json!({
                        "status": status,
                        "ref": raw_ref,
                        "why": why,
                    });
                    return Ok(ToolOutput {
                        is_error: false,
                        structured: Some(payload),
                        ..ToolOutput::ok(format!("article_read {status} for {raw_ref}: {why}"))
                    });
                }
                Ok((Some(story_ref), bindings)) => {
                    let total_budget = max_chars.saturating_mul(3);
                    let count = bindings.len().min(MAX_STORY_ARTICLES);
                    let per_article_cap = total_budget
                        .checked_div(count)
                        .map_or(max_chars, |per| per.min(max_chars).max(500));
                    let mut articles = Vec::with_capacity(count);
                    for b in bindings.into_iter().take(MAX_STORY_ARTICLES) {
                        let art = web::fetch::scope_session(
                            cx.session,
                            self.reader.read_one(
                                &b.link,
                                Some(&b),
                                per_article_cap,
                                0,
                                refresh,
                                rendered,
                            ),
                        )
                        .await;
                        articles.push(art);
                    }
                    let summary = articles
                        .iter()
                        .map(format_single_text)
                        .collect::<Vec<_>>()
                        .join("\n\n---\n\n");
                    let resp = StoryArticlesResult {
                        status: "ok".to_owned(),
                        story: story_ref,
                        articles,
                    };
                    return Ok(ToolOutput {
                        is_error: false,
                        structured: serde_json::to_value(&resp).ok(),
                        ..ToolOutput::ok(summary)
                    });
                }
                Ok((None, bindings)) => {
                    let Some(b) = bindings.into_iter().next() else {
                        let payload = serde_json::json!({
                            "status": "not_found",
                            "ref": raw_ref,
                            "why": "item not found",
                        });
                        return Ok(ToolOutput {
                            is_error: false,
                            structured: Some(payload),
                            ..ToolOutput::ok(format!("article_read not_found for {raw_ref}"))
                        });
                    };
                    let res = web::fetch::scope_session(
                        cx.session,
                        self.reader.read_one(
                            &b.link,
                            Some(&b),
                            max_chars,
                            offset,
                            refresh,
                            rendered,
                        ),
                    )
                    .await;
                    let text = format_single_text(&res);
                    return Ok(ToolOutput {
                        is_error: false,
                        structured: serde_json::to_value(&res).ok(),
                        ..ToolOutput::ok(text)
                    });
                }
            }
        }

        let raw_url = a.url.as_deref().map(str::trim).unwrap_or("");
        let binding = self
            .actor
            .ask(ResolveArticleUrlMsg {
                url: raw_url.to_owned(),
            })
            .send()
            .await
            .ok()
            .flatten();
        let res = web::fetch::scope_session(
            cx.session,
            self.reader.read_one(
                raw_url,
                binding.as_ref(),
                max_chars,
                offset,
                refresh,
                rendered,
            ),
        )
        .await;
        let text = format_single_text(&res);
        Ok(ToolOutput {
            is_error: false,
            structured: serde_json::to_value(&res).ok(),
            ..ToolOutput::ok(text)
        })
    }
}
