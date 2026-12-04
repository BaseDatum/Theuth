// 144-W2 owns this file.
//! The block index (design 144 §7): `nb_blocks` (FTS5) + `nb_vec` (vec0) + `nb_index_state` in
//! `documents/index.sqlite`, fed by `DocumentChanged`, searched by `nb_search` and by the `notes`
//! / `sources` / `notebooks` categories of `search()`. Blocks come from the local mirror through
//! the actor's `Outline` + annotated `Markdown` (any engine); vectors from the `embed` actor
//! (`decision::embed`), lexical-only when no checkpoint is installed.

mod chunk;
mod db;

use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

#[cfg(not(target_os = "ios"))]
use decision::embed::{EMBED_ACTOR, Embed, EmbedActor, EmbedInfo, Info, Tokens};
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use platform::time::now_ms_i64 as now_ms;
use search::{MatchRange, SearchPage, SearchScope, TextMatch};
use serde::{Deserialize, Serialize};
use surface::anchor::{Locator, TheuthAnchor, TheuthKind};

use crate::DOCUMENT_ACTOR;
use crate::actor::{DocumentActor, Markdown, Outline};
use crate::meta::{DocId, DocKind, DocumentChanged};
use crate::notebook::ItemKind;
use crate::store::{Store, sha256};
use chunk::Block;
#[cfg(not(target_os = "ios"))]
use db::VecRow;
use db::{BlockRow, Index, Lexical, State};

/// Kinds the index walks (§7.1).
///
/// `DocKind::Deck` is intentionally excluded: Decks are live interactive dashboards
/// discovered via `deck_list`/`deck_read` with runtime data in SQLite rather than
/// note/notebook block search (`nb_search` / `TheuthKind::Notes`).
pub const INDEXABLE: [DocKind; 6] = [
    DocKind::Note,
    DocKind::Board,
    DocKind::MeetingNote,
    DocKind::Source,
    DocKind::Notebook,
    DocKind::Whiteboard,
];

/// `nb_vec` dims when no model is installed (gte-modernbert-base's).
const DEFAULT_DIMS: usize = 768;
/// Reciprocal-rank constant (§7.4).
const RRF_K: f32 = 60.0;
/// Snippet of a vector-only hit (§7.4).
const SNIPPET_CHARS: usize = 160;
/// `store.list` cap per kind on a rebuild.
const WALK_LIMIT: u32 = 10_000;
/// Texts per `Embed` message (the actor's forward batch, §7.2), so a query waits ≤ one batch.
#[cfg(not(target_os = "ios"))]
const EMBED_BATCH: usize = 32;

/// The `notebooks:` keys this module reads (§14); other workers read theirs from the same
/// section — unknown keys are ignored on every side.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexConfig {
    /// A checkpoint directory name under `<data_dir>/models/` (D9).
    pub embedding_model: String,
    /// Chunk budget in model tokens (§7.3).
    pub chunk_tokens: usize,
    /// Overlap as a share of `chunk_tokens`, in whole tail blocks.
    pub chunk_overlap: f32,
    /// Chunks under this many tokens are dropped.
    pub chunk_min_tokens: usize,
}

impl Default for IndexConfig {
    fn default() -> Self {
        #[cfg(not(target_os = "ios"))]
        let embedding_model = decision::embed::DEFAULT_MODEL.to_owned();
        #[cfg(target_os = "ios")]
        let embedding_model = "embed-gte-modernbert-base".to_owned();
        Self {
            embedding_model,
            chunk_tokens: 400,
            chunk_overlap: 0.15,
            chunk_min_tokens: 5,
        }
    }
}

#[cfg(not(target_os = "ios"))]
impl IndexConfig {
    fn params(&self) -> chunk::Params {
        chunk::Params {
            max_tokens: self.chunk_tokens.max(1),
            overlap: self.chunk_overlap.clamp(0.0, 0.9),
            min_tokens: self.chunk_min_tokens,
        }
    }
}

/// The §13.2 `nb_search` arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct NbSearchArgs {
    /// The query (lexical and embedded alike).
    pub query: String,
    /// Restrict to these notebooks' items; default every indexed document.
    #[serde(default)]
    pub notebooks: Option<Vec<DocId>>,
    /// Restrict to these documents.
    #[serde(default)]
    pub docs: Option<Vec<DocId>>,
    /// Restrict to block kinds: `note | board | meeting_note | source | insight | notebook`.
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
    /// Hits; default 10.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// One block-level hit (§7.4): what `nb_search` returns and what the `sources` / `notebooks` search
/// categories page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BlockHit {
    /// The document.
    pub doc: DocId,
    /// Its kind.
    pub kind: DocKind,
    /// Its title.
    pub title: String,
    /// The block id (an outline id; opens the editor at the block). Empty when the title matched.
    pub block: String,
    /// The nearest heading above the block.
    pub heading: Option<String>,
    /// Fused rank score (reciprocal rank, higher is better).
    pub score: f32,
    /// Snippet with highlight ranges; `field` is `title`, `heading` or `text`.
    pub r#match: TextMatch,
    /// The citation href for this block: `theuth://notes/<id>#<block>?s=<sha8>` or `sources/…`.
    pub href: String,
    /// Live notebooks holding the document.
    pub notebooks: Vec<DocId>,
    /// Project label of this notebook, or of a matching containing notebook for a source (design 233 §8).
    #[serde(default)]
    pub project: Option<String>,
}

// ---------------------------------------------------------------- entry points

/// Hybrid retrieval (§7.4): FTS5 bm25 ∪ vec0 cosine, reciprocal-rank fused. Any engine.
pub async fn nb_search(
    actor: &ActorRef<DocumentActor>,
    args: NbSearchArgs,
) -> anyhow::Result<Vec<BlockHit>> {
    let limit = search::limit(args.limit) as usize;
    let mut hits = actor
        .ask(NbSearch(args))
        .await
        .map_err(anyhow::Error::msg)?;
    hits.truncate(limit);
    Ok(hits)
}

/// Walk `docs` where `kind ∈ (note, board, meeting_note, source, notebook)` and re-index every stale
/// document (§7.1 first run, §7.5 model change).
pub async fn reindex(actor: &ActorRef<DocumentActor>) -> anyhow::Result<()> {
    actor.ask(Reindex).await.map_err(anyhow::Error::msg)
}

/// The indexer's trigger (§7.1): called by the document actor for every `DocumentChanged` it publishes;
/// re-indexes the changed blocks of `ev.doc`, drops the rows of a deleted document.
pub fn on_document_changed(ev: &DocumentChanged) {
    let Ok(Some(actor)) = ActorRef::<DocumentActor>::lookup(DOCUMENT_ACTOR) else {
        return;
    };
    let ev = ev.clone();
    tokio::spawn(async move {
        let _ = actor.tell(Changed(ev)).await;
    });
}

// ---------------------------------------------------------------- actor messages

/// `tell`: index (or drop) one changed document.
#[derive(Clone, Debug)]
pub struct Changed(pub DocumentChanged);

impl Message<Changed> for DocumentActor {
    type Reply = ();

    async fn handle(&mut self, Changed(ev): Changed, ctx: &mut Context<Self, Self::Reply>) {
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move {
            let r = if ev.deleted {
                ix.remove(&ev.doc).await
            } else {
                ix.index_doc_changed(&ev.doc).await
            };
            if let Err(e) = r {
                tracing::warn!("index: {}: {e:#}", ev.doc);
            }
        });
    }
}

/// The bus route: the document actor subscribes to its own `DocumentChanged` (`lib.rs`), so every
/// publish site in `actor.rs`/`notebook.rs` reaches the index without a call beside it.
impl Message<DocumentChanged> for DocumentActor {
    type Reply = ();

    async fn handle(&mut self, ev: DocumentChanged, ctx: &mut Context<Self, Self::Reply>) {
        Message::<Changed>::handle(self, Changed(ev), ctx).await
    }
}

/// `ask` → `Result<Vec<BlockHit>, String>`: the hybrid search, `limit + 1` hits for paging.
#[derive(Clone, Debug)]
pub struct NbSearch(pub NbSearchArgs);

impl Message<NbSearch> for DocumentActor {
    type Reply = DelegatedReply<Result<Vec<BlockHit>, String>>;

    async fn handle(
        &mut self,
        NbSearch(args): NbSearch,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move { tx.send(ix.search(args).await.map_err(|e| format!("{e:#}"))) });
        reply
    }
}

/// `ask` → `Result<(), String>`: the §7.1 first run / §7.5 rebuild.
#[derive(Clone, Copy, Debug)]
pub struct Reindex;

impl Message<Reindex> for DocumentActor {
    type Reply = DelegatedReply<Result<(), String>>;

    async fn handle(&mut self, _: Reindex, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move { tx.send(ix.reindex().await.map_err(|e| format!("{e:#}"))) });
        reply
    }
}

/// `ask` → `Result<SearchPage<BlockHit>, String>`: the `sources` category of `search()` (§7.4).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchSources {
    /// The query.
    pub query: String,
    /// Hits per page.
    pub limit: Option<u32>,
}

impl Message<SearchSources> for DocumentActor {
    type Reply = DelegatedReply<Result<SearchPage<BlockHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchSources,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move {
            tx.send(Ok(ix
                .page_sources(&m.query, m.limit, &SearchScope::default())
                .await))
        });
        reply
    }
}

/// `ask` → `Result<SearchPage<BlockHit>, String>`: scoped `sources` search (design 233 §8).
/// A source is in scope iff at least one containing notebook is in scope (or it is in no
/// notebook and `scope.include_unfiled()` is true). Applied before truncation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchSourcesScoped {
    /// The query.
    pub query: String,
    /// Hits per page.
    pub limit: Option<u32>,
    /// Project/unfiled/archived scope applied before `limit`.
    #[serde(default)]
    pub scope: SearchScope,
}

impl Message<SearchSourcesScoped> for DocumentActor {
    type Reply = DelegatedReply<Result<SearchPage<BlockHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchSourcesScoped,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move {
            tx.send(Ok(ix.page_sources(&m.query, m.limit, &m.scope).await))
        });
        reply
    }
}

/// `ask` → `Result<SearchPage<BlockHit>, String>`: the `notebooks` category of `search()` (§7.4) —
/// notebook titles and descriptions.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchNotebooks {
    /// The query.
    pub query: String,
    /// Hits per page.
    pub limit: Option<u32>,
}

impl Message<SearchNotebooks> for DocumentActor {
    type Reply = DelegatedReply<Result<SearchPage<BlockHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchNotebooks,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move {
            tx.send(Ok(ix
                .page_notebooks(&m.query, m.limit, &SearchScope::default())
                .await))
        });
        reply
    }
}

/// `ask` → `Result<SearchPage<BlockHit>, String>`: scoped `notebooks` search (design 233 §8),
/// filtered by `notebooks.project` before truncation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchNotebooksScoped {
    /// The query.
    pub query: String,
    /// Hits per page.
    pub limit: Option<u32>,
    /// Project/unfiled/archived scope applied before `limit`.
    #[serde(default)]
    pub scope: SearchScope,
}

impl Message<SearchNotebooksScoped> for DocumentActor {
    type Reply = DelegatedReply<Result<SearchPage<BlockHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchNotebooksScoped,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let ix = self.indexer(ctx.actor_ref().clone());
        tokio::spawn(async move {
            tx.send(Ok(ix.page_notebooks(&m.query, m.limit, &m.scope).await))
        });
        reply
    }
}

impl DocumentActor {
    /// The indexer over this actor's store and `notebooks` config.
    pub(crate) fn indexer(&self, me: ActorRef<DocumentActor>) -> Indexer {
        #[cfg(not(target_os = "ios"))]
        let cfg: IndexConfig = self.rt.section("notebooks").unwrap_or_default();
        Indexer {
            actor: me,
            store: self.store.clone(),
            #[cfg(not(target_os = "ios"))]
            cfg,
        }
    }
}

// ---------------------------------------------------------------- the indexer

/// Index writes run one at a time: a document changed twice in a row reads its blocks after the
/// earlier write landed, so the index never ends on the older text.
// ponytail: one global lock (writes are local and small); per-document locks if ingest throughput matters.
static WRITE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Stateless: the actor (blocks), the store (titles, membership), the config (chunking, model
/// name). The embed actor is looked up per use.
#[derive(Clone)]
pub struct Indexer {
    actor: ActorRef<DocumentActor>,
    store: Store,
    #[cfg(not(target_os = "ios"))]
    cfg: IndexConfig,
}

impl Indexer {
    /// The store behind the index.
    pub fn store(&self) -> &Store {
        &self.store
    }

    #[cfg(not(target_os = "ios"))]
    fn embed_actor(&self) -> Option<ActorRef<EmbedActor>> {
        ActorRef::<EmbedActor>::lookup(EMBED_ACTOR).ok().flatten()
    }

    /// The installed model, `None` when the actor or its checkpoint directory is absent.
    #[cfg(not(target_os = "ios"))]
    async fn model(&self) -> Option<EmbedInfo> {
        if let Err(e) = decision::embed::check_name(&self.cfg.embedding_model) {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("index: {e}; nb_search runs FTS5-only"));
            return None;
        }
        self.embed_actor()?.ask(Info).await.ok().flatten()
    }

    /// Unit vectors for `texts`, `None` when the model is absent or failed (lexical-only then).
    #[cfg(not(target_os = "ios"))]
    async fn embed(&self, texts: &[String]) -> Option<Vec<Vec<f32>>> {
        let actor = self.embed_actor()?;
        let mut out = Vec::with_capacity(texts.len());
        for batch in texts.chunks(EMBED_BATCH) {
            match actor
                .ask(Embed {
                    texts: batch.to_vec(),
                })
                .await
            {
                Ok(v) => out.extend(v),
                Err(e) => {
                    tracing::debug!("index: embed unavailable: {e}");
                    return None;
                }
            }
        }
        Some(out)
    }

    /// Tokens per text: the model's tokenizer, else `chars / 4`.
    async fn tokens(&self, texts: &[String]) -> Vec<usize> {
        #[cfg(not(target_os = "ios"))]
        if let Some(actor) = self.embed_actor()
            && let Ok(n) = actor
                .ask(Tokens {
                    texts: texts.to_vec(),
                })
                .await
            && n.len() == texts.len()
        {
            return n;
        }
        texts.iter().map(|t| chunk::estimate_tokens(t)).collect()
    }

    /// The top-level blocks of `doc` in order: ids and heading levels from the outline, full
    /// text from the annotated markdown. A whiteboard (218 §3.3) has no blocks: its outline's item
    /// lines are the blocks, keyed by alias, never through the helper.
    async fn blocks(&self, doc: &DocId, kind: DocKind) -> anyhow::Result<Vec<Block>> {
        if kind == DocKind::Whiteboard {
            let o = self
                .actor
                .ask(crate::wb::WbOutline {
                    doc: doc.clone(),
                    frame: None,
                })
                .await
                .map_err(anyhow::Error::msg)?;
            return Ok(whiteboard_blocks(&o.text));
        }
        if kind == DocKind::Deck {
            return Ok(Vec::new());
        }
        let outline = self
            .actor
            .ask(Outline {
                doc: doc.clone(),
                depth: Some(1),
            })
            .await
            .map_err(anyhow::Error::msg)?;
        let md = self
            .actor
            .ask(Markdown {
                doc: doc.clone(),
                blocks: None,
                annotate: true,
            })
            .await
            .map_err(anyhow::Error::msg)?;
        Ok(assemble(&outline.blocks, &md))
    }

    /// Index `doc` if its text or the model changed since the last run.
    pub async fn index_doc(&self, doc: &DocId) -> anyhow::Result<()> {
        self.index_doc_inner(doc, true).await
    }

    /// Re-index `doc` after a live [`DocumentChanged`] event (where in-memory Yjs edits
    /// may precede the debounced `meta.json` flush, so content SHA must be verified).
    pub(crate) async fn index_doc_changed(&self, doc: &DocId) -> anyhow::Result<()> {
        self.index_doc_inner(doc, false).await
    }

    async fn index_doc_inner(&self, doc: &DocId, trust_mtime: bool) -> anyhow::Result<()> {
        let _g = WRITE.lock().await;
        let Ok(meta) = self.store.read_meta(doc) else {
            return self.remove_unlocked(doc).await;
        };
        if !INDEXABLE.contains(&meta.kind) {
            return Ok(());
        }
        #[cfg(not(target_os = "ios"))]
        let model = self.model().await;
        #[cfg(not(target_os = "ios"))]
        let dims = model.as_ref().map_or(DEFAULT_DIMS, |m| m.dims);
        #[cfg(target_os = "ios")]
        let dims = DEFAULT_DIMS;
        let ix = Index::open(self.store.root(), dims).await?;
        #[cfg(not(target_os = "ios"))]
        let model_name = model.as_ref().map(|m| m.model.clone());
        #[cfg(target_os = "ios")]
        let model_name: Option<String> = None;
        #[cfg(not(target_os = "ios"))]
        let model_dims = model.as_ref().map(|m| m.dims as i64);
        #[cfg(target_os = "ios")]
        let model_dims: Option<i64> = None;

        // Read `nb_index_state` BEFORE loading Yjs state / calling the BlockNote helper:
        // on clean startup / reindex, an unchanged doc whose `updated_ms <= indexed_ms`
        // and whose model/dims match short-circuits immediately.
        let state = ix.state(doc.as_str()).await?;
        let same_model = state
            .as_ref()
            .is_some_and(|s| s.model == model_name && s.dims == model_dims);
        if trust_mtime
            && same_model
            && state.as_ref().is_some_and(|s| {
                s.content_sha.is_some() && s.indexed_ms.is_some_and(|t| meta.updated_ms <= t)
            })
        {
            return Ok(());
        }

        let blocks = self.blocks(doc, meta.kind).await?;
        let texts: Vec<String> = blocks.iter().map(|b| b.text.clone()).collect();
        let shas: Vec<String> = texts.iter().map(|t| sha256(t.as_bytes())).collect();
        let content_sha = sha256(format!("{}\n{}", meta.title, shas.join("\n")).as_bytes());
        if same_model
            && state.as_ref().and_then(|s| s.content_sha.as_deref()) == Some(content_sha.as_str())
        {
            return Ok(());
        }
        let tokens = self.tokens(&texts).await;
        let kind = meta.kind.to_string();
        let kinds = chunk::kinds(&blocks, &kind);
        let mut rows = Vec::with_capacity(blocks.len() + 1);
        rows.push(BlockRow {
            block: String::new(),
            kind: kind.clone(),
            ord: 0,
            heading: None,
            text: meta.title.clone(),
            text_sha: sha256(meta.title.as_bytes()),
            tokens: chunk::estimate_tokens(&meta.title) as i64,
        });
        let mut heading: Option<String> = None;
        for (i, b) in blocks.iter().enumerate() {
            if b.heading.is_some() {
                heading = Some(b.text.clone());
            }
            rows.push(BlockRow {
                block: b.id.clone(),
                kind: kinds[i].to_owned(),
                ord: i as i64 + 1,
                heading: heading.clone(),
                text: b.text.clone(),
                text_sha: shas[i].clone(),
                tokens: tokens[i] as i64,
            });
        }
        #[cfg(not(target_os = "ios"))]
        let (vectors, state_model, state_dims) = {
            let mut vectors = Vec::new();
            let mut embedded = None;
            if model.is_some() {
                let chunks = chunk::chunk(&blocks, &tokens, &self.cfg.params());
                // Unchanged chunks keep their vector — only when the same model made it (§7.5).
                let old = if same_model {
                    ix.vectors(doc.as_str()).await?
                } else {
                    HashMap::new()
                };
                let mut pending: Vec<(usize, String)> = Vec::new();
                let mut blobs: Vec<Option<Vec<u8>>> = Vec::with_capacity(chunks.len());
                for (i, c) in chunks.iter().enumerate() {
                    let sha = sha256(c.text.as_bytes());
                    match old.get(&sha) {
                        Some(blob) => blobs.push(Some(blob.clone())),
                        None => {
                            blobs.push(None);
                            pending.push((i, c.text.clone()));
                        }
                    }
                }
                let fresh = if pending.is_empty() {
                    Some(Vec::new())
                } else {
                    self.embed(&pending.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>())
                        .await
                };
                if let Some(fresh) = fresh {
                    for ((i, _), v) in pending.iter().zip(fresh) {
                        blobs[*i] = Some(db::to_blob(&v));
                    }
                    vectors = chunks
                        .iter()
                        .zip(blobs)
                        .enumerate()
                        .filter_map(|(ord, (c, blob))| {
                            Some(VecRow {
                                block: blocks[c.first].id.clone(),
                                chunk: ord as i64,
                                sha: sha256(c.text.as_bytes()),
                                embedding: blob?,
                            })
                        })
                        .collect();
                    embedded = model.clone();
                }
            }
            (
                vectors,
                embedded.as_ref().map(|m| m.model.clone()),
                embedded.as_ref().map(|m| m.dims as i64),
            )
        };
        #[cfg(target_os = "ios")]
        let (state_model, state_dims): (Option<String>, Option<i64>) = (None, None);
        let state = State {
            doc: doc.as_str().to_owned(),
            content_sha: Some(content_sha),
            model: state_model,
            dims: state_dims,
            indexed_ms: Some(now_ms()),
        };
        ix.replace(
            doc.as_str(),
            &rows,
            #[cfg(not(target_os = "ios"))]
            &vectors,
            &state,
        )
        .await
    }

    /// Drop `doc`'s rows.
    pub async fn remove(&self, doc: &DocId) -> anyhow::Result<()> {
        let _g = WRITE.lock().await;
        self.remove_unlocked(doc).await
    }

    async fn remove_unlocked(&self, doc: &DocId) -> anyhow::Result<()> {
        #[cfg(not(target_os = "ios"))]
        let dims = self.model().await.map_or(DEFAULT_DIMS, |m| m.dims);
        #[cfg(target_os = "ios")]
        let dims = DEFAULT_DIMS;
        let ix = Index::open(self.store.root(), dims).await?;
        ix.delete(doc.as_str()).await
    }

    /// §7.1 first run / §7.5 rebuild: every indexable live document whose text or model is
    /// stale, newest update first; rows of documents no longer live are dropped.
    pub async fn reindex(&self) -> anyhow::Result<()> {
        let mut docs = Vec::new();
        for kind in INDEXABLE {
            docs.extend(self.store.list(Some(kind), WALK_LIMIT).await?);
        }
        docs.sort_by_key(|d| std::cmp::Reverse(d.updated_ms));
        let live: BTreeSet<&str> = docs.iter().map(|d| d.id.as_str()).collect();
        #[cfg(not(target_os = "ios"))]
        let model = self.model().await;
        #[cfg(not(target_os = "ios"))]
        let dims = model.as_ref().map_or(DEFAULT_DIMS, |m| m.dims);
        #[cfg(target_os = "ios")]
        let dims = DEFAULT_DIMS;
        let ix = Index::open(self.store.root(), dims).await?;
        for gone in ix.indexed_docs().await? {
            if !live.contains(gone.as_str()) {
                ix.delete(&gone).await?;
            }
        }
        let (mut n, mut failed) = (0usize, 0usize);
        for d in &docs {
            match self.index_doc(&d.id).await {
                Ok(()) => n += 1,
                Err(e) => {
                    failed += 1;
                    tracing::warn!("index: {}: {e:#}", d.id);
                }
            }
        }
        #[cfg(not(target_os = "ios"))]
        let model_label = model.as_ref().map_or("none", |m| m.model.as_str());
        #[cfg(target_os = "ios")]
        let model_label = "none";
        tracing::info!("index: walked {n} documents ({failed} failed), model {model_label}");
        Ok(())
    }

    /// Scoped `notebooks` search page (design 233 §8): resolves in-scope notebooks
    /// before FTS/vec0 retrieval and truncation, and hydrates `BlockHit.project`.
    pub async fn page_notebooks(
        &self,
        query: &str,
        limit: Option<u32>,
        scope: &SearchScope,
    ) -> SearchPage<BlockHit> {
        let limit = search::limit(limit);
        if let Err(e) = search::validate_query(query) {
            return SearchPage::error(e);
        }
        if query.trim().is_empty() {
            return SearchPage::ready(Vec::new(), limit);
        }
        let rows = match self.store.notebook_rows(scope.include_archived()).await {
            Ok(r) => r,
            Err(e) => return SearchPage::error(format!("{e:#}")),
        };
        let mut allowed_docs = Vec::new();
        let mut projects: HashMap<String, Option<String>> = HashMap::new();
        for nb in rows {
            if scope.matches_project(
                nb.project.as_deref(),
                tools::project_gate::is_project_archived,
            ) {
                projects.insert(nb.id.0.clone(), nb.project);
                allowed_docs.push(nb.id);
            }
        }
        if allowed_docs.is_empty() {
            return SearchPage::ready(Vec::new(), limit);
        }
        let args = NbSearchArgs {
            query: query.to_owned(),
            notebooks: None,
            docs: Some(allowed_docs),
            kinds: Some(vec!["notebook".into()]),
            limit: Some(limit),
        };
        match self.search(args).await {
            Ok(mut hits) => {
                for h in &mut hits {
                    if let Some(p) = projects.get(h.doc.as_str()) {
                        h.project = p.clone();
                    }
                }
                SearchPage::ready(hits, limit)
            }
            Err(e) => SearchPage::error(format!("{e:#}")),
        }
    }

    /// Scoped `sources` search page (design 233 §8): a source is in scope iff at least
    /// one containing notebook is in scope (or it is in no notebook and `include_unfiled`
    /// is true). Filtered before FTS/vec0 retrieval and truncation.
    pub async fn page_sources(
        &self,
        query: &str,
        limit: Option<u32>,
        scope: &SearchScope,
    ) -> SearchPage<BlockHit> {
        let limit = search::limit(limit);
        if let Err(e) = search::validate_query(query) {
            return SearchPage::error(e);
        }
        if query.trim().is_empty() {
            return SearchPage::ready(Vec::new(), limit);
        }
        let nb_rows = match self.store.notebook_rows(scope.include_archived()).await {
            Ok(r) => r,
            Err(e) => return SearchPage::error(format!("{e:#}")),
        };
        let nb_projects: HashMap<String, Option<String>> = nb_rows
            .into_iter()
            .map(|r| (r.id.0, r.project))
            .collect();
        let all_sources = match self.store.list(Some(DocKind::Source), WALK_LIMIT).await {
            Ok(s) => s,
            Err(e) => return SearchPage::error(format!("{e:#}")),
        };
        let mut allowed_docs = Vec::new();
        let mut source_projects: HashMap<String, Option<String>> = HashMap::new();
        for src in all_sources {
            let nbs = match self
                .store
                .notebooks_of(ItemKind::Source, src.id.as_str(), scope.include_archived())
                .await
            {
                Ok(n) => n,
                Err(e) => return SearchPage::error(format!("{e:#}")),
            };
            if nbs.is_empty() {
                if scope.include_unfiled() {
                    source_projects.insert(src.id.0.clone(), None);
                    allowed_docs.push(src.id);
                }
            } else {
                // In scope if ANY containing notebook is in scope.
                let mut matched: Option<Option<String>> = None;
                for nb_id in &nbs {
                    let nb_proj = nb_projects.get(nb_id.as_str()).cloned().flatten();
                    if scope.matches_project(
                        nb_proj.as_deref(),
                        tools::project_gate::is_project_archived,
                    ) {
                        matched = Some(nb_proj);
                        break;
                    }
                }
                if let Some(proj) = matched {
                    source_projects.insert(src.id.0.clone(), proj);
                    allowed_docs.push(src.id);
                }
            }
        }
        if allowed_docs.is_empty() {
            return SearchPage::ready(Vec::new(), limit);
        }
        let args = NbSearchArgs {
            query: query.to_owned(),
            notebooks: None,
            docs: Some(allowed_docs),
            kinds: Some(vec!["source".into(), "insight".into()]),
            limit: Some(limit),
        };
        match self.search(args).await {
            Ok(mut hits) => {
                for h in &mut hits {
                    if let Some(p) = source_projects.get(h.doc.as_str()) {
                        h.project = p.clone();
                    }
                }
                SearchPage::ready(hits, limit)
            }
            Err(e) => SearchPage::error(format!("{e:#}")),
        }
    }

    /// §7.4: FTS5 top-`4×limit` ∪ vec0 top-`4×limit`, RRF-fused, de-duplicated by block; up to
    /// `limit + 1` hits (the callers page).
    pub async fn search(&self, args: NbSearchArgs) -> anyhow::Result<Vec<BlockHit>> {
        let limit = search::limit(args.limit);
        search::validate_query(&args.query).map_err(anyhow::Error::msg)?;
        let query = args.query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let docs = self.scope(&args).await?;
        if docs.as_ref().is_some_and(Vec::is_empty) {
            return Ok(Vec::new());
        }
        let kinds = args.kinds.filter(|k| !k.is_empty());
        let k = 4 * limit;
        #[cfg(not(target_os = "ios"))]
        let model = self.model().await;
        #[cfg(not(target_os = "ios"))]
        let dims = model.as_ref().map_or(DEFAULT_DIMS, |m| m.dims);
        #[cfg(target_os = "ios")]
        let dims = DEFAULT_DIMS;
        let ix = Index::open(self.store.root(), dims).await?;

        let fts = db::fts_query(query);
        let lexical = if fts.is_empty() {
            Vec::new()
        } else {
            ix.lexical(&fts, docs.as_deref(), kinds.as_deref(), k)
                .await?
        };

        #[cfg(not(target_os = "ios"))]
        let nearest = {
            let mut nearest = Vec::new();
            let qtext = [query.to_owned()];
            if let Some(m) = &model
                && let Some(q) = self.embed(&qtext).await
                && let Some(q) = q.first()
            {
                // §7.5: a document's vectors count only when its model is the current one.
                let models = ix.models().await?;
                let over = if kinds.is_some() { 4 * k } else { k };
                let near = ix.nearest(&db::to_blob(q), docs.as_deref(), over).await?;
                let keys: Vec<(String, String)> = near
                    .into_iter()
                    .filter(|n| {
                        models
                            .get(&n.doc)
                            .is_some_and(|mm| mm.as_deref() == Some(m.model.as_str()))
                    })
                    .map(|n| (n.doc, n.block))
                    .collect();
                let rows = ix.rows(&keys).await?;
                let by_key: HashMap<(String, String), Lexical> = rows
                    .into_iter()
                    .map(|r| ((r.doc.clone(), r.block.clone()), r))
                    .collect();
                for key in keys {
                    if let Some(r) = by_key.get(&key)
                        && kinds.as_ref().is_none_or(|ks| ks.contains(&r.kind))
                    {
                        nearest.push(r.clone());
                    }
                }
            }
            nearest
        };
        #[cfg(target_os = "ios")]
        let nearest: Vec<Lexical> = Vec::new();

        // Fuse: 1/(60+rank) per list, summed per block; a lexical row keeps its snippet.
        let mut fused: HashMap<(String, String), (f32, Lexical, bool)> = HashMap::new();
        for (rank, l) in lexical.into_iter().enumerate() {
            let key = (l.doc.clone(), l.block.clone());
            fused.insert(key, (1.0 / (RRF_K + rank as f32), l, true));
        }
        for (rank, v) in nearest.into_iter().enumerate() {
            let s = 1.0 / (RRF_K + rank as f32);
            fused
                .entry((v.doc.clone(), v.block.clone()))
                .and_modify(|e| e.0 += s)
                .or_insert((s, v, false));
        }
        let mut ranked: Vec<(f32, Lexical, bool)> = fused.into_values().collect();
        ranked.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.doc.cmp(&b.1.doc))
                .then_with(|| a.1.block.cmp(&b.1.block))
        });
        ranked.truncate(limit as usize + 1);

        let mut heads: HashMap<String, (DocKind, String, Vec<DocId>, Option<String>)> =
            HashMap::new();
        let mut hits = Vec::with_capacity(ranked.len());
        for (score, row, lexical) in ranked {
            if !heads.contains_key(&row.doc) {
                let id = DocId(row.doc.clone());
                let Ok(meta) = self.store.read_meta(&id) else {
                    continue;
                };
                let (notebooks, project) = match meta.kind {
                    DocKind::Notebook => {
                        let proj = self
                            .store
                            .notebook_row(&id)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|r| r.project);
                        (vec![id.clone()], proj)
                    }
                    DocKind::Source => {
                        let nbs = self
                            .store
                            .notebooks_of(ItemKind::Source, id.as_str(), false)
                            .await?;
                        let mut proj = None;
                        for nb in &nbs {
                            if let Ok(Some(r)) = self.store.notebook_row(nb).await
                                && r.project.is_some()
                            {
                                proj = r.project;
                                break;
                            }
                        }
                        (nbs, proj)
                    }
                    _ => {
                        let nbs = self
                            .store
                            .notebooks_of(ItemKind::Note, id.as_str(), false)
                            .await?;
                        let proj = self
                            .store
                            .summary(&id)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|s| s.project);
                        (nbs, proj)
                    }
                };
                heads.insert(row.doc.clone(), (meta.kind, meta.title, notebooks, project));
            }
            let (kind, title, notebooks, project) = &heads[&row.doc];
            hits.push(hit(
                score,
                &row,
                lexical,
                *kind,
                title,
                notebooks.clone(),
                project.clone(),
            ));
        }
        Ok(hits)
    }

    /// The document scope: `docs` ∪ the live items of `notebooks` (notes, sources, the notebook
    /// documents themselves); `None` = everything.
    async fn scope(&self, args: &NbSearchArgs) -> anyhow::Result<Option<Vec<String>>> {
        if args.docs.is_none() && args.notebooks.is_none() {
            return Ok(None);
        }
        let mut docs: BTreeSet<String> = args
            .docs
            .iter()
            .flatten()
            .map(|d| d.as_str().to_owned())
            .collect();
        for nb in args.notebooks.iter().flatten() {
            docs.insert(nb.as_str().to_owned());
            for item in self.store.items(nb).await? {
                if matches!(item.kind, ItemKind::Note | ItemKind::Source) {
                    docs.insert(item.item);
                }
            }
        }
        Ok(Some(docs.into_iter().collect()))
    }
}

/// One hit from a fused row.
fn hit(
    score: f32,
    row: &Lexical,
    lexical: bool,
    kind: DocKind,
    title: &str,
    notebooks: Vec<DocId>,
    project: Option<String>,
) -> BlockHit {
    let r#match = if row.block.is_empty() {
        let (snippet, ranges) = strip_marks(&row.snippet);
        TextMatch {
            field: "title".into(),
            snippet,
            ranges,
        }
    } else if lexical && row.snippet.contains(db::MARK_START) {
        let (snippet, ranges) = strip_marks(&row.snippet);
        TextMatch {
            field: "text".into(),
            snippet,
            ranges,
        }
    } else if lexical && row.hsnip.contains(db::MARK_START) {
        let (snippet, ranges) = strip_marks(&row.hsnip);
        TextMatch {
            field: "heading".into(),
            snippet,
            ranges,
        }
    } else {
        let (snippet, _) = search::snippet(&row.text, &[], SNIPPET_CHARS);
        TextMatch {
            field: "text".into(),
            snippet,
            ranges: Vec::new(),
        }
    };
    let href = TheuthAnchor {
        kind: if kind == DocKind::Source {
            TheuthKind::Sources
        } else {
            TheuthKind::Notes
        },
        id: row.doc.clone(),
        locator: (!row.block.is_empty()).then(|| Locator::Block(row.block.clone())),
        sha8: (!row.block.is_empty()).then(|| row.text_sha[..8].to_owned()),
    }
    .href();
    BlockHit {
        doc: DocId(row.doc.clone()),
        kind,
        title: title.to_owned(),
        block: row.block.clone(),
        heading: row.heading.clone(),
        score,
        r#match,
        href,
        notebooks,
        project,
    }
}

/// Remove the `snippet()` markers, returning the clean text and the marked spans in scalars.
fn strip_marks(s: &str) -> (String, Vec<MatchRange>) {
    let mut out = String::with_capacity(s.len());
    let mut ranges = Vec::new();
    let (mut pos, mut start) = (0u32, None);
    for c in s.chars() {
        match c {
            db::MARK_START => start = Some(pos),
            db::MARK_END => {
                if let Some(st) = start.take()
                    && pos > st
                {
                    ranges.push(MatchRange {
                        start: st,
                        end: pos,
                    });
                }
            }
            _ => {
                out.push(c);
                pos += 1;
            }
        }
    }
    (out, ranges)
}

/// A whiteboard outline's item lines as blocks (218 §3.3): frames, cards, links and marks, keyed
/// by alias; row lines, `loose` and the wrapper are layout, not text.
fn whiteboard_blocks(outline: &str) -> Vec<Block> {
    outline
        .lines()
        .filter(|l| !l.starts_with('<') && !l.starts_with(' ') && !l.starts_with('…') && *l != "loose")
        .filter_map(|l| {
            let id = match l.strip_prefix("frame ") {
                Some(rest) => rest.split(' ').next()?,
                None => l.split(' ').next()?,
            };
            Some(Block {
                id: id.to_owned(),
                heading: l.starts_with("frame ").then_some(2),
                text: l.to_owned(),
            })
        })
        .collect()
}

/// Join the outline's top-level blocks with the annotated markdown (`<!-- id -->` or
/// `<!-- id by name -->` before each block). Blocks without text are skipped; headings keep
/// their text without the `#`s.
fn assemble(outline: &[serde_json::Value], md: &str) -> Vec<Block> {
    let mut texts: HashMap<&str, String> = HashMap::new();
    let mut cur: Option<(&str, String)> = None;
    for line in md.lines() {
        if let Some(id) = marker_id(line) {
            if let Some((id, text)) = cur.take() {
                texts.insert(id, text);
            }
            cur = Some((id, String::new()));
        } else if let Some((_, text)) = &mut cur {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
    }
    if let Some((id, text)) = cur.take() {
        texts.insert(id, text);
    }
    outline
        .iter()
        .filter_map(|b| {
            let id = b["id"].as_str()?;
            let ty = b["type"].as_str().unwrap_or("");
            if ty == "frontmatter" {
                return None;
            }
            let raw = texts.get(id)?.trim();
            let heading = (ty == "heading")
                .then(|| {
                    b["text"]
                        .as_str()
                        .and_then(|t| t.strip_prefix("[h"))
                        .and_then(|t| t.split_once(']'))
                        .and_then(|(l, _)| l.parse::<u8>().ok())
                })
                .flatten();
            let text = if heading.is_some() {
                raw.trim_start_matches('#').trim().to_owned()
            } else {
                raw.to_owned()
            };
            (!text.is_empty()).then(|| Block {
                id: id.to_owned(),
                heading,
                text,
            })
        })
        .collect()
}

/// `<!-- <id> -->` / `<!-- <id> by <name> -->` → the id.
fn marker_id(line: &str) -> Option<&str> {
    let inner = line.trim().strip_prefix("<!-- ")?.strip_suffix(" -->")?;
    let id = inner.split(' ').next()?;
    (!id.is_empty()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assemble_joins_outline_ids_with_annotated_markdown() {
        let outline = vec![
            serde_json::json!({"id": "fm", "type": "frontmatter", "text": "type=note"}),
            serde_json::json!({"id": "h", "type": "heading", "text": "[h2] Failover", "children": []}),
            serde_json::json!({"id": "p", "type": "paragraph", "text": "Promote the…", "children": []}),
            serde_json::json!({"id": "e", "type": "paragraph", "text": "", "children": []}),
        ];
        let md = "---\ntype: note\n---\n<!-- h -->\n## Failover\n\n<!-- p by Ann -->\nPromote the standby.\nThen retry.\n\n<!-- e -->\n\n";
        let blocks = assemble(&outline, md);
        assert_eq!(
            blocks,
            [
                Block {
                    id: "h".into(),
                    heading: Some(2),
                    text: "Failover".into()
                },
                Block {
                    id: "p".into(),
                    heading: None,
                    text: "Promote the standby.\nThen retry.".into()
                },
            ]
        );
    }

    #[test]
    fn strip_marks_yields_scalar_ranges() {
        let (s, r) = strip_marks("é \u{1}fail\u{2}over \u{1}x\u{2}");
        assert_eq!(s, "é failover x");
        assert_eq!(
            r,
            [
                MatchRange { start: 2, end: 6 },
                MatchRange { start: 11, end: 12 }
            ]
        );
    }

    #[tokio::test]
    async fn index_doc_short_circuits_unchanged_without_loading_blocks() {
        use kameo::actor::Spawn as _;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let doc_id = DocId::new();
        let mut meta: crate::meta::DocMeta = serde_json::from_value(serde_json::json!({
            "id": doc_id.as_str(),
            "kind": "note",
            "title": "Unchanged Note",
            "binding": "note",
            "derived": format!("documents/{doc_id}/note.md"),
            "fragment": "document-store",
            "agent": { "color": "#7c3aed" },
            "created_ms": 1_000,
            "updated_ms": 1_000,
        }))
        .unwrap();
        store.create(&meta).await.unwrap();

        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let helper = crate::helper::Helper::new(tx, rt.shutdown.clone());
        let actor = DocumentActor::spawn(DocumentActor::new(
            store.clone(),
            helper,
            crate::DocumentsConfig::default(),
            rt,
        ));
        // Stop the actor so any attempt by `index_doc` to call `self.blocks()`
        // (which asks the actor for Outline/Markdown) fails immediately.
        actor.kill();
        while actor.is_alive() {
            tokio::task::yield_now().await;
        }

        let indexer = Indexer {
            actor,
            store: store.clone(),
            #[cfg(not(target_os = "ios"))]
            cfg: IndexConfig::default(),
        };

        #[cfg(not(target_os = "ios"))]
        let model = indexer.model().await;
        #[cfg(not(target_os = "ios"))]
        let (dims, model_name, model_dims) = (
            model.as_ref().map_or(DEFAULT_DIMS, |m| m.dims),
            model.as_ref().map(|m| m.model.clone()),
            model.as_ref().map(|m| m.dims as i64),
        );
        #[cfg(target_os = "ios")]
        let (dims, model_name, model_dims) = (DEFAULT_DIMS, None, None);

        let ix = Index::open(store.root(), dims).await.unwrap();
        let seeded = State {
            doc: doc_id.as_str().to_owned(),
            content_sha: Some("deadbeef".into()),
            model: model_name.clone(),
            dims: model_dims,
            indexed_ms: Some(2_000),
        };
        ix.replace(
            doc_id.as_str(),
            &[],
            #[cfg(not(target_os = "ios"))]
            &[],
            &seeded,
        )
        .await
        .unwrap();

        // 1. Unchanged doc (`updated_ms == 1_000 <= indexed_ms == 2_000`, same model/dims):
        //    short-circuits BEFORE `self.blocks()`, returning Ok(()) even with a dead actor.
        indexer
            .index_doc(&doc_id)
            .await
            .expect("unchanged doc must short-circuit before calling blocks()");

        // 2. Modified doc (`updated_ms == 3_000 > indexed_ms == 2_000`):
        //    must NOT short-circuit and tries to call `self.blocks()` (which errors on the dead actor).
        meta.updated_ms = 3_000;
        store.write_meta(&meta).await.unwrap();
        assert!(
            indexer.index_doc(&doc_id).await.is_err(),
            "modified doc must proceed to load blocks"
        );

        // 3. Revert mtime, but change stored model: must NOT short-circuit.
        meta.updated_ms = 1_000;
        store.write_meta(&meta).await.unwrap();
        let other_model = State {
            doc: doc_id.as_str().to_owned(),
            content_sha: Some("deadbeef".into()),
            model: Some("different-model".into()),
            dims: Some(999),
            indexed_ms: Some(2_000),
        };
        ix.replace(
            doc_id.as_str(),
            &[],
            #[cfg(not(target_os = "ios"))]
            &[],
            &other_model,
        )
        .await
        .unwrap();
        assert!(
            indexer.index_doc(&doc_id).await.is_err(),
            "model mismatch must proceed to re-index"
        );
    }

    #[tokio::test]
    async fn scoped_search_hydrates_project_includes_whiteboards_decks_and_shared_sources() {
        use crate::notebook::NotebookItem;
        use crate::search::search_notes_scoped;
        use crate::store::NotebookRow;
        use kameo::actor::Spawn as _;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let helper = crate::helper::Helper::new(tx, rt.shutdown.clone());
        let actor = DocumentActor::spawn(DocumentActor::new(
            store.clone(),
            helper,
            crate::DocumentsConfig::default(),
            rt,
        ));
        let indexer = Indexer {
            actor,
            store: store.clone(),
            #[cfg(not(target_os = "ios"))]
            cfg: IndexConfig::default(),
        };
        let ix = Index::open(store.root(), DEFAULT_DIMS).await.unwrap();

        let seed = |kind: &str, binding: serde_json::Value, title: &str, id: &DocId| {
            serde_json::from_value::<crate::meta::DocMeta>(serde_json::json!({
                "id": id.as_str(),
                "kind": kind,
                "title": title,
                "binding": binding,
                "derived": format!("documents/{id}/doc.md"),
                "fragment": "document-store",
                "agent": { "color": "#7c3aed" },
                "created_ms": 1_000,
                "updated_ms": 1_000,
            }))
            .unwrap()
        };
        let put_block = |ix: &Index, doc: &DocId, kind: &str, text: &str| {
            let ix = ix.clone();
            let doc = doc.as_str().to_owned();
            let kind = kind.to_owned();
            let text = text.to_owned();
            async move {
                let row = BlockRow {
                    block: "b1".into(),
                    kind,
                    ord: 1,
                    heading: None,
                    text_sha: sha256(text.as_bytes()),
                    text,
                    tokens: 5,
                };
                let state = State {
                    doc: doc.clone(),
                    content_sha: Some("sha".into()),
                    model: None,
                    dims: None,
                    indexed_ms: Some(1_000),
                };
                ix.replace(
                    &doc,
                    &[row],
                    #[cfg(not(target_os = "ios"))]
                    &[],
                    &state,
                )
                .await
                .unwrap();
            }
        };

        // 8 notes in Project A + 1 note in Project B matching "quarterly".
        for i in 0..8 {
            let id = DocId::new();
            let meta = seed(
                "note",
                serde_json::json!("note"),
                &format!("Quarterly A {i}"),
                &id,
            );
            store.create(&meta).await.unwrap();
            store.set_project(&id, Some("Project A")).await.unwrap();
            put_block(&ix, &id, "note", "quarterly quarterly quarterly plan").await;
        }
        let note_b = DocId::new();
        store
            .create(&seed(
                "note",
                serde_json::json!("note"),
                "Notes B",
                &note_b,
            ))
            .await
            .unwrap();
        store.set_project(&note_b, Some("Project B")).await.unwrap();
        put_block(&ix, &note_b, "note", "quarterly target").await;

        // Whiteboard in Project B.
        let wb_b = DocId::new();
        store
            .create(&seed(
                "whiteboard",
                serde_json::json!("whiteboard"),
                "Architecture Canvas",
                &wb_b,
            ))
            .await
            .unwrap();
        store.set_project(&wb_b, Some("Project B")).await.unwrap();
        put_block(&ix, &wb_b, "whiteboard", "c1 sticky canvasdiagram").await;

        // Deck in Project B (not in nb_blocks, matched by title).
        let deck_b = DocId::new();
        store
            .create(&seed(
                "deck",
                serde_json::json!("deck"),
                "Metrics Pulse Deck",
                &deck_b,
            ))
            .await
            .unwrap();
        store.set_project(&deck_b, Some("Project B")).await.unwrap();

        // Scope to Project B with limit 3: must find note_b even though 8 Project A notes rank higher.
        let scope_b = SearchScope {
            projects: Some(vec!["Project B".into()]),
            include_unfiled: None,
            include_archived: None,
        };
        let page = search_notes_scoped(&indexer, "quarterly", Some(3), &scope_b).await;
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].doc.id, note_b);
        assert_eq!(page.hits[0].doc.project.as_deref(), Some("Project B"));
        assert_eq!(page.hits[0].project.as_deref(), Some("Project B"));

        // Whiteboard is searchable and hydrated with its project.
        let wb_page = search_notes_scoped(&indexer, "canvasdiagram", Some(5), &scope_b).await;
        assert_eq!(wb_page.hits.len(), 1);
        assert_eq!(wb_page.hits[0].doc.id, wb_b);
        assert_eq!(wb_page.hits[0].doc.kind, DocKind::Whiteboard);
        assert_eq!(wb_page.hits[0].doc.project.as_deref(), Some("Project B"));

        // Deck title is searchable and scoped.
        let deck_page = search_notes_scoped(&indexer, "Metrics Pulse", Some(5), &scope_b).await;
        assert_eq!(deck_page.hits.len(), 1);
        assert_eq!(deck_page.hits[0].doc.id, deck_b);
        assert_eq!(deck_page.hits[0].doc.kind, DocKind::Deck);
        assert_eq!(deck_page.hits[0].project.as_deref(), Some("Project B"));
        assert_eq!(deck_page.hits[0].href, format!("theuth://decks/{deck_b}"));

        // Notebooks & shared source scoping.
        let nb_a = DocId::new();
        let nb_b = DocId::new();
        let shared_src = DocId::new();
        store
            .create(&seed(
                "notebook",
                serde_json::json!("notebook"),
                "NB Alpha",
                &nb_a,
            ))
            .await
            .unwrap();
        store
            .create(&seed(
                "notebook",
                serde_json::json!("notebook"),
                "NB Beta",
                &nb_b,
            ))
            .await
            .unwrap();
        store
            .create(&seed(
                "source",
                serde_json::json!({ "source": format!("text:{shared_src}") }),
                "Shared Whitepaper",
                &shared_src,
            ))
            .await
            .unwrap();
        store
            .notebook_upsert(&NotebookRow {
                id: nb_a.clone(),
                project: Some("Project A".into()),
                archived_ms: None,
            })
            .await
            .unwrap();
        store
            .notebook_upsert(&NotebookRow {
                id: nb_b.clone(),
                project: Some("Project B".into()),
                archived_ms: None,
            })
            .await
            .unwrap();
        for nb in [&nb_a, &nb_b] {
            store
                .item_add(&NotebookItem {
                    notebook: nb.clone(),
                    kind: ItemKind::Source,
                    item: shared_src.as_str().to_owned(),
                    added_ms: 1_000,
                    added_by: "owner".into(),
                    removed_ms: None,
                })
                .await
                .unwrap();
        }
        put_block(&ix, &nb_a, "notebook", "sharedresearch alpha").await;
        put_block(&ix, &nb_b, "notebook", "sharedresearch beta").await;
        put_block(&ix, &shared_src, "source", "sharedpaper findings").await;

        let nbs = indexer
            .page_notebooks("sharedresearch", Some(5), &scope_b)
            .await;
        assert_eq!(nbs.hits.len(), 1);
        assert_eq!(nbs.hits[0].doc, nb_b);
        assert_eq!(nbs.hits[0].project.as_deref(), Some("Project B"));

        let srcs = indexer
            .page_sources("sharedpaper", Some(5), &scope_b)
            .await;
        assert_eq!(srcs.hits.len(), 1);
        assert_eq!(srcs.hits[0].doc, shared_src);
        assert_eq!(srcs.hits[0].project.as_deref(), Some("Project B"));
    }
}

