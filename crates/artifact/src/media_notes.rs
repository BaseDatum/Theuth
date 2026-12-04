//! Per-card W3C Web Annotation notes store, runtime tools (`media_notes`,
//! `media_notes_add`), and live update wire event (`media:notes`) for
//! Annotorious & timeline annotations (media-kit contract §3).
//!
//! Notes are stored as a sidecar `<artifact>.notes.json` beside the artifact
//! blob inside `<data_dir>/artifacts/`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::Artifact;
use crate::store::Stores;

/// Maximum number of notes stored per artifact card.
pub const MAX_NOTES_PER_CARD: usize = 500;
/// Maximum serialized byte length of a `.notes.json` sidecar (2 MiB).
pub const MAX_NOTES_BYTES: usize = 2 * 1024 * 1024;

/// Who authored a [`MediaNote`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum MediaNoteAuthor {
    /// Drawn/typed by the user in the UI.
    User,
    /// Placed by an agent via `media_notes_add`.
    Agent,
}

/// W3C Web Annotation target carrying a `FragmentSelector` or `SvgSelector`
/// in normalized `0..1` coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaNoteTarget {
    /// W3C `FragmentSelector` or `SvgSelector` object (normalized `0..1`).
    #[cfg_attr(feature = "ts", ts(type = "unknown"))]
    pub selector: serde_json::Value,
    /// Optional normalized `0..1` geometry metadata (e.g. `{x, y, w, h}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "unknown"))]
    pub normalized: Option<serde_json::Value>,
    /// Optional W3C target source URI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Annotation body: human comment text and optional tags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaNoteBody {
    /// Annotation comment text.
    pub text: String,
    /// Optional categorization tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

/// One W3C Web Annotation note stored on a media card (media-kit contract §3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaNote {
    /// Stable note identifier.
    pub id: String,
    /// Artifact card id (`call_id` or content `id`).
    pub card: String,
    /// Optional playback timestamp in milliseconds (for video/audio notes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_ms: Option<u64>,
    /// Target selector (`FragmentSelector` or `SvgSelector`, normalized `0..1`).
    pub target: MediaNoteTarget,
    /// Annotation comment and optional tags.
    pub body: MediaNoteBody,
    /// `"user"` or `"agent"`.
    pub author: MediaNoteAuthor,
    /// RFC-3339 creation timestamp.
    pub created: String,
}

/// Input shape for adding new annotations via `media_notes_add` (omitted
/// `id`, `author`, and `created` fields are populated automatically).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct NewMediaNote {
    /// Optional note id; generated (UUID v7) when omitted.
    #[serde(default)]
    pub id: Option<String>,
    /// Optional playback timestamp in milliseconds (video/audio frame or timeline pin).
    #[serde(default)]
    pub t_ms: Option<u64>,
    /// W3C `FragmentSelector` or `SvgSelector` target in normalized `0..1` coordinates.
    pub target: MediaNoteTarget,
    /// Comment text and optional tags.
    pub body: MediaNoteBody,
    /// Optional author override (defaults to `"agent"` for tool calls, `"user"` for UI calls).
    #[serde(default)]
    pub author: Option<MediaNoteAuthor>,
    /// Optional RFC-3339 timestamp (defaults to current UTC time).
    #[serde(default)]
    pub created: Option<String>,
}

/// Wire event emitted when a card's notes are updated so live UI cards render
/// new agent-authored pins immediately.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct MediaNotesUpdated {
    /// Owning session of the artifact card.
    pub session: SessionId,
    /// Artifact card id (`call_id`).
    pub card: String,
    /// Full updated note list for the card.
    pub notes: Vec<MediaNote>,
}

impl wire::WireEvent for MediaNotesUpdated {
    const TOPIC: &'static str = "media:notes";
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Sidecar path `<artifact>.notes.json` for an artifact blob path.
pub fn sidecar_path(artifact_path: &Path) -> PathBuf {
    let mut s = artifact_path.as_os_str().to_os_string();
    s.push(".notes.json");
    PathBuf::from(s)
}

/// Sidecar path `<artifact>.provenance.json` written beside `<artifact>.notes.json`
/// by Lane D (preserved by `State::sweep` because its stem is `<id>`).
pub fn provenance_sidecar_path(artifact_path: &Path) -> PathBuf {
    let mut s = artifact_path.as_os_str().to_os_string();
    s.push(".provenance.json");
    PathBuf::from(s)
}

/// Read `<artifact>.provenance.json` if present and valid JSON; returns `None` otherwise.
pub async fn read_provenance(artifact_path: &Path) -> Option<serde_json::Value> {
    let path = provenance_sidecar_path(artifact_path);
    let bytes = tokio::fs::read(&path).await.ok()?;
    if bytes.is_empty() {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Read all persisted notes from `<artifact>.notes.json`. Returns an empty list
/// when the sidecar does not exist yet.
pub async fn read_notes(artifact_path: &Path) -> Result<Vec<MediaNote>, String> {
    let path = sidecar_path(artifact_path);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            if bytes.is_empty() {
                return Ok(Vec::new());
            }
            serde_json::from_slice(&bytes)
                .map_err(|e| format!("corrupt media notes at {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// Atomically write the full note list to `<artifact>.notes.json`.
pub async fn write_notes(artifact_path: &Path, notes: &[MediaNote]) -> Result<(), String> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if notes.len() > MAX_NOTES_PER_CARD {
        return Err(format!(
            "too many notes ({} > limit {MAX_NOTES_PER_CARD})",
            notes.len()
        ));
    }
    let bytes = serde_json::to_vec_pretty(notes).map_err(|e| format!("encode notes: {e}"))?;
    if bytes.len() > MAX_NOTES_BYTES {
        return Err(format!(
            "notes payload ({} bytes) exceeds limit ({MAX_NOTES_BYTES} bytes)",
            bytes.len()
        ));
    }
    let path = sidecar_path(artifact_path);
    let part = PathBuf::from(format!(
        "{}.{}.{}.part",
        path.display(),
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    tokio::fs::write(&part, &bytes)
        .await
        .map_err(|e| format!("write {}: {e}", part.display()))?;
    if let Err(e) = tokio::fs::rename(&part, &path).await {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(format!("rename {}: {e}", path.display()));
    }
    Ok(())
}

/// Materialize [`NewMediaNote`] inputs into full [`MediaNote`] entries and append
/// (or update by id) them in `<artifact>.notes.json`. Returns `(added_or_updated, all_notes)`.
pub async fn append_notes(
    artifact_path: &Path,
    card: &str,
    new_notes: Vec<NewMediaNote>,
    default_author: MediaNoteAuthor,
) -> Result<(Vec<MediaNote>, Vec<MediaNote>), String> {
    let mut existing = read_notes(artifact_path).await?;
    let now = chrono::Utc::now().to_rfc3339();
    let mut added = Vec::with_capacity(new_notes.len());
    for item in new_notes {
        let id = item
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("note-{}", uuid::Uuid::now_v7()));
        let note = MediaNote {
            id,
            card: card.to_owned(),
            t_ms: item.t_ms,
            target: item.target,
            body: item.body,
            author: item.author.unwrap_or(default_author),
            created: item
                .created
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| now.clone()),
        };
        if let Some(slot) = existing.iter_mut().find(|n| n.id == note.id) {
            *slot = note.clone();
        } else {
            existing.push(note.clone());
        }
        added.push(note);
    }
    write_notes(artifact_path, &existing).await?;
    Ok((added, existing))
}

/// Resolve an artifact card by `call_id` or content `id` across the session's visible stores.
pub async fn resolve_card(
    stores: &Stores,
    session: Option<SessionId>,
    card: &str,
) -> Result<Artifact, String> {
    let card = card.trim();
    if card.is_empty() {
        return Err("card id must not be empty".into());
    }
    let candidates = match session {
        Some(s) => stores.visible(Some(s))?,
        None => stores.all(),
    };
    let mut first_err = None;
    for state in candidates {
        match state.record_by_card(card).await {
            Ok(a) => return Ok(a),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    Err(first_err.unwrap_or_else(|| format!("{card}: no such artifact")))
}

/// Format a card's persisted notes as an inline XML-fenced JSON block for
/// `[media feedback <card> · N notes]` chat messages (media-kit contract §3).
pub fn format_notes_inline(card: &str, notes: &[MediaNote]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let json = serde_json::to_string_pretty(notes).unwrap_or_else(|_| "[]".to_owned());
    format!(
        "<media_notes card=\"{card}\" count=\"{}\">\n{json}\n</media_notes>",
        notes.len()
    )
}

/// Arguments of `media_notes(card)`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MediaNotesArgs {
    /// Artifact card id (`call_id` or artifact `id`) of the shown media card.
    pub card: String,
}

/// `media_notes(card)`: read persisted W3C Web Annotation notes from `<artifact>.notes.json`.
pub struct MediaNotesTool {
    /// Artifact stores used to locate the card's blob path.
    pub stores: Arc<Stores>,
}

#[async_trait::async_trait]
impl Tool for MediaNotesTool {
    const NAME: &'static str = "media_notes";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = MediaNotesArgs;

    fn description(&self) -> String {
        "Read W3C Web Annotation notes (Annotorious regions and timeline comments) saved on a \
         shown video, audio, or image card (`card` = artifact call_id or id). Returns \
         {card, count, notes}."
            .into()
    }

    async fn call(&self, args: MediaNotesArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let session = if cx.resources.is_private() {
            Some(cx.session)
        } else {
            None
        };
        let art = match resolve_card(&self.stores, session, &args.card).await {
            Ok(a) => a,
            Err(e) => return Ok(ToolOutput::err(format!("media_notes: {e}"))),
        };
        let notes = match read_notes(&art.path).await {
            Ok(n) => n,
            Err(e) => return Ok(ToolOutput::err(format!("media_notes: {e}"))),
        };
        let count = notes.len();
        let text = if count == 0 {
            format!("no media notes on {} ({})", art.name, art.call_id)
        } else {
            format!(
                "{count} note{} on {} ({})\n{}",
                if count == 1 { "" } else { "s" },
                art.name,
                art.call_id,
                serde_json::to_string_pretty(&notes).unwrap_or_default()
            )
        };
        Ok(ToolOutput {
            structured: Some(serde_json::json!({
                "card": art.call_id,
                "count": count,
                "notes": notes,
            })),
            ..ToolOutput::ok(text)
        })
    }
}

/// Arguments of `media_notes_add(card, notes)`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MediaNotesAddArgs {
    /// Artifact card id (`call_id` or artifact `id`) of the shown media card.
    pub card: String,
    /// W3C Web Annotation notes to add (stored as agent-authored pins).
    pub notes: Vec<NewMediaNote>,
}

/// `media_notes_add(card, notes)`: add agent-authored W3C Web Annotation pins to a media card.
pub struct MediaNotesAddTool {
    /// Artifact stores used to locate the card's blob path.
    pub stores: Arc<Stores>,
    /// Runtime used to broadcast [`MediaNotesUpdated`] to live UI clients.
    pub rt: Runtime,
}

#[async_trait::async_trait]
impl Tool for MediaNotesAddTool {
    const NAME: &'static str = "media_notes_add";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = MediaNotesAddArgs;

    fn description(&self) -> String {
        "Add one or more agent-authored W3C Web Annotation pins (`notes`: [{t_ms?, target: \
         {selector, normalized?}, body: {text, tags?}}]) to a shown video, audio, or image card \
         (`card` = artifact call_id or id). Persisted to `<artifact>.notes.json` and broadcast \
         to live UI cards. Returns {card, added, total, notes}."
            .into()
    }

    async fn call(&self, args: MediaNotesAddArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if args.notes.is_empty() {
            return Ok(ToolOutput::err("media_notes_add: notes must not be empty"));
        }
        let session = if cx.resources.is_private() {
            Some(cx.session)
        } else {
            None
        };
        let art = match resolve_card(&self.stores, session, &args.card).await {
            Ok(a) => a,
            Err(e) => return Ok(ToolOutput::err(format!("media_notes_add: {e}"))),
        };
        let (added, all) = match append_notes(
            &art.path,
            &art.call_id,
            args.notes,
            MediaNoteAuthor::Agent,
        )
        .await
        {
            Ok(res) => res,
            Err(e) => return Ok(ToolOutput::err(format!("media_notes_add: {e}"))),
        };
        self.rt
            .publish(MediaNotesUpdated {
                session: art.session,
                card: art.call_id.clone(),
                notes: all.clone(),
            })
            .await;
        let text = format!(
            "added {} agent note{} to {} ({}; total {})",
            added.len(),
            if added.len() == 1 { "" } else { "s" },
            art.name,
            art.call_id,
            all.len()
        );
        Ok(ToolOutput {
            structured: Some(serde_json::json!({
                "card": art.call_id,
                "added": added.len(),
                "total": all.len(),
                "notes": all,
            })),
            ..ToolOutput::ok(text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notes_store_round_trips_and_updates_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let artifact = dir.path().join("deadbeef12345678.png");
        std::fs::write(&artifact, b"\x89PNG\r\n\x1a\n").unwrap();

        // Empty when sidecar does not exist.
        assert!(read_notes(&artifact).await.unwrap().is_empty());

        let (added, all) = append_notes(
            &artifact,
            "toolu_card1",
            vec![NewMediaNote {
                id: Some("n1".into()),
                t_ms: Some(1_250),
                target: MediaNoteTarget {
                    selector: serde_json::json!({
                        "type": "FragmentSelector",
                        "conformsTo": "http://www.w3.org/TR/media-frags/",
                        "value": "xywh=percent:10,20,30,40"
                    }),
                    normalized: Some(serde_json::json!({"x": 0.1, "y": 0.2, "w": 0.3, "h": 0.4})),
                    source: None,
                },
                body: MediaNoteBody {
                    text: "Fix shadow clipping here".into(),
                    tags: Some(vec!["lighting".into()]),
                },
                author: None,
                created: None,
            }],
            MediaNoteAuthor::User,
        )
        .await
        .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].author, MediaNoteAuthor::User);
        assert_eq!(all[0].card, "toolu_card1");
        assert!(sidecar_path(&artifact).is_file());

        // Append an agent-authored pin and verify persistence.
        let (added2, all2) = append_notes(
            &artifact,
            "toolu_card1",
            vec![NewMediaNote {
                id: None,
                t_ms: None,
                target: MediaNoteTarget {
                    selector: serde_json::json!({
                        "type": "SvgSelector",
                        "value": "<svg><rect x=\"0.5\" y=\"0.5\" width=\"0.2\" height=\"0.2\"/></svg>"
                    }),
                    normalized: None,
                    source: None,
                },
                body: MediaNoteBody {
                    text: "Adjusted exposure in v2".into(),
                    tags: None,
                },
                author: None,
                created: None,
            }],
            MediaNoteAuthor::Agent,
        )
        .await
        .unwrap();
        assert_eq!(added2.len(), 1);
        assert_eq!(all2.len(), 2);
        assert_eq!(all2[1].author, MediaNoteAuthor::Agent);

        // Updating an existing id replaces it in place.
        let (_, all3) = append_notes(
            &artifact,
            "toolu_card1",
            vec![NewMediaNote {
                id: Some("n1".into()),
                t_ms: Some(1_500),
                target: all2[0].target.clone(),
                body: MediaNoteBody {
                    text: "Updated comment".into(),
                    tags: None,
                },
                author: Some(MediaNoteAuthor::User),
                created: Some(all2[0].created.clone()),
            }],
            MediaNoteAuthor::User,
        )
        .await
        .unwrap();
        assert_eq!(all3.len(), 2);
        assert_eq!(all3[0].body.text, "Updated comment");
        assert_eq!(all3[0].t_ms, Some(1_500));

        // Fresh read from disk matches.
        let reread = read_notes(&artifact).await.unwrap();
        assert_eq!(reread, all3);

        // Inline feedback formatter produces valid <media_notes> block.
        let inline = format_notes_inline("toolu_card1", &reread);
        assert!(inline.contains("<media_notes card=\"toolu_card1\" count=\"2\">"));
        assert!(inline.contains("Updated comment"));
    }
}
