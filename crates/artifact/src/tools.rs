//! The `show` tool (35 §3.1), `artifact_read` (66 §6.2) and the prompt block (35 §5).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tools::fs::ReadFileArgs;
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::pdf::Source;
use crate::store::Stores;
use crate::{Artifact, ExportDoc, ExportFormat, Kind, kind};

/// Arguments of `show`. Exactly one of `path` / `paths` / `content` / `edits`; `content` and `edits` require `name`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ShowArgs {
    /// Absolute path of an existing file to show (a file you wrote, a screenshot, a document, a
    /// video/audio clip, or the `file` a previous result named). A `.md`/`.typ` path with a `.pdf`
    /// `name` is compiled.
    pub path: Option<PathBuf>,
    /// Multiple absolute image paths to show together as one gallery card (lightbox). Excludes
    /// `path`, `content`, and `edits`.
    #[serde(default)]
    pub paths: Option<Vec<PathBuf>>,
    /// Companion image path to compare against `path` in a before/after compare slider. Only valid
    /// alongside an image `path`.
    #[serde(default)]
    pub compare_to: Option<PathBuf>,
    /// Optional gallery group id so images shown in separate calls share one gallery card.
    #[serde(default)]
    pub group: Option<String>,
    /// Text to write and show instead of `path`, ONCE per file. Requires `name`. For `.pdf` names
    /// this is the document source (markdown by default; `source: typst` for Typst). To change a
    /// file you already sent, use `edits` or `path` — never resend the text.
    pub content: Option<String>,
    /// File name with extension; the extension picks the rendering (`report.md`, `chart.svg`,
    /// `summary.pdf`, `data.csv`, `notes.txt`, `page.html`). Showing the same name again in this
    /// session makes a new version.
    pub name: Option<String>,
    /// Short human title for the card. Default: `name`, or the first heading of a markdown file.
    pub title: Option<String>,
    /// Source language of `content` when `name` ends in `.pdf`: `markdown` (default) or `typst`.
    pub source: Option<Source>,
    /// Cap on the inline frame of an `.html` page, CSS px, 80–2000; content taller scrolls inside.
    pub height: Option<u32>,
    /// Fix the text last sent under `name` (its draft, else its latest version) instead of
    /// resending it: replacements applied in order, all or nothing, then shown as a new version.
    /// Requires `name`; excludes `path` and `content`. `[]` republishes the draft unchanged.
    pub edits: Option<Vec<ShowEdit>>,
    /// `.html` only, default true: render the page hidden in the connected app first and refuse
    /// to publish it when its console logs an error. `false` publishes without the check.
    pub check: Option<bool>,
    /// Internal provenance: notebook id for overview runs (design 233 §10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub notebook: Option<String>,
}

/// One replacement in [`ShowArgs::edits`]: the shape of the `edit` tool's entries.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ShowEdit {
    /// Exact text to replace; must occur once unless `all`.
    pub old: String,
    /// Replacement text.
    pub new: String,
    /// Replace every occurrence.
    #[serde(default)]
    pub all: Option<bool>,
}

/// Prompt block registered as `RegisterPrompt { plugin: "artifact" }` (35 §5).
pub const PROMPT: &str = "## Hand over files, don't paste them\n\
`show` puts a file in front of the user as a card in this chat — rendered, openable, savable. Use it whenever the deliverable is a file: a report, a summary longer than a screen, a table over ~8 rows, a document you were asked to write, an image or screenshot they should look at, a PDF. `show{path}` shows a file that exists (never read a file and then repeat its content in your reply — show it). `show{content, name}` writes and shows a new one; a `.pdf` name turns markdown into a real PDF (front matter `title`, `author`, `toc: true` for a title block and contents) and the result includes a picture of page 1 — look at it; `.zip`/`.tar.gz` shows the archive with a browsable listing (build it with `tar`/`zip` in `shell()` first). A diagram the user should keep or open on its own: `show{content, name: 'x.mmd'}`; a diagram that explains this reply: a ```mermaid fence in your text. Same name again = a new version. One sentence of takeaway in your reply, then the card carries the content. `message_user` is still how you reach the user *outside* this chat.\n\
Write a page or document ONCE. Every `show` of text saves it as a file the result names (`· file <path>`, also on failure: `saved at <path>`). To fix or change it, send only the change: `show{name, edits: [{old, new}]}` (or `edit()` that file, then `show{path}`); never resend the whole text — not after an error, not for a one-line fix.\n\
`show{content, name: \"x.html\", height?}` renders a live sandboxed page inline in the theuth app (desktop, web, phone; Slack/Telegram/Signal/WhatsApp get the file). One self-contained document; absolute local image paths are inlined; `height` caps the frame (80–2000) and the rest scrolls inside. `show` checks the page itself before publishing — it renders it hidden in the connected app and refuses one whose console logs an error (fix with `edits`, or `check: false` to publish anyway); with no app connected it publishes unchecked. `page_preview{path|html}` is optional: it checks a page without publishing it. Designing or changing an interface — a screen, dialog, form, dashboard, component? Mock it as a page (`mock.html`, fake data, real layout) so the user sees the screen in the chat before you build it.\n\
Two browsers, two jobs. `show_web{url, title?}` is the user's browser: it opens the live page in a tile beside the chat that they can click and pop out (the same origin again reuses the tile). Use it whenever the user should see or use the page themselves — a dev server you started, a local dashboard, a docs site, a result worth looking at, a page they asked to see, a step only they can do (a sign-in, a payment, a choice) — instead of only printing the address. The `browser_*` tools are your browser, headless and unseen: use them when you do something on the web for the user that they do not want to do themselves — look something up, read pages, click through a flow, fill a form — and report the outcome; do not open a tile for work nobody asked to watch. The two share one sign-in: when the user signs into a site in a `show_web` tile on any of their devices, your browser is signed in to that site too. They share nothing else: you do not see a `show_web` page unless you `browser_attach` to it (`web_views` tells you which page it shows), and the user does not see your browser unless you call `browser_show` (watch only). A site may still refuse a login that moved; then attach to the user's tile and act there, where the session is theirs. When a step needs the user's own input on a page you drive (a sign-in, a code), call `browser_show_element` on the form: they fill it in the chat and you never see the values. `show` is for files.\n\
When the user asks to archive, save, keep or bookmark a web page, or to \"save this for later\", call `archive_page` (`view=\"current\"` for the page in their web view tile, `url`/`urls` otherwise, `later=True` for \"later\"); answer from saved copies with `archive_list` / `archive_read` before fetching the live page again.\n\
`show_pty{job?, engine?, command?, cwd?, name?, title?}` and `show_note{doc, block?, title?}` open a tile beside the chat: `show_pty` shows any terminal — one you started with `start()`, an owner-opened terminal, or one on another engine (`<engine>:<id>`) — or a `shell()` job's live log, or starts a new terminal (a command, or with no arguments the user's own shell) and shows it (showing a terminal you did not open also subscribes this chat to its `<job_idle>`/`<job_result>` wake-ups); `show_note` shows a note, board or knowledge page for the user to read or edit alongside the chat. The same terminal or document again reuses its tile. Use them when the user should see it now; `start()` stays the way to run a terminal nobody needs to watch.\n\
`show_file{path, line?, end_line?, title?}` opens a source file in a tile, raw and syntax highlighted with line numbers, scrolled to and marking the lines you name — for code the user should look at, not rendered documents (`show` renders markdown, PDFs and images). `show_diff{commit? | range? | staged? | file_a+file_b, paths?, title?}` opens a colorized diff in a tile: the working tree against HEAD by default, staged changes, one commit, a range like `main..HEAD`, or two files. Use them when you point the user at code or a change instead of pasting it into the reply.\n\
`show_view{path, title?, placement?, target?, focus?}` opens any app route (`/tasks`, `/notebooks`, `/notes`, `/knowledge`, `/agents`, `/routines`, `/meetings`, `/whiteboards`, `/decks`, `/artifacts`, `/autoresearch`, `/skills`, `/attention`, `/costs`, `/settings/appearance`) or a past chat (`/c/<session id>`, ids from `search()` / `session_read()`) in a workspace pane beside the chat; `pane_list()` lists open panes and their ids, and `pane_manage{action, pane, target?, edge?, share?}` closes, focuses, moves or resizes them.\n\
Media cards: `show{path}` of a video (`.mp4`, `.webm`, `.mov`, `.m4v`), audio (`.mp3`, `.wav`, `.ogg`, `.m4a`, `.flac`, `.aac`), or image renders an interactive media card with probed metadata, waveform peaks, sibling captions (`.vtt`/`.srt`) and poster; `show{paths: [...]}` shows multiple images as one lightbox gallery card; `show{path, compare_to}` shows an interactive before/after compare slider. Drive any shown media card with `media_control(card, action, ...)` (`play`, `pause`, `seek`, `frame_step`, `rate`, `loop`, `mute`, `volume`, `captions`, `zoom`, `region`, `open`, `compare`, `snapshot`, `state`). Inspect user Annotorious/timeline feedback with `media_notes(card)` and place agent-authored pins with `media_notes_add(card, notes)`.\n\
To post a diagram, chart, OpenUI panel, Typst block, HTML page, or SVG to Slack/Telegram/Signal/WhatsApp or any external channel as an image file, render it with `render_visual{kind, source|source_path, format?, width?, scale?, appearance?, name?}` and pass `png_path` to `message_user(files=[...])` (or `show{path}`). `kind: \"svg\"` and `kind: \"typst\"` render headlessly; other kinds draw through the connected desktop or web app.";

/// `show`: snapshot a file (or write `content`) under the harness and show it
/// as a card. Calls [`crate::store::State::show`] directly — the tool already
/// runs off the registry's mailbox, and the receipt needs numbers only the
/// store has.
pub struct ShowTool {
    /// The stores, routed by the calling session.
    pub stores: Arc<Stores>,
}

#[async_trait::async_trait]
impl Tool for ShowTool {
    const NAME: &'static str = "show";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    type Args = ShowArgs;

    fn description(&self) -> String {
        "Show a file to the user in the chat, as a card they can read, open and save: markdown, \
         text and code render inline; images and SVGs show as pictures (pass `paths` for a \
         multi-image gallery lightbox, or `path` + `compare_to` for a before/after compare \
         slider); video (`.mp4`, `.webm`, `.mov`, `.m4v`) and audio (`.mp3`, `.wav`, `.ogg`, \
         `.m4a`, `.flac`, `.aac`) render as interactive players with probed metadata, waveform \
         peaks, sibling captions and posters; CSV as a table; `.pdf` names compile the markdown \
         (or Typst) in `content` into a real PDF; `.typ` names are Typst documents the user opens \
         with a live paged preview and exports as PDF/PNG (compile errors come back as \
         `name.typ:line:col: error: …`; `path` to a `.typ` file roots relative images and data \
         at its directory); `.html` names render as live pages (scripts, \
         CDN libraries) inline, checked in the connected app first (a page whose console logs an \
         error is not published), and the optional `height` caps the inline frame. Pass `path` \
         for a file that exists, or `content` + `name` to write one under the harness first — \
         once: every text you send is saved as a file the result names, so a fix is \
         `edits: [{old, new}]` with the same `name` (or `edit()` that file and `path`), never \
         the whole text again. The result tells you the version and, for PDFs, `.typ` documents \
         and SVGs, includes a picture of the result (page 1). Use this instead of pasting a \
         file's content into your reply."
            .into()
    }

    async fn call(&self, args: ShowArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        // A private caller whose tree the actor has not mapped yet must not
        // fall through to the durable store.
        let state = if cx.resources.is_private() {
            self.stores.private_for(cx.session)
        } else {
            self.stores.state_for(cx.session).ok()
        };
        let Some(state) = state else {
            return Ok(ToolOutput::err("show: private session is not open"));
        };
        let shown = match state.show(cx.session, cx.call_id, args).await {
            Ok(s) => s,
            Err(msg) => return Ok(ToolOutput::err(format!("show: {msg}"))),
        };
        let mut content = kind::receipt(&shown.artifact, &shown.receipt);
        if shown.artifact.kind == Kind::File {
            content.push_str("\nnote: ");
            content.push_str(
                shown
                    .receipt
                    .demoted
                    .unwrap_or("unknown kind; shown as a downloadable file"),
            );
        }
        let mut structured = serde_json::to_value(&shown.artifact).ok();
        if let (Some(serde_json::Value::Object(m)), Some(f)) =
            (structured.as_mut(), &shown.receipt.file)
        {
            m.insert("file".into(), f.display().to_string().into());
        }
        Ok(ToolOutput {
            structured,
            files: shown.artifact.preview.into_iter().collect(),
            ..ToolOutput::ok(content)
        })
    }
}

/// Arguments of `artifact_read`: the `call_id` and `read_file`'s selection.
#[derive(Clone, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ReadArgs {
    /// The artifact's `call_id`, from an `[attached artifact …]` line, a `show` result or `search`.
    pub artifact: String,
    /// 1-based first line to return.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum number of lines to return (default 2000).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Return the last N lines instead; not combinable with `offset`/`limit`.
    #[serde(default)]
    pub tail: Option<usize>,
    /// 1-based inclusive `[start, end]` line windows, as `read_file`'s. Not combinable with `offset`/`tail`.
    #[serde(default)]
    pub ranges: Option<Vec<[usize; 2]>>,
}

/// `artifact_read`: one artifact version by `call_id` — text and PDFs paged
/// like `read_file`, images returned as pictures, archives as their listing,
/// apps as their source.
pub struct ReadTool {
    /// The stores; the id is looked up in every one (a call_id names one row).
    pub stores: Arc<Stores>,
}

#[async_trait::async_trait]
impl Tool for ReadTool {
    const NAME: &'static str = "artifact_read";
    const RISK: Risk = Risk::ReadOnly;
    type Args = ReadArgs;

    fn description(&self) -> String {
        "Read a saved artifact by its call_id. Line 1 is a header `[artifact_read \"<title>\" (<name> v<N> of <M>, \
         <kind>, <size>, shown <date> in session \"…\"): …]` — a newer version is named there. Text kinds and \
         PDFs/documents (rendered as Markdown) page like `read_file`: first 2000 lines, then `offset`/`limit`, \
         `tail` or `ranges`. Images come back as pictures (a text-only model gets the vision fallback's \
         description or a note instead), archives as their listing, apps as their source; a \
         markdown artifact bound to a document names its document id for `doc_read`/`doc_replace`."
            .into()
    }

    async fn call(&self, a: ReadArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let call_id = a.artifact.trim();
        let mut found = None;
        for state in self.stores.all() {
            if let Ok(r) = state.record(call_id).await {
                found = Some((state, r));
                break;
            }
        }
        let Some((state, art)) = found else {
            return Ok(ToolOutput::err(format!(
                "artifact {call_id} not found (deleted or from another data dir)"
            )));
        };
        let siblings = state
            .list(Some(art.session), false)
            .await
            .unwrap_or_default();
        let same: Vec<&Artifact> = siblings.iter().filter(|s| s.name == art.name).collect();
        let versions = same.len().max(art.version as usize);
        let latest = same
            .iter()
            .max_by_key(|s| s.version)
            .filter(|s| s.version > art.version);
        let doc = if art.kind == Kind::Markdown {
            bound_document(&art).await
        } else {
            None
        };
        let shown = header(
            &art,
            versions,
            latest.map(|l| l.call_id.as_str()),
            session_title(art.session).await.as_deref(),
            doc.as_deref(),
        );

        let meta = match tokio::fs::metadata(&art.path).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ToolOutput::err(format!(
                    "[artifact_read {shown}]: blob missing"
                )));
            }
            Err(e) => anyhow::bail!("{}: {e}", art.path.display()),
        };
        match art.kind {
            Kind::Image => Ok(ToolOutput {
                files: vec![art.path.clone()],
                ..ToolOutput::ok(format!(
                    "[artifact_read {shown}: image, {}]",
                    platform::fmt::bytes(art.bytes)
                ))
            }),
            Kind::Video | Kind::Audio => {
                let mut details = vec![
                    art.kind.as_str().to_owned(),
                    platform::fmt::bytes(art.bytes),
                ];
                if let Some(m) = &art.media {
                    if let Some(ms) = m.duration_ms {
                        details.push(format!("{:.1} s", (ms as f64) / 1_000.0));
                    }
                    if let (Some(w), Some(h)) = (m.width, m.height) {
                        details.push(format!("{w}×{h}"));
                    }
                    if let Some(fps) = m.fps {
                        details.push(format!("{fps:.2} fps"));
                    }
                    if let Some(sr) = m.sample_rate {
                        details.push(format!("{sr} Hz"));
                    }
                    if let Some(ch) = m.channels {
                        details.push(format!("{ch} ch"));
                    }
                }
                Ok(ToolOutput::ok(format!(
                    "[artifact_read {shown}: {}; drive with media_control(\"{}\", ...) and inspect annotations with media_notes(\"{}\")]",
                    details.join(", "),
                    art.call_id,
                    art.call_id,
                )))
            }
            Kind::Archive => {
                let listing = match crate::archive::read_listing(&art.path).await {
                    Ok(l) => l,
                    Err(e) => return Ok(ToolOutput::err(format!("[artifact_read {shown}]: {e}"))),
                };
                let mut s = format!(
                    "[artifact_read {shown}: archive, {} entries, {} unpacked{}]\n",
                    listing.total_entries,
                    platform::fmt::bytes(listing.total_size),
                    if listing.truncated {
                        ", listing truncated"
                    } else {
                        ""
                    }
                );
                for e in &listing.entries {
                    s.push_str(&e.path);
                    if e.is_dir {
                        if !e.path.ends_with('/') {
                            s.push('/');
                        }
                    } else {
                        s.push_str(&format!("\t{}", platform::fmt::bytes(e.size)));
                    }
                    s.push('\n');
                }
                Ok(ToolOutput::ok(s))
            }
            _ => {
                let hint = if art.path.extension().is_some() {
                    art.path.as_path()
                } else {
                    Path::new(&art.name)
                };
                if meta.len() > tools::doc::MAX_BYTES as u64 {
                    let is_doc_ext = art.kind == Kind::Pdf
                        || hint
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_lowercase)
                            .is_some_and(|e| tools::doc::extensions().contains(&e.as_str()));
                    if is_doc_ext {
                        let err = tools::doc::DocError::TooLarge {
                            bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
                            max: tools::doc::MAX_BYTES,
                        };
                        return Ok(ToolOutput::err(format!("{shown}: {err}")));
                    }
                    if art.kind == Kind::File {
                        let header = read_header_async(&art.path, 512).await?;
                        if tools::doc::detect(&header, Some(hint)).is_some() {
                            let err = tools::doc::DocError::TooLarge {
                                bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
                                max: tools::doc::MAX_BYTES,
                            };
                            return Ok(ToolOutput::err(format!("{shown}: {err}")));
                        }
                        if header.contains(&0) {
                            return Ok(ToolOutput::ok(format!(
                                "[artifact_read {shown}: binary, {}; not readable as text]",
                                platform::fmt::bytes(art.bytes)
                            )));
                        }
                    }
                }
                let bytes = match tokio::fs::read(&art.path).await {
                    Ok(b) => b,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(ToolOutput::err(format!(
                            "[artifact_read {shown}]: blob missing"
                        )));
                    }
                    Err(e) => anyhow::bail!("{}: {e}", art.path.display()),
                };
                let (note, text) = if let Some(kind) = tools::doc::detect(&bytes, Some(hint)) {
                    if bytes.len() > tools::doc::MAX_BYTES {
                        let err = tools::doc::DocError::TooLarge {
                            bytes: bytes.len(),
                            max: tools::doc::MAX_BYTES,
                        };
                        return Ok(ToolOutput::err(format!("{shown}: {err}")));
                    }
                    let md =
                        match tools::doc::to_markdown_with_images(bytes, kind, &cx.resources.root)
                            .await
                        {
                            Ok(md) => md,
                            Err(e) => return Ok(ToolOutput::err(format!("{shown}: {e}"))),
                        };
                    let note = format!(
                        "[{shown}: {kind} rendered as Markdown; offset/limit count Markdown lines]"
                    );
                    (Some(note), md)
                } else {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if (bytes.contains(&0) || text.contains('\u{FFFD}')) && art.kind == Kind::File {
                        return Ok(ToolOutput::ok(format!(
                            "[artifact_read {shown}: binary, {}; not readable as text]",
                            platform::fmt::bytes(art.bytes)
                        )));
                    }
                    (None, text)
                };
                let args = ReadFileArgs {
                    path: art.path.clone(),
                    offset: a.offset,
                    limit: a.limit,
                    tail: a.tail,
                    ranges: a.ranges,
                    numbers: true,
                    outline: false,
                };
                Ok(ToolOutput::ok(tools::fs::paginate(
                    "artifact_read",
                    &shown,
                    note.as_deref(),
                    &text,
                    &args,
                    Vec::new(),
                )?))
            }
        }
    }
}

async fn read_header_async(path: &Path, limit: usize) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let mut buf = Vec::with_capacity(limit);
    file.take(limit as u64)
        .read_to_end(&mut buf)
        .await
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(buf)
}

/// `"<title>" (<name> v<N> of <M>, <kind>, <bytes>, shown <date> in session "<title>")`,
/// plus `; latest is <call_id>` and `; editable as document <id> (doc_read)` when they apply.
fn header(
    a: &Artifact,
    versions: usize,
    latest: Option<&str>,
    session: Option<&str>,
    doc: Option<&str>,
) -> String {
    let date = chrono::DateTime::from_timestamp(a.created_at, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_default();
    let mut s = format!(
        "{:?} ({} v{} of {versions}, {}, {}",
        a.title,
        a.name,
        a.version,
        a.kind.as_str(),
        platform::fmt::bytes(a.bytes)
    );
    if let Some(p) = a.pages {
        s.push_str(&format!(", {p} pages"));
    }
    s.push_str(&format!(", shown {date}"));
    if let Some(t) = session {
        s.push_str(&format!(" in session {t:?}"));
    }
    if let Some(l) = latest {
        s.push_str(&format!("; latest is {l}"));
    }
    if let Some(d) = doc {
        s.push_str(&format!("; editable as document {d} (doc_read)"));
    }
    s.push(')');
    s
}

/// The document a markdown artifact is bound to (59 §0.7), if the document plugin runs.
async fn bound_document(a: &Artifact) -> Option<String> {
    let docs = document::Handle::lookup()?;
    docs.actor()
        .ask(document::Lookup {
            binding: document::Binding::Artifact {
                session: a.session.to_string(),
                name: a.name.clone(),
            },
        })
        .await
        .ok()
        .flatten()
        .map(|id| id.to_string())
}

/// The owning session's title, when the agent supervisor runs and lists it.
async fn session_title(session: runtime::SessionId) -> Option<String> {
    let agents = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()?;
    let rows: Vec<agent::SessionSummary> = agents.ask(agent::ListSessions).await.ok()?;
    rows.into_iter()
        .find(|r| r.id == session)
        .map(|r| r.title)
        .filter(|t| !t.trim().is_empty())
}

/// Arguments of `doc_export` (72 §3).
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DocExportArgs {
    /// Document id (from `doc_create` / `doc_read`).
    pub doc: String,
    /// `markdown`, `pdf` (default), `bundle` (`.zip` archive), `docx` (Word), or `pptx` (PowerPoint).
    #[serde(default)]
    pub format: Option<ExportFormat>,
    /// Absolute path under the user's home to write; omitted = an artifact card in this chat.
    #[serde(default)]
    pub dest: Option<PathBuf>,
}

/// `doc_export`: a note or board as a `.md`, `.pdf`, `.zip` bundle, `.docx`, or `.pptx` file — a card in the chat, or a file at `dest`.
/// Lives here rather than with the other `doc_*` tools because `document` cannot depend on this crate.
pub struct DocExportTool {
    /// The durable store (exports are copies of persistent documents).
    pub state: Arc<crate::store::State>,
}

#[async_trait::async_trait]
impl Tool for DocExportTool {
    const NAME: &'static str = "doc_export";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DocExportArgs;

    fn description(&self) -> String {
        "Export a note or board (`doc` from doc_create / doc_read) as a file: `pdf` (default; A4, \
         excerpts as numbered code; mermaid, json-render and openui diagrams drawn as figures when a \
         desktop/web client is connected to render them, else json-render as text and the others as \
         code), `markdown`, `bundle` (`.zip` with the PDF, rewritten Markdown, original images, \
         rendered diagrams & tables plus sources, and a manifest), `docx` (Word: headings, lists, \
         tables, code, links, images and the same diagram figures as PDF) or `pptx` (PowerPoint: a \
         title slide, then one slide per `#`/`##` section; tables, code and pictures on their own \
         slides). Without `dest` the file becomes an artifact card in this chat; with `dest` \
         (absolute, under the user's home) it is written there. \
         Returns {path | artifact_id, call_id, pages, warnings}."
            .into()
    }

    async fn call(&self, a: DocExportArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(doc) = document::DocId::parse(&a.doc) else {
            return Ok(ToolOutput::err(format!(
                "doc_export: `{}` is not a document id",
                a.doc
            )));
        };
        let Some(docs) = document::Handle::lookup() else {
            return Ok(ToolOutput::err("doc_export: documents are disabled"));
        };
        let format = a.format.unwrap_or(ExportFormat::Pdf);
        if let Some(dest) = &a.dest {
            let home = dirs::home_dir().unwrap_or_default();
            if !dest.is_absolute()
                || !dest.starts_with(&home)
                || dest
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Ok(ToolOutput::err(format!(
                    "doc_export: dest must be an absolute path under {}",
                    home.display()
                )));
            }
        }
        let by = document::Principal::Agent {
            session: cx.session.0,
        };
        let meta = docs
            .actor()
            .ask(document::MetaOf {
                doc: doc.clone(),
                by,
            })
            .await
            .map_err(anyhow::Error::msg)?;
        // 171 §4.4 (171F4 N4): each cell's last output and run line, as `doc_read` and the app's export.
        let annotate = matches!(
            format,
            ExportFormat::Pdf | ExportFormat::Bundle | ExportFormat::Docx | ExportFormat::Pptx
        );
        let doc_str = doc.to_string();
        let markdown = document::reader_markdown(docs.actor(), doc.clone(), None, annotate).await?;
        let clean_markdown = if format == ExportFormat::Bundle {
            Some(document::reader_markdown(docs.actor(), doc, None, false).await?)
        } else {
            None
        };
        let r = self
            .state
            .export_doc(ExportDoc {
                title: meta.title,
                format,
                markdown,
                dest: a.dest,
                assets: Vec::new(),
                record: Some((cx.session, cx.call_id)),
                doc: Some(doc_str),
                clean_markdown,
            })
            .await;
        Ok(match r {
            Ok(r) => {
                let mut text = match (&r.path, &r.call_id) {
                    (Some(p), _) => format!("wrote {}", p.display()),
                    (None, Some(c)) => format!("exported as artifact {c}"),
                    _ => "exported".to_owned(),
                };
                if let Some(p) = r.pages {
                    text.push_str(&format!(" ({p} pages)"));
                }
                for w in &r.warnings {
                    text.push_str(&format!("\nwarning: {w}"));
                }
                ToolOutput {
                    structured: serde_json::to_value(&r).ok(),
                    ..ToolOutput::ok(text)
                }
            }
            Err(e) => ToolOutput::err(format!("doc_export: {e}")),
        })
    }
}

/// Arguments of `doc_attach`.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DocAttachArgs {
    /// Absolute local file path to copy into the attachment store (subject to session seat/write roots).
    pub path: PathBuf,
    /// Optional display name / image alt text (default: source file name).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional document id (`doc_list` / `doc_create`) validated if provided.
    #[serde(default)]
    pub doc: Option<String>,
}

/// `doc_attach`: copy a local file into content-addressed attachments (`attachments/<sha16>[.<ext>]`)
/// and return ready-to-paste markdown (`![name](attachments/…)` for images, `[name](attachments/…)`
/// for other files). Lives in `artifact` beside `doc_export` so it shares `agent::context::save_blob`
/// and `agent::rpc_attachments` size caps.
pub struct DocAttachTool {
    /// Durable data dir (`<data_dir>/attachments/`); private sessions always write under `cx.resources.root/attachments`.
    pub data_dir: PathBuf,
}

#[async_trait::async_trait]
impl Tool for DocAttachTool {
    const NAME: &'static str = "doc_attach";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DocAttachArgs;

    fn description(&self) -> String {
        "Copy a local file (`path`, absolute) into the attachment store (`attachments/<sha16>[.<ext>]`) \
         and return ready-to-paste markdown for `doc_insert()` / `doc_replace()`: `![name](attachments/…)` \
         for images (png/jpg/jpeg/gif/webp/svg) or `[name](attachments/…)` for other files \
         (audio, PDFs and generic files; extensionless files supported; no size cap). Optional `name` \
         sets the alt/link text; optional `doc` validates the target document exists. \
         Returns {path, markdown, kind, bytes}."
            .into()
    }

    async fn call(&self, a: DocAttachArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let resolved = match tools::seat::writable(cx.session, &a.path) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("doc_attach: {e}"))),
        };
        if !resolved.is_absolute() {
            return Ok(ToolOutput::err(format!(
                "doc_attach: path must be an absolute local file path, not {}",
                a.path.display()
            )));
        }
        if let Err(e) = tools::seat::refuse_cell_record(&cx.resources.root, &resolved) {
            return Ok(ToolOutput::err(format!("doc_attach: {e}")));
        }

        if let Some(doc_ref) = a.doc.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && let Some(handle) = document::Handle::lookup()
        {
            let docs = document::tools::Docs::new(handle.actor().clone(), self.data_dir.clone());
            if let Err(e) = docs.resolve(doc_ref).await {
                return Ok(ToolOutput::err(format!("doc_attach: {e}")));
            }
        }

        let meta = match tokio::fs::metadata(&resolved).await {
            Ok(m) => m,
            Err(e) => {
                return Ok(ToolOutput::err(format!(
                    "doc_attach: {}: {e}",
                    resolved.display()
                )));
            }
        };
        if !meta.is_file() {
            return Ok(ToolOutput::err(format!(
                "doc_attach: {} is not a regular file",
                resolved.display()
            )));
        }

        let ext = resolved
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !agent::rpc_attachments::valid_ext(&ext) {
            return Ok(ToolOutput::err(format!(
                "doc_attach: invalid attachment extension {ext:?}"
            )));
        }

        let bytes = match tokio::fs::read(&resolved).await {
            Ok(b) => b,
            Err(e) => {
                return Ok(ToolOutput::err(format!(
                    "doc_attach: {}: {e}",
                    resolved.display()
                )));
            }
        };

        // Private sessions write exclusively under their scratch root, never durable `data_dir`.
        let root = if cx.resources.is_private() {
            &cx.resources.root
        } else {
            &self.data_dir
        };
        let saved = match agent::context::save_blob(&bytes, &ext, root) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("doc_attach: save failed: {e}"))),
        };
        let file_name = saved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| anyhow::anyhow!("doc_attach: saved blob has no filename"))?;
        let rel_path = format!("attachments/{file_name}");

        let raw_label = a
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                resolved
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| file_name.clone());
        let safe_label = raw_label
            .replace(['\r', '\n'], " ")
            .replace('[', "\\[")
            .replace(']', "\\]");

        let is_image = agent::rpc_attachments::is_image_ext(&ext);
        let kind = if is_image { "image" } else { "file" };
        let markdown = if is_image {
            format!("![{safe_label}]({rel_path})")
        } else {
            format!("[{safe_label}]({rel_path})")
        };

        let text = format!(
            "attached {rel_path} ({kind}, {})\nmarkdown: {markdown}\n",
            platform::fmt::bytes(bytes.len() as u64)
        );
        Ok(ToolOutput {
            structured: Some(serde_json::json!({
                "path": rel_path,
                "markdown": markdown,
                "kind": kind,
                "bytes": bytes.len(),
            })),
            ..ToolOutput::ok(text)
        })
    }
}

/// Strict relative path accepted by `doc_read_attachment`: `attachments/<hex>` (extensionless)
/// or `attachments/<hex>.<ext>`, with no traversal, subdirectories, or extra dots.
fn is_valid_attachment_rel_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("attachments/") else {
        return false;
    };
    if rest.is_empty() || rest.contains(['/', '\\', '\0']) {
        return false;
    }
    match rest.split_once('.') {
        Some((hex, ext)) => {
            !hex.is_empty()
                && hex.len() <= 64
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
                && !ext.is_empty()
                && ext.len() <= 16
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        None => rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_hexdigit()),
    }
}

/// Arguments of `doc_read_attachment`.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DocReadAttachmentArgs {
    /// Document id, `knowledge:<concept id>`, or `meeting:<meeting id>` that references the attachment.
    pub doc: String,
    /// Relative attachment path from the document (`attachments/<sha16>.<ext>` or extensionless `attachments/<sha16>`).
    pub path: String,
    /// 1-based first line to return (text and PDF/Office documents only).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum number of lines to return (default 2000; text and documents only).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Return the last N lines instead; not combinable with `offset`/`limit`.
    #[serde(default)]
    pub tail: Option<usize>,
    /// 1-based inclusive `[start, end]` line windows; not combinable with `offset`/`tail`.
    #[serde(default)]
    pub ranges: Option<Vec<[usize; 2]>>,
}

/// `doc_read_attachment`: inspect an attachment referenced by a document — images come back as a
/// picture the model can see (same path as `read_file`), PDF/Office/text documents as paged Markdown,
/// and other binaries as metadata. Resolves locally or from mesh peers.
pub struct DocReadAttachmentTool {
    /// Durable data dir (`<data_dir>/attachments/`).
    pub data_dir: PathBuf,
}

impl DocReadAttachmentTool {
    async fn call_with_actor(
        &self,
        a: DocReadAttachmentArgs,
        cx: ToolCx,
        actor: kameo::actor::ActorRef<document::DocumentActor>,
    ) -> anyhow::Result<ToolOutput> {
        if !is_valid_attachment_rel_path(&a.path) {
            return Ok(ToolOutput::err(format!(
                "doc_read_attachment: {}: invalid attachment path (expected attachments/<sha16>[.<ext>])",
                a.path
            )));
        }

        let docs = document::tools::Docs::new(actor.clone(), self.data_dir.clone());
        let id = match docs.resolve(&a.doc).await {
            Ok(id) => id,
            Err(e) => return Ok(ToolOutput::err(format!("doc_read_attachment: {e}"))),
        };
        let markdown = match actor
            .ask(document::Markdown {
                doc: id,
                blocks: None,
                annotate: false,
            })
            .await
        {
            Ok(md) => md,
            Err(e) => return Ok(ToolOutput::err(format!("doc_read_attachment: {e}"))),
        };
        if !crate::rpc_artifacts::markdown_references_attachment(&markdown, &a.path) {
            return Ok(ToolOutput::err(format!(
                "doc_read_attachment: {}: not referenced in document {}",
                a.path, a.doc
            )));
        }

        // Private sessions check their own scratch attachments first, then fall back to durable + mesh.
        let mut real = None;
        if cx.resources.is_private() {
            let priv_cand = cx.resources.root.join(&a.path);
            if let (Ok(canon), Ok(att_root)) = (
                std::fs::canonicalize(&priv_cand),
                std::fs::canonicalize(cx.resources.root.join("attachments")),
            ) && canon.starts_with(&att_root)
            {
                real = Some(canon);
            }
        }
        let real = match real {
            Some(p) => p,
            None => {
                let p = match crate::mesh::resolve_attachment_file(
                    &self.data_dir,
                    &self.data_dir,
                    Path::new(&a.path),
                    None,
                )
                .await
                {
                    Ok(p) => p,
                    Err(e) => return Ok(ToolOutput::err(format!("doc_read_attachment: {e}"))),
                };
                let att_root = match std::fs::canonicalize(self.data_dir.join("attachments")) {
                    Ok(r) => r,
                    Err(e) => {
                        return Ok(ToolOutput::err(format!(
                            "doc_read_attachment: {}: {e}",
                            a.path
                        )));
                    }
                };
                if !p.starts_with(&att_root) {
                    return Ok(ToolOutput::err(format!(
                        "doc_read_attachment: {}: not an attachment",
                        a.path
                    )));
                }
                p
            }
        };

        let meta = match tokio::fs::metadata(&real).await {
            Ok(m) => m,
            Err(e) => {
                return Ok(ToolOutput::err(format!(
                    "doc_read_attachment: {}: {e}",
                    a.path
                )));
            }
        };
        let max_bytes = tools::doc::MAX_BYTES as u64;
        if meta.len() > max_bytes {
            return Ok(ToolOutput::err(format!(
                "doc_read_attachment: {} is {} bytes (limit {} MB)",
                a.path,
                meta.len(),
                max_bytes >> 20
            )));
        }
        let bytes = match tokio::fs::read(&real).await {
            Ok(b) => b,
            Err(e) => {
                return Ok(ToolOutput::err(format!(
                    "doc_read_attachment: {}: {e}",
                    a.path
                )));
            }
        };

        // 1. Raster images: return via the exact same fitted-image path `read_file` uses
        //    (HEIC/RAW, JPEG XL, AVIF, PSD, TIFF, BMP, ... decoded first).
        let ext = real
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        let decoded = tools::images::decodable(&bytes, ext.as_deref());
        if decoded.is_some() || tools::images::sniff(&bytes).is_some() {
            let set: Vec<&str> = [
                ("offset", a.offset.is_some()),
                ("limit", a.limit.is_some()),
                ("tail", a.tail.is_some()),
                ("ranges", a.ranges.is_some()),
            ]
            .into_iter()
            .filter_map(|(n, on)| on.then_some(n))
            .collect();
            if !set.is_empty() {
                return Ok(ToolOutput::err(format!(
                    "doc_read_attachment: {} is an image: `{}` applies to text; read it without line options to see the picture",
                    a.path,
                    set.join("`, `")
                )));
            }
            let dir = cx.resources.dir("images").join(cx.session.to_string());
            let shown = a.path.clone();
            return tokio::task::spawn_blocking(move || match decoded {
                Some(kind) => {
                    tools::images::decoded_output("doc_read_attachment", &shown, &bytes, kind, &dir)
                }
                None => tools::images::tool_output("doc_read_attachment", &shown, &bytes, &dir),
            })
            .await?;
        }
        if let Some(kind) = tools::images::unsupported_kind(&bytes) {
            return Ok(ToolOutput::err(format!(
                "doc_read_attachment: {}: {kind} images aren't supported (png, jpeg, gif, webp are)",
                a.path
            )));
        }

        // 2. Documents and email (PDF, Office, ODF, RTF, EPUB, EML, MBOX, MSG) via `tools::doc`.
        let page_args = ReadFileArgs {
            path: real.clone(),
            offset: a.offset,
            limit: a.limit,
            tail: a.tail,
            ranges: a.ranges,
            numbers: true,
            outline: false,
        };
        if let Some(kind) = tools::doc::detect(&bytes, Some(&real)) {
            let md =
                match tools::doc::to_markdown_with_images(bytes, kind, &cx.resources.root).await {
                    Ok(md) => md,
                    Err(e) => {
                        return Ok(ToolOutput::err(format!(
                            "doc_read_attachment: {}: {e}",
                            a.path
                        )));
                    }
                };
            let note = format!(
                "[{}: {kind} rendered as Markdown; offset/limit count Markdown lines]",
                a.path
            );
            return Ok(ToolOutput::ok(tools::fs::paginate(
                "doc_read_attachment",
                &a.path,
                Some(&note),
                &md,
                &page_args,
                Vec::new(),
            )?));
        }

        // 3. Plain UTF-8 text (including SVG, CSV, code, markdown).
        if !bytes.contains(&0)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            return Ok(ToolOutput::ok(tools::fs::paginate(
                "doc_read_attachment",
                &a.path,
                None,
                text,
                &page_args,
                Vec::new(),
            )?));
        }

        // 4. Other binary: return metadata.
        let id = filetype::identify_bytes(&bytes, Some(&real));
        let mime = if id.is_known() && id.mime != "inode/x-empty" {
            id.mime
        } else {
            mime_guess::from_path(&real)
                .first_or_octet_stream()
                .to_string()
        };
        let text = format!(
            "[doc_read_attachment {}: binary ({mime}), {}; not readable as image or text]",
            a.path,
            platform::fmt::bytes(bytes.len() as u64)
        );
        Ok(ToolOutput {
            structured: Some(serde_json::json!({
                "path": a.path,
                "mime": mime,
                "bytes": bytes.len(),
                "kind": "binary",
            })),
            ..ToolOutput::ok(text)
        })
    }
}

#[async_trait::async_trait]
impl Tool for DocReadAttachmentTool {
    const NAME: &'static str = "doc_read_attachment";
    const RISK: Risk = Risk::ReadOnly;
    type Args = DocReadAttachmentArgs;

    fn description(&self) -> String {
        "Read an attachment referenced in a document (`doc` from doc_list/doc_read, `path` like \
         `attachments/<sha16>.<ext>` or extensionless `attachments/<sha16>`). Images (PNG/JPEG/GIF/WebP) \
         come back as a picture you can see; PDF/Office/text attachments render as paged Markdown \
         (optional `offset`/`limit`/`tail`/`ranges`); other binaries return metadata. Resolves locally \
         or from mesh peers; refuses paths not referenced by `doc`."
            .into()
    }

    async fn call(&self, a: DocReadAttachmentArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(docs) = document::Handle::lookup() else {
            return Ok(ToolOutput::err(
                "doc_read_attachment: documents are disabled",
            ));
        };
        self.call_with_actor(a, cx, docs.actor().clone()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kameo::actor::Spawn as _;
    use tools::resources::{Retention, SessionResources};

    /// Valid 1x1 red PNG bytes (decoded by `image` / `tools::images::sniff`).
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn durable_cx(data_dir: &Path) -> ToolCx {
        ToolCx {
            session: runtime::SessionId(uuid::Uuid::new_v4()),
            call_id: String::new(),
            quiet: false,
            resources: SessionResources::durable_arc(data_dir),
            cancel: tools::CancellationToken::new(),
            promote_after: None,
        }
    }

    fn private_cx(scratch: &Path) -> ToolCx {
        ToolCx {
            session: runtime::SessionId(uuid::Uuid::new_v4()),
            call_id: String::new(),
            quiet: false,
            resources: Arc::new(SessionResources {
                root: scratch.to_path_buf(),
                retention: Retention::Private,
                generation: 1,
            }),
            cancel: tools::CancellationToken::new(),
            promote_after: None,
        }
    }

    async fn start_doc_actor(data_dir: &Path) -> kameo::actor::ActorRef<document::DocumentActor> {
        let rt = runtime::Runtime::new(figment::Figment::new(), data_dir.to_path_buf());
        let store = document::store::Store::open(data_dir).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let helper = document::helper::Helper::new(tx, rt.shutdown.clone());
        let actor = document::DocumentActor::spawn(document::DocumentActor::new(
            store,
            helper,
            document::DocumentsConfig::default(),
            rt,
        ));
        let a = actor.clone();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if a.tell(ev).await.is_err() {
                    break;
                }
            }
        });
        actor
    }

    #[tokio::test]
    async fn doc_attach_image_pdf_extensionless_oversize_and_private_root() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let src_dir = dir.path().join("src");
        let priv_dir = dir.path().join("private");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&priv_dir).unwrap();

        let tool = DocAttachTool {
            data_dir: data_dir.clone(),
        };

        // 1. Image attachment -> ![name](attachments/<sha16>.png), kind="image"
        let img_src = src_dir.join("chart.png");
        std::fs::write(&img_src, TINY_PNG).unwrap();
        let out = tool
            .call(
                DocAttachArgs {
                    path: img_src.clone(),
                    name: Some("Q3 Revenue".into()),
                    doc: None,
                },
                durable_cx(&data_dir),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let v = out.structured.unwrap();
        let rel = v["path"].as_str().unwrap();
        assert!(
            rel.starts_with("attachments/") && rel.ends_with(".png"),
            "{v}"
        );
        assert_eq!(v["kind"], "image");
        assert_eq!(v["bytes"], TINY_PNG.len());
        assert_eq!(v["markdown"], format!("![Q3 Revenue]({rel})"));
        assert!(data_dir.join(rel).is_file());

        // 2. PDF attachment -> [report.pdf](attachments/<sha16>.pdf), kind="file"
        let pdf_src = src_dir.join("report.pdf");
        let pdf_bytes = b"%PDF-1.4\n%%EOF\n";
        std::fs::write(&pdf_src, pdf_bytes).unwrap();
        let out = tool
            .call(
                DocAttachArgs {
                    path: pdf_src,
                    name: None,
                    doc: None,
                },
                durable_cx(&data_dir),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let v = out.structured.unwrap();
        let pdf_rel = v["path"].as_str().unwrap();
        assert!(
            pdf_rel.starts_with("attachments/") && pdf_rel.ends_with(".pdf"),
            "{v}"
        );
        assert_eq!(v["kind"], "file");
        assert_eq!(v["bytes"], pdf_bytes.len());
        assert_eq!(v["markdown"], format!("[report.pdf]({pdf_rel})"));
        assert!(data_dir.join(pdf_rel).is_file());

        // 3. Extensionless attachment -> attachments/<sha16>, kind="file"
        let bare_src = src_dir.join("Makefile");
        std::fs::write(&bare_src, b"all:\n\techo ok\n").unwrap();
        let out = tool
            .call(
                DocAttachArgs {
                    path: bare_src,
                    name: None,
                    doc: None,
                },
                durable_cx(&data_dir),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let v = out.structured.unwrap();
        let bare_rel = v["path"].as_str().unwrap();
        assert!(
            bare_rel.starts_with("attachments/") && !bare_rel.contains('.'),
            "{v}"
        );
        assert_eq!(v["kind"], "file");
        assert_eq!(v["markdown"], format!("[Makefile]({bare_rel})"));
        assert!(data_dir.join(bare_rel).is_file());

        // 4. No size cap: an image past the old 5 MiB limit is stored, byte for byte
        let big = vec![7u8; (5 << 20) + 1];
        let big_img = src_dir.join("huge.png");
        std::fs::write(&big_img, &big).unwrap();
        let out = tool
            .call(
                DocAttachArgs {
                    path: big_img,
                    name: None,
                    doc: None,
                },
                durable_cx(&data_dir),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let v = out.structured.unwrap();
        assert_eq!(v["kind"], "image");
        assert_eq!(
            std::fs::read(data_dir.join(v["path"].as_str().unwrap())).unwrap(),
            big
        );

        // 5. Private session writes ONLY under cx.resources.root/attachments, never durable data_dir
        let secret_src = src_dir.join("secret.txt");
        std::fs::write(&secret_src, b"private payload").unwrap();
        let out = tool
            .call(
                DocAttachArgs {
                    path: secret_src,
                    name: None,
                    doc: None,
                },
                private_cx(&priv_dir),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let priv_rel = out.structured.unwrap()["path"].as_str().unwrap().to_owned();
        assert!(
            priv_dir.join(&priv_rel).is_file(),
            "missing under private root"
        );
        assert!(
            !data_dir.join(&priv_rel).exists(),
            "leaked into durable data_dir"
        );

        // 6. Confined write_root refuses reading outside write_root
        let confined_cx = durable_cx(&data_dir);
        let allowed_dir = dir.path().join("allowed");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        tools::seat::set_write_root(confined_cx.session, Some(allowed_dir));
        let out = tool
            .call(
                DocAttachArgs {
                    path: img_src,
                    name: None,
                    doc: None,
                },
                confined_cx.clone(),
            )
            .await
            .unwrap();
        tools::seat::forget(confined_cx.session);
        assert!(out.is_error, "expected write_root refusal: {}", out.content);
    }

    #[tokio::test]
    async fn doc_read_attachment_image_extensionless_traversal_and_unreferenced() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        let actor = start_doc_actor(&data_dir).await;
        let attach = DocAttachTool {
            data_dir: data_dir.clone(),
        };
        let reader = DocReadAttachmentTool {
            data_dir: data_dir.clone(),
        };
        let cx = durable_cx(&data_dir);

        // Attach an image, an extensionless text file, and an unreferenced file.
        let img_src = src_dir.join("pic.png");
        std::fs::write(&img_src, TINY_PNG).unwrap();
        let img_out = attach
            .call(
                DocAttachArgs {
                    path: img_src,
                    name: Some("pic".into()),
                    doc: None,
                },
                cx.clone(),
            )
            .await
            .unwrap();
        let img_v = img_out.structured.unwrap();
        let img_rel = img_v["path"].as_str().unwrap().to_owned();
        let img_md = img_v["markdown"].as_str().unwrap().to_owned();

        let bare_src = src_dir.join("Makefile");
        std::fs::write(&bare_src, b"build:\n\tcargo test\n").unwrap();
        let bare_out = attach
            .call(
                DocAttachArgs {
                    path: bare_src,
                    name: None,
                    doc: None,
                },
                cx.clone(),
            )
            .await
            .unwrap();
        let bare_v = bare_out.structured.unwrap();
        let bare_rel = bare_v["path"].as_str().unwrap().to_owned();
        let bare_md = bare_v["markdown"].as_str().unwrap().to_owned();

        let other_src = src_dir.join("other.txt");
        std::fs::write(&other_src, b"not in this note").unwrap();
        let other_out = attach
            .call(
                DocAttachArgs {
                    path: other_src,
                    name: None,
                    doc: None,
                },
                cx.clone(),
            )
            .await
            .unwrap();
        let other_rel = other_out.structured.unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();

        let rtf_src = src_dir.join("brief.rtf");
        std::fs::write(&rtf_src, br"{\rtf1\ansi Quarterly report summary}").unwrap();
        let rtf_out = attach
            .call(
                DocAttachArgs {
                    path: rtf_src,
                    name: None,
                    doc: None,
                },
                cx.clone(),
            )
            .await
            .unwrap();
        let rtf_v = rtf_out.structured.unwrap();
        let rtf_rel = rtf_v["path"].as_str().unwrap().to_owned();
        let rtf_md = rtf_v["markdown"].as_str().unwrap().to_owned();

        let bin_src = src_dir.join("blob.bin");
        std::fs::write(&bin_src, [0x00, 0xFF, 0xFE, 0x01, 0x02]).unwrap();
        let bin_out = attach
            .call(
                DocAttachArgs {
                    path: bin_src,
                    name: None,
                    doc: None,
                },
                cx.clone(),
            )
            .await
            .unwrap();
        let bin_v = bin_out.structured.unwrap();
        let bin_rel = bin_v["path"].as_str().unwrap().to_owned();
        let bin_md = bin_v["markdown"].as_str().unwrap().to_owned();

        // Create a note referencing the image, extensionless file, RTF doc, and binary (NOT other_rel).
        let created = actor
            .ask(document::CreateNote {
                title: "Media Note".into(),
                markdown: format!(
                    "# Media Note\n\n{img_md}\n\n{bare_md}\n\n{rtf_md}\n\n{bin_md}\n"
                ),
                by: document::Principal::Agent {
                    session: cx.session.0,
                },
                home: document::Homing::Here,
            })
            .await
            .unwrap();
        let doc_id = created.id.to_string();

        // 1. Reading the image returns a picture in `files` and an image header.
        let r = reader
            .call_with_actor(
                DocReadAttachmentArgs {
                    doc: doc_id.clone(),
                    path: img_rel,
                    offset: None,
                    limit: None,
                    tail: None,
                    ranges: None,
                },
                cx.clone(),
                actor.clone(),
            )
            .await
            .unwrap();
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            r.files.len(),
            1,
            "image must be returned in ToolOutput::files"
        );
        assert!(r.files[0].is_file());
        assert!(r.content.contains("image/png"), "{}", r.content);

        // 2. Reading the extensionless text attachment succeeds and returns its contents.
        let r = reader
            .call_with_actor(
                DocReadAttachmentArgs {
                    doc: doc_id.clone(),
                    path: bare_rel,
                    offset: None,
                    limit: None,
                    tail: None,
                    ranges: None,
                },
                cx.clone(),
                actor.clone(),
            )
            .await
            .unwrap();
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("cargo test"), "{}", r.content);

        // 2b. Reading an RTF/Office document extracts its text via `tools::doc` / `tools::fs::text_of`.
        let r = reader
            .call_with_actor(
                DocReadAttachmentArgs {
                    doc: doc_id.clone(),
                    path: rtf_rel,
                    offset: None,
                    limit: None,
                    tail: None,
                    ranges: None,
                },
                cx.clone(),
                actor.clone(),
            )
            .await
            .unwrap();
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("Quarterly report summary"),
            "{}",
            r.content
        );

        // 2c. Reading an opaque binary returns metadata (kind="binary").
        let r = reader
            .call_with_actor(
                DocReadAttachmentArgs {
                    doc: doc_id.clone(),
                    path: bin_rel,
                    offset: None,
                    limit: None,
                    tail: None,
                    ranges: None,
                },
                cx.clone(),
                actor.clone(),
            )
            .await
            .unwrap();
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("binary"), "{}", r.content);
        let bv = r.structured.unwrap();
        assert_eq!(bv["kind"], "binary");
        assert_eq!(bv["bytes"], 5);

        // 3. Traversal paths are refused.
        for bad in [
            "../secret.txt",
            "attachments/../config.yaml",
            "attachments/sub/abc.png",
            "/etc/passwd",
            "artifacts/deadbeef12345678.png",
        ] {
            let r = reader
                .call_with_actor(
                    DocReadAttachmentArgs {
                        doc: doc_id.clone(),
                        path: bad.into(),
                        offset: None,
                        limit: None,
                        tail: None,
                        ranges: None,
                    },
                    cx.clone(),
                    actor.clone(),
                )
                .await
                .unwrap();
            assert!(r.is_error, "expected refusal for {bad}: {}", r.content);
        }

        // 4. Unreferenced attachment is refused for this doc.
        let r = reader
            .call_with_actor(
                DocReadAttachmentArgs {
                    doc: doc_id,
                    path: other_rel,
                    offset: None,
                    limit: None,
                    tail: None,
                    ranges: None,
                },
                cx,
                actor,
            )
            .await
            .unwrap();
        assert!(r.is_error, "expected unreferenced refusal: {}", r.content);
        assert!(r.content.contains("not referenced"), "{}", r.content);
    }

    #[tokio::test]
    async fn doc_read_attachment_converts_email_and_returns_doc_error_for_corrupt_docx() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        let actor = start_doc_actor(&data_dir).await;
        let attach = DocAttachTool {
            data_dir: data_dir.clone(),
        };
        let reader = DocReadAttachmentTool {
            data_dir: data_dir.clone(),
        };
        let cx = durable_cx(&data_dir);

        let eml_src = src_dir.join("memo.eml");
        std::fs::write(
            &eml_src,
            "From: Alice <alice@example.com>\r\n\
             To: Bob <bob@example.com>\r\n\
             Subject: Q4 Budget\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             Approve the Q4 infrastructure line item.\r\n",
        )
        .unwrap();
        let eml_v = attach
            .call(
                DocAttachArgs {
                    path: eml_src,
                    name: None,
                    doc: None,
                },
                cx.clone(),
            )
            .await
            .unwrap()
            .structured
            .unwrap();
        let eml_rel = eml_v["path"].as_str().unwrap().to_owned();
        let eml_md = eml_v["markdown"].as_str().unwrap().to_owned();

        let bad_docx_src = src_dir.join("broken.docx");
        std::fs::write(&bad_docx_src, b"not a zip archive").unwrap();
        let bad_v = attach
            .call(
                DocAttachArgs {
                    path: bad_docx_src,
                    name: None,
                    doc: None,
                },
                cx.clone(),
            )
            .await
            .unwrap()
            .structured
            .unwrap();
        let bad_rel = bad_v["path"].as_str().unwrap().to_owned();
        let bad_md = bad_v["markdown"].as_str().unwrap().to_owned();

        let created = actor
            .ask(document::CreateNote {
                title: "Doc Attach Test".into(),
                markdown: format!("# Doc Attach Test\n\n{eml_md}\n\n{bad_md}\n"),
                by: document::Principal::Agent {
                    session: cx.session.0,
                },
                home: document::Homing::Here,
            })
            .await
            .unwrap();
        let doc_id = created.id.to_string();

        // 1. .eml converts to Markdown with Subject and body.
        let r = reader
            .call_with_actor(
                DocReadAttachmentArgs {
                    doc: doc_id.clone(),
                    path: eml_rel,
                    offset: None,
                    limit: None,
                    tail: None,
                    ranges: None,
                },
                cx.clone(),
                actor.clone(),
            )
            .await
            .unwrap();
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("Q4 Budget"), "{}", r.content);
        assert!(
            r.content
                .contains("Approve the Q4 infrastructure line item."),
            "{}",
            r.content
        );

        // 2. Corrupt .docx returns a DocError error instead of binary metadata or raw bytes.
        let r = reader
            .call_with_actor(
                DocReadAttachmentArgs {
                    doc: doc_id,
                    path: bad_rel,
                    offset: None,
                    limit: None,
                    tail: None,
                    ranges: None,
                },
                cx,
                actor,
            )
            .await
            .unwrap();
        assert!(
            r.is_error,
            "corrupt .docx must return DocError, not binary metadata: {}",
            r.content
        );
        assert!(
            !r.content.contains("not readable as image or text"),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn artifact_read_converts_email_and_returns_doc_error_for_corrupt_docx() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        let rt = runtime::Runtime::new(figment::Figment::new(), data_dir.clone());
        let state = Arc::new(crate::State::open(&data_dir, rt, vec![]).await.unwrap());
        let stores = Arc::new(Stores::new(state.clone()));
        let read_tool = ReadTool { stores };
        let cx = durable_cx(&data_dir);

        // 1. Show an .eml artifact and read it via artifact_read.
        let eml_src = src_dir.join("dispatch.eml");
        std::fs::write(
            &eml_src,
            "From: Alice <alice@example.com>\r\n\
             To: Bob <bob@example.com>\r\n\
             Subject: Release Notes\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             Everything is green for v2.\r\n",
        )
        .unwrap();
        let shown_eml = state
            .show(
                cx.session,
                "call-eml".into(),
                ShowArgs {
                    path: Some(eml_src),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(shown_eml.artifact.kind, Kind::File);
        assert_eq!(shown_eml.artifact.mime, "message/rfc822");

        let out = read_tool
            .call(
                ReadArgs {
                    artifact: "call-eml".into(),
                    ..ReadArgs::default()
                },
                cx.clone(),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("Release Notes"), "{}", out.content);
        assert!(
            out.content.contains("Everything is green for v2."),
            "{}",
            out.content
        );

        // 2. Show a corrupt .docx and verify artifact_read returns DocError, not binary metadata.
        let bad_docx = src_dir.join("corrupt.docx");
        std::fs::write(&bad_docx, b"\x00\xff\xfe not a valid docx").unwrap();
        state
            .show(
                cx.session,
                "call-bad-docx".into(),
                ShowArgs {
                    path: Some(bad_docx),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        let out = read_tool
            .call(
                ReadArgs {
                    artifact: "call-bad-docx".into(),
                    ..ReadArgs::default()
                },
                cx.clone(),
            )
            .await
            .unwrap();
        assert!(
            out.is_error,
            "corrupt .docx must return DocError error, not binary metadata: {}",
            out.content
        );
        assert!(
            !out.content.contains("not readable as text"),
            "{}",
            out.content
        );

        // 3. Oversized document blob (> tools::doc::MAX_BYTES) is refused via metadata before reading.
        let big_docx = src_dir.join("huge.docx");
        std::fs::write(&big_docx, b"placeholder").unwrap();
        let shown_big = state
            .show(
                cx.session,
                "call-big-docx".into(),
                ShowArgs {
                    path: Some(big_docx),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&shown_big.artifact.path)
            .unwrap()
            .set_len(tools::doc::MAX_BYTES as u64 + 1)
            .unwrap();
        let out = read_tool
            .call(
                ReadArgs {
                    artifact: "call-big-docx".into(),
                    ..ReadArgs::default()
                },
                cx,
            )
            .await
            .unwrap();
        assert!(out.is_error, "oversized .docx must error: {}", out.content);
        assert!(
            out.content.contains("exceeds the 32 MB") && out.content.contains("conversion cap"),
            "{}",
            out.content
        );
    }
}
