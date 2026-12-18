//! The `notes` search category (66 §10, phase 5; block-level since 144 §7.4): titles and blocks
//! of free-standing notes, boards and whiteboards out of `nb_blocks` / `nb_vec` — no file is read
//! per query — plus deck title matches from `docs` (design 233 §8).
//! One kameo message on the document actor, answered off the mailbox.

use std::collections::HashMap;

use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use search::{FuzzyMatcher, SearchPage, SearchScope, SearchText, TextMatch};
use serde::{Deserialize, Serialize};

use crate::actor::DocumentActor;
use crate::index::{Indexer, NbSearchArgs};
use crate::meta::{DocId, DocKind, DocSummary};

/// Per-kind `store.list` cap when resolving scoped documents.
const WALK_LIMIT: u32 = 10_000;
/// Snippet width for deck title matches.
const SNIPPET_CHARS: usize = 160;

/// One block of a note, board, whiteboard, or deck that matched.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct NoteSearchHit {
    /// The note/board/whiteboard/deck as `doc_list` shows it (with `project` hydrated from `docs`).
    pub doc: DocSummary,
    /// `field` is `title`, `heading` or `text`.
    pub r#match: TextMatch,
    /// The block that matched (an outline id; opens the editor there); empty when the title did.
    pub block: String,
    /// The nearest heading above the block.
    pub heading: Option<String>,
    /// `theuth://notes/<id>#<block>?s=<sha8>` (144 §6.1) or `theuth://decks/<id>`; no locator for a title hit.
    pub href: String,
    /// Project label of this document (`docs.project`, design 233 §8).
    #[serde(default)]
    pub project: Option<String>,
}

/// `ask` → `Result<SearchPage<NoteSearchHit>, String>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchNotes {
    /// The query (lexical and embedded alike); blank → ready and empty.
    pub query: String,
    /// Hits per page; defaults and caps per the shared search limits.
    pub limit: Option<u32>,
}

impl Message<SearchNotes> for DocumentActor {
    type Reply = DelegatedReply<Result<SearchPage<NoteSearchHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchNotes,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move {
            tx.send(Ok(search_notes_scoped(
                &ix,
                &m.query,
                m.limit,
                &SearchScope::default(),
            )
            .await))
        });
        reply
    }
}

/// `ask` → `Result<SearchPage<NoteSearchHit>, String>`: scoped search over notes,
/// boards, whiteboards and deck titles (design 233 §8), applied before truncation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchNotesScoped {
    /// The query (lexical and embedded alike); blank → ready and empty.
    pub query: String,
    /// Hits per page; defaults and caps per the shared search limits.
    pub limit: Option<u32>,
    /// Project/unfiled/archived scope applied before `limit`.
    #[serde(default)]
    pub scope: SearchScope,
}

impl Message<SearchNotesScoped> for DocumentActor {
    type Reply = DelegatedReply<Result<SearchPage<NoteSearchHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchNotesScoped,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move {
            tx.send(Ok(
                search_notes_scoped(&ix, &m.query, m.limit, &m.scope).await
            ))
        });
        reply
    }
}

/// Live notes, boards, whiteboards and decks matching `query` (unscoped default).
pub async fn search_notes(
    ix: &Indexer,
    query: &str,
    limit: Option<u32>,
) -> SearchPage<NoteSearchHit> {
    search_notes_scoped(ix, query, limit, &SearchScope::default()).await
}

/// Live notes, boards, whiteboards (block-level hybrid rank) and decks (title match)
/// matching `query` within `scope`, applied **before** `limit` truncation.
pub async fn search_notes_scoped(
    ix: &Indexer,
    query: &str,
    limit: Option<u32>,
    scope: &SearchScope,
) -> SearchPage<NoteSearchHit> {
    let limit = search::limit(limit);
    if let Err(e) = search::validate_query(query) {
        return SearchPage::error(e);
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return SearchPage::ready(Vec::new(), limit);
    }

    // Resolve live docs + their `docs.project` up front so scoping is pushed into
    // `nb_blocks` / `nb_vec` before truncation and hits carry hydrated `DocSummary.project`.
    let mut summaries: HashMap<DocId, DocSummary> = HashMap::new();
    let mut allowed_docs: Vec<DocId> = Vec::new();
    for kind in [DocKind::Note, DocKind::Board, DocKind::Whiteboard] {
        let listed = match ix.store().list(Some(kind), WALK_LIMIT).await {
            Ok(rows) => rows,
            Err(e) => return SearchPage::error(format!("{e:#}")),
        };
        for d in listed {
            if scope.matches_project(
                d.project.as_deref(),
                tools::project_gate::is_project_archived,
            ) {
                allowed_docs.push(d.id.clone());
                summaries.insert(d.id.clone(), d);
            }
        }
    }

    let mut out = Vec::new();
    if !allowed_docs.is_empty() {
        let args = NbSearchArgs {
            query: query.to_owned(),
            notebooks: None,
            docs: Some(allowed_docs),
            kinds: Some(vec!["note".into(), "board".into(), "whiteboard".into()]),
            limit: Some(limit),
        };
        let hits = match ix.search(args).await {
            Ok(h) => h,
            Err(e) => return SearchPage::error(format!("{e:#}")),
        };
        out.reserve(hits.len());
        for h in hits {
            let doc = match summaries.get(&h.doc) {
                Some(summary) => summary.clone(),
                None => match ix.store().summary(&h.doc).await {
                    Ok(Some(summary)) => summary,
                    _ => match ix.store().read_meta(&h.doc) {
                        Ok(meta) => DocSummary::from(&meta),
                        Err(_) => continue,
                    },
                },
            };
            let project = doc.project.clone();
            out.push(NoteSearchHit {
                doc,
                r#match: h.r#match,
                block: h.block,
                heading: h.heading,
                href: h.href,
                project,
            });
        }
    }

    // Decks are not in `nb_blocks` (design 233 §8): match their live `docs` titles
    // within `scope` without touching `crates/decks`.
    let decks = match ix.store().list(Some(DocKind::Deck), WALK_LIMIT).await {
        Ok(rows) => rows,
        Err(e) => return SearchPage::error(format!("{e:#}")),
    };
    let mut matcher = FuzzyMatcher::new(trimmed);
    if !matcher.is_empty() {
        let mut deck_hits: Vec<(u32, DocSummary, TextMatch)> = Vec::new();
        for d in decks {
            if !scope.matches_project(
                d.project.as_deref(),
                tools::project_gate::is_project_archived,
            ) {
                continue;
            }
            let title = SearchText::new(d.title.clone());
            if let Some((score, r#match)) = matcher.matched(&title, "title", SNIPPET_CHARS) {
                deck_hits.push((score, d, r#match));
            }
        }
        deck_hits.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.updated_ms.cmp(&a.1.updated_ms))
                .then_with(|| a.1.id.0.cmp(&b.1.id.0))
        });
        for (_, doc, r#match) in deck_hits {
            if out.len() > limit as usize {
                break;
            }
            let href = format!("theuth://decks/{}", doc.id);
            let project = doc.project.clone();
            out.push(NoteSearchHit {
                doc,
                r#match,
                block: String::new(),
                heading: None,
                href,
                project,
            });
        }
    }

    SearchPage::ready(out, limit)
}
