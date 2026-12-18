//! The `meetings` search category (66 §10, phase 5): titles nucleo-ranked
//! like the other owners, transcript segments through the FTS index that
//! `meeting_search` already uses, one hit per meeting as a `SearchPage`.

use std::collections::HashMap;
use std::sync::Arc;

use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use search::{FuzzyMatcher, SearchPage, SearchScope, SearchText, TextMatch};
use serde::{Deserialize, Serialize};

use crate::store::{MeetingSummary, Store};
use crate::{Meeting, MeetingId};

/// Meetings whose titles are matched per query.
const MAX_MEETINGS: u32 = 500;
const SNIPPET_CHARS: usize = 160;

/// One meeting that matched.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MeetingSearchHit {
    /// The meeting as `meeting_list` shows it.
    pub meeting: MeetingSummary,
    /// `field` is `title` or `transcript` (the best segment; `ranges` may be empty).
    pub r#match: TextMatch,
    /// Project label of this meeting (design 233 §8).
    #[serde(default)]
    pub project: Option<String>,
}

/// `ask` → `Result<SearchPage<MeetingSearchHit>, String>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchMeetings {
    /// Fuzzy query (fzf syntax) for titles; whole words for the transcript index. Blank → ready and empty.
    pub query: String,
    /// Hits per page; defaults and caps per the shared search limits.
    pub limit: Option<u32>,
}

impl Message<SearchMeetings> for Meeting {
    type Reply = DelegatedReply<Result<SearchPage<MeetingSearchHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchMeetings,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let store = self.store.clone();
        tokio::spawn(async move {
            tx.send(Ok(search_meetings_scoped(
                &store,
                &m.query,
                m.limit,
                &SearchScope::default(),
            )
            .await))
        });
        reply
    }
}

/// `ask` → `Result<SearchPage<MeetingSearchHit>, String>`: scoped meeting search
/// (design 233 §8), applying `project IN (...)` in SQL before the 500-meeting cap.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchMeetingsScoped {
    /// Fuzzy query (fzf syntax) for titles; whole words for the transcript index. Blank → ready and empty.
    pub query: String,
    /// Hits per page; defaults and caps per the shared search limits.
    pub limit: Option<u32>,
    /// Project/unfiled/archived scope applied in SQL before `MAX_MEETINGS` and `limit`.
    #[serde(default)]
    pub scope: SearchScope,
}

impl Message<SearchMeetingsScoped> for Meeting {
    type Reply = DelegatedReply<Result<SearchPage<MeetingSearchHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchMeetingsScoped,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let store = self.store.clone();
        tokio::spawn(async move {
            tx.send(Ok(search_meetings_scoped(
                &store, &m.query, m.limit, &m.scope,
            )
            .await))
        });
        reply
    }
}

/// Human title: `title`, else the process name (§8).
pub fn title_of(m: &MeetingSummary) -> &str {
    m.title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(&m.process_name)
}

/// Title hits (nucleo) and transcript hits (FTS, best rank first, one per
/// meeting); score desc, started desc; `limit + 1` rows set `has_more`.
pub async fn search_meetings(
    store: &Arc<Store>,
    query: &str,
    limit: Option<u32>,
) -> SearchPage<MeetingSearchHit> {
    search_meetings_scoped(store, query, limit, &SearchScope::default()).await
}

/// Scoped meeting search (design 233 §8.2): SQL `project IN (...)` runs before
/// the [`MAX_MEETINGS`] cap and before FTS `SEARCH_CAP`.
pub async fn search_meetings_scoped(
    store: &Arc<Store>,
    query: &str,
    limit: Option<u32>,
    scope: &SearchScope,
) -> SearchPage<MeetingSearchHit> {
    let limit = search::limit(limit);
    if let Err(e) = search::validate_query(query) {
        return SearchPage::error(e);
    }
    let query = query.trim().to_owned();
    if query.is_empty() {
        return SearchPage::ready(Vec::new(), limit);
    }
    let meetings = match store.list_scoped(MAX_MEETINGS, scope).await {
        Ok(m) => m,
        Err(e) => return SearchPage::error(format!("{e:#}")),
    };
    let segments = store.search_scoped(&query, scope).await.unwrap_or_default();
    let matched = tokio::task::spawn_blocking(move || {
        let mut m = FuzzyMatcher::new(&query);
        let by_id: HashMap<MeetingId, &MeetingSummary> =
            meetings.iter().map(|s| (s.id, s)).collect();
        // (score, meeting, match)
        let mut hits: Vec<(u32, &MeetingSummary, TextMatch)> = Vec::new();
        for s in &meetings {
            let title = SearchText::new(title_of(s).to_owned());
            if let Some((score, r#match)) = m.matched(&title, "title", SNIPPET_CHARS) {
                hits.push((score, s, r#match));
            }
        }
        for seg in &segments {
            if hits.iter().any(|(_, s, _)| s.id == seg.meeting) {
                continue;
            }
            let Some(summary) = by_id.get(&seg.meeting) else {
                continue;
            };
            // The FTS snippet marks matches with `[…]`; nucleo re-finds them for ranges.
            let plain = SearchText::new(seg.snippet.replace(['[', ']'], ""));
            let (score, r#match) = m.matched(&plain, "transcript", SNIPPET_CHARS).unwrap_or((
                1,
                TextMatch {
                    field: "transcript".into(),
                    snippet: plain.as_str().to_owned(),
                    ranges: Vec::new(),
                },
            ));
            hits.push((score, summary, r#match));
        }
        hits.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.started_at.cmp(&a.1.started_at))
        });
        hits.truncate(limit as usize + 1);
        let hits = hits
            .into_iter()
            .map(|(_, s, r#match)| MeetingSearchHit {
                project: s.project.clone(),
                meeting: s.clone(),
                r#match,
            })
            .collect();
        SearchPage::ready(hits, limit)
    })
    .await;
    matched.unwrap_or_else(|e| SearchPage::error(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Manifest;
    use crate::transcript::{Segment, Transcript};
    use crate::{MeetingState, ProcessInfo, Track};
    use search::PageState;

    async fn meeting(store: &Store, title: Option<&str>, started: &str) -> MeetingId {
        let mut m = Manifest::new(
            MeetingId::new(),
            ProcessInfo {
                pid: 1,
                name: "Zoom".into(),
                bundle_id: None,
                active: true,
            },
            started.into(),
        );
        m.title = title.map(str::to_owned);
        m.state = MeetingState::Done;
        store.create(&m).await.unwrap();
        m.id
    }

    /// Phase 5 row: a title hit, a segment hit, `has_more`.
    #[tokio::test]
    async fn title_and_segment_hits_page() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).await.unwrap());
        let planning = meeting(&store, Some("Weekly planning"), "2026-09-23T10:00:00Z").await;
        let standup = meeting(&store, None, "2026-09-22T10:00:00Z").await;
        let _other = meeting(&store, Some("Retro"), "2026-09-21T10:00:00Z").await;
        store
            .index_transcript(&Transcript {
                meeting: standup,
                speakers: vec![],
                segments: vec![Segment {
                    id: 0,
                    track: Track::Mic,
                    speaker: "me".into(),
                    t0_ms: 0,
                    t1_ms: 4_000,
                    text: "let us move planning to thursday".into(),
                    words: vec![],
                }],
                reviewed_at: None,
                summarized_at: None,
                diarized: false,
                note: None,
            })
            .await
            .unwrap();

        let page = search_meetings(&store, "planning", None).await;
        assert_eq!(page.state, PageState::Ready, "{page:?}");
        let ids: Vec<MeetingId> = page.hits.iter().map(|h| h.meeting.id).collect();
        assert_eq!(ids, [planning, standup], "{page:?}");
        assert_eq!(page.hits[0].r#match.field, "title");
        assert_eq!(page.hits[1].r#match.field, "transcript");
        assert_eq!(title_of(&page.hits[1].meeting), "Zoom");
        assert!(
            page.hits[1].r#match.snippet.contains("planning"),
            "{page:?}"
        );
        assert!(!page.has_more);

        let page = search_meetings(&store, "planning", Some(1)).await;
        assert_eq!(page.hits.len(), 1);
        assert!(page.has_more);
        assert!(search_meetings(&store, "", None).await.hits.is_empty());
    }

    /// 233 §8.2: SQL `project IN (...)` runs BEFORE `MAX_MEETINGS` (500), so a
    /// Project B meeting older than 505 Project A meetings is still found.
    #[tokio::test]
    async fn scope_applies_in_sql_before_500_meeting_cap() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path()).await.unwrap());

        // Oldest meeting belongs to Project B.
        let mut old_b = Manifest::new(
            MeetingId::new(),
            ProcessInfo {
                pid: 1,
                name: "Zoom".into(),
                bundle_id: None,
                active: true,
            },
            "2025-01-01T10:00:00Z".into(),
        );
        old_b.title = Some("Quarterly planning review".into());
        old_b.project = Some("Project B".into());
        old_b.state = MeetingState::Done;
        store.create(&old_b).await.unwrap();

        // Insert 505 newer Project A rows directly into `meetings` so the test stays fast.
        for i in 0..505u32 {
            let started = format!(
                "2026-09-{:02}T{:02}:{:02}:00Z",
                1 + (i / 1440),
                (i / 60) % 24,
                i % 60
            );
            sqlx::query(
                "INSERT INTO meetings (id, started_at, ended_at, title, session, process_name, duration_ms, state, project) \
                 VALUES (?, ?, NULL, ?, ?, 'Zoom', 1000, '\"Done\"', 'Project A')",
            )
            .bind(MeetingId::new().to_string())
            .bind(started)
            .bind("Quarterly planning review")
            .bind(runtime::SessionId::new().to_string())
            .execute(store.pool())
            .await
            .unwrap();
        }

        // Scoped to Project B must return old_b even though >500 newer Project A meetings exist.
        let scope_b = SearchScope {
            projects: Some(vec!["Project B".into()]),
            include_unfiled: None,
            include_archived: None,
        };
        let page = search_meetings_scoped(&store, "Quarterly planning", Some(5), &scope_b).await;
        assert_eq!(page.state, PageState::Ready);
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].meeting.id, old_b.id);
        assert_eq!(page.hits[0].project.as_deref(), Some("Project B"));
    }
}
