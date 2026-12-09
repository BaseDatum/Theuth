//! 137 §9: the three direct tools of an endless session — `zoom`, `recall`,
//! `date`. Specs are added to the turn's sorted list only when the turn runs
//! the endless frame; the handlers call the `Endless` service and return
//! ordinary tool results (capped and paged like any other by `finish_batch`).

use runtime::SessionId;
use serde::Deserialize;
use tools::{Risk, ToolOutput, ToolSpec};

use crate::endless::{Endless, ViewLine};

pub const ZOOM: &str = "zoom";
pub const RECALL: &str = "recall";
pub const DATE: &str = "date";
/// 201 §9 (P6a): the state ledger's tool; listed only while the
/// generation in force has a ledger (the turn loop filters it).
pub const LEDGER: &str = "ledger";

/// Whether `name` is one of the endless tools.
pub fn is_local(name: &str) -> bool {
    matches!(name, ZOOM | RECALL | DATE | LEDGER)
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ZoomArgs {
    /// First message of the line (`id` in `id+n`).
    id: u64,
    /// Messages the line covers (`n` in `id+n`); a power of two.
    n: u64,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct RecallArgs {
    /// Words to search for.
    query: String,
    /// Lines to return (default 8).
    #[serde(default)]
    limit: Option<u8>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct DateArgs {
    /// The message id.
    id: u64,
}

/// The three specs (unsorted; the caller sorts the whole list).
pub fn specs() -> Vec<ToolSpec> {
    let spec = |name: &str, description: &str, schema: serde_json::Value| ToolSpec {
        name: name.into(),
        description: description.into(),
        schema,
        risk: Risk::ReadOnly,
        direct: true,
        returns: "str".to_owned(),
    };
    vec![
        spec(
            ZOOM,
            "Open the line id+n of the view into the two lines of n/2 under it; n = 1 gives the message whole.",
            serde_json::to_value(schemars::schema_for!(ZoomArgs)).unwrap_or_default(),
        ),
        spec(
            RECALL,
            "Search the one-line summaries of every past message for words; returns id+1 lines you can zoom. Use it when the view only hints at something, or for an exact error, path, number or name.",
            serde_json::to_value(schemars::schema_for!(RecallArgs)).unwrap_or_default(),
        ),
        spec(
            DATE,
            "The date and time of message id.",
            serde_json::to_value(schemars::schema_for!(DateArgs)).unwrap_or_default(),
        ),
        spec(
            LEDGER,
            "Record goals, decisions and constraints in the user's own words when they are stated or change; close or replace them when they no longer hold; accept or drop the suggested ones (by their id; drop with id \"all\" drops every suggestion). Pin an owner correction that must hold all session (op add with pinned=true, or op pin / unpin on an existing id): pinned entries are listed first and never evicted from the snapshot.",
            serde_json::to_value(schemars::schema_for!(crate::endless::ledger::Op))
                .unwrap_or_default(),
        ),
    ]
}

/// Run one endless tool call. `name` is one of [`is_local`]'s. `zoom_root`
/// is the session tree's own `zoom` directory (`<data dir>/zoom` durable,
/// `<scratch>/zoom` private; R3-1): an artefact's binary is written there
/// for the caller to read and then [`discard`] at once.
pub async fn run(
    endless: &Endless,
    session: SessionId,
    name: &str,
    args: &serde_json::Value,
    zoom_root: &std::path::Path,
) -> ToolOutput {
    match name {
        ZOOM => match serde_json::from_value::<ZoomArgs>(args.clone()) {
            Ok(a)
                if a.n == 1
                    && let Some(art) = endless.artefact(session, a.id).await =>
            {
                artefact_output(zoom_root, session, a.id, art).await
            }
            Ok(a) => match endless.zoom(session, a.id, a.n).await {
                Ok(lines) => ToolOutput::ok(render(&lines)),
                Err(e) => ToolOutput::err(e),
            },
            Err(e) => ToolOutput::err(format!("zoom: bad arguments: {e}")),
        },
        RECALL => match serde_json::from_value::<RecallArgs>(args.clone()) {
            Ok(a) => {
                let limit = a.limit.unwrap_or(8).max(1);
                match endless.recall(session, a.query.trim(), limit).await {
                    Ok(lines) if lines.is_empty() => ToolOutput::ok("No lines match.".to_owned()),
                    Ok(lines) => ToolOutput::ok(render(&lines)),
                    Err(e) => ToolOutput::err(e),
                }
            }
            Err(e) => ToolOutput::err(format!("recall: bad arguments: {e}")),
        },
        DATE => match serde_json::from_value::<DateArgs>(args.clone()) {
            Ok(a) => match endless.date(session, a.id).await {
                Ok(Some(at)) => ToolOutput::ok(
                    at.with_timezone(&chrono::Local)
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
                ),
                Ok(None) => ToolOutput::ok(format!("No message {}.", a.id)),
                Err(e) => ToolOutput::err(e),
            },
            Err(e) => ToolOutput::err(format!("date: bad arguments: {e}")),
        },
        LEDGER => match serde_json::from_value::<crate::endless::ledger::Op>(args.clone()) {
            Ok(op) => match endless.ledger_op(session, &op).await {
                Ok(note) => ToolOutput::ok(note),
                Err(e) => ToolOutput::err(e),
            },
            Err(e) => ToolOutput::err(format!("ledger: bad arguments: {e}")),
        },
        other => ToolOutput::err(format!("{other} is not a fractal context tool")),
    }
}

/// 201 §8 (P4): `zoom(id, 1)` on an artefact unit: the line, and the binary
/// written to a scratch file the loop attaches as a tool image (`files`, as
/// every picture-returning tool does). A binary no longer stored, or one
/// that cannot be written, leaves the line with a note saying so.
async fn artefact_output(
    zoom_root: &std::path::Path,
    session: SessionId,
    id: u64,
    art: Result<(String, genai::chat::Binary), String>,
) -> ToolOutput {
    let (line, b) = match art {
        Ok(x) => x,
        Err(line) => {
            return ToolOutput::ok(format!(
                "{id}+1|{line}\n(the file itself is no longer stored)"
            ));
        }
    };
    match write_binary(zoom_root, session, id, &b).await {
        Ok(path) => ToolOutput {
            files: vec![path],
            ..ToolOutput::ok(format!("{id}+1|{line}\n(attached below)"))
        },
        Err(e) => ToolOutput::ok(format!(
            "{id}+1|{line}\n(the file could not be attached: {e})"
        )),
    }
}

/// R3-1: the decoded bytes of `b` in `<zoom_root>/<session>/<id>-<rand>-<name>`,
/// directories 0700, the file created new with mode 0600. The caller reads
/// it into a message part and then [`discard`]s it.
async fn write_binary(
    zoom_root: &std::path::Path,
    session: SessionId,
    id: u64,
    b: &genai::chat::Binary,
) -> Result<std::path::PathBuf, String> {
    use base64::Engine as _;
    let genai::chat::BinarySource::Base64(data) = &b.source else {
        return Err("the stored part is a URL, not bytes".to_owned());
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|e| e.to_string())?;
    let name = b
        .name
        .as_deref()
        .and_then(|n| std::path::Path::new(n).file_name())
        .and_then(|n| n.to_str())
        .map_or_else(|| "file".to_owned(), str::to_owned);
    let dir = zoom_root.join(session.to_string());
    let path = dir.join(format!(
        "{id}-{}-{name}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let p = path.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        use std::io::Write as _;
        platform::files::private_dir(&dir)?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(&p)?.write_all(&bytes)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    Ok(path)
}

/// R3-1: remove the scratch files a `zoom` result carried, once they have
/// been read into message parts (or copied by the sandbox). Other tools'
/// files are theirs and are left alone.
pub async fn discard(name: &str, files: &[std::path::PathBuf]) {
    if name != ZOOM {
        return;
    }
    for f in files {
        if let Err(e) = tokio::fs::remove_file(f).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %f.display(), "zoom scratch: {e}");
        }
    }
}

/// R3-1: the session's zoom directory, removed when the session is deleted.
pub fn forget(zoom_root: &std::path::Path, session: SessionId) {
    let _ = std::fs::remove_dir_all(zoom_root.join(session.to_string()));
}

/// `id+n|text` per line, newlines of a whole unit (`n == 1`) kept.
pub fn render(lines: &[ViewLine]) -> String {
    lines
        .iter()
        .map(|l| format!("{}+{}|{}", l.id, l.n, l.text))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_are_the_endless_tools_with_verbatim_descriptions() {
        let s = specs();
        let names: Vec<&str> = s.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, [ZOOM, RECALL, DATE, LEDGER]);
        assert!(s[3].schema["properties"]["op"].is_object());
        assert!(s.iter().all(|t| t.direct && t.risk == Risk::ReadOnly));
        assert!(
            s[0].description
                .starts_with("Open the line id+n of the view")
        );
        assert!(
            s[1].description
                .starts_with("Search the one-line summaries")
        );
        assert_eq!(s[2].description, "The date and time of message id.");
        assert!(s[0].schema["properties"]["id"].is_object());
        assert!(s[1].schema["properties"]["limit"].is_object());
    }

    /// Fix B: the `ledger` tool advertises pinning (`pinned`, `pin`, `unpin`).
    #[test]
    fn ledger_spec_advertises_pinning_and_drop_all() {
        let s = specs();
        let ledger = &s[3];
        assert_eq!(ledger.name, LEDGER);
        assert!(
            ledger.description.contains("pinned=true"),
            "{}",
            ledger.description
        );
        assert!(
            ledger.description.contains("never evicted"),
            "{}",
            ledger.description
        );
        assert!(
            ledger.schema["properties"]["pinned"].is_object(),
            "{}",
            ledger.schema
        );
        let op_doc = ledger.schema["properties"]["op"]["description"]
            .as_str()
            .unwrap_or("");
        assert!(
            op_doc.contains("pin | unpin") && op_doc.contains("id \"all\""),
            "{op_doc}"
        );
        assert!(!ledger.schema["required"].to_string().contains("pinned"));
    }

    #[test]
    fn render_keeps_unit_newlines() {
        let lines = vec![ViewLine {
            id: 4,
            n: 1,
            level: 0,
            text: "user: a\nb".into(),
            built: true,
            at: None,
            mechanical: false,
        }];
        assert_eq!(render(&lines), "4+1|user: a\nb");
        assert!(is_local(ZOOM) && is_local(RECALL) && is_local(DATE) && !is_local("todo"));
    }
}
