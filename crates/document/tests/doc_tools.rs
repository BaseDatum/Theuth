//! Integration tests for the note-agent `doc_*` tools, per-session `doc_undo`,
//! snapshot lifecycle (`doc_snapshots`, `doc_snapshot_read`, `doc_snapshot_create`, `doc_restore`),
//! `doc_list`, and auto-safety `before-agent-edit` snapshots.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use document::actor::DocumentActor;
use document::tools::{
    CreateTool, DeleteTool, Docs, InsertTool, ListTool, PROMPT, ReadTool, ReplaceTool, RestoreTool,
    SnapshotCreateTool, SnapshotReadTool, SnapshotsTool, UndoTool,
};
use document::{
    ApplyUpdate, BlockEdit, DocEvent, DocId, DocumentsConfig, Edit, ImportMarkdown, ImportMode,
    MetaOf, Principal, Restore, Subscribe, Tick, UndoSessionEdit, helper, store,
};
use kameo::actor::{ActorRef, Spawn};
use tokio::sync::watch;
use tools::{Tool, ToolCx};
use yrs::{Doc, Text, Transact};

struct MainMemory(runtime::Runtime);

#[async_trait::async_trait]
impl document::memory::Router for MainMemory {
    async fn root_for(&self, _: runtime::SessionId) -> anyhow::Result<std::path::PathBuf> {
        Ok(self.0.data_dir.clone())
    }

    async fn sync_root(&self, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn runtime(&self) -> runtime::Runtime {
        self.0.clone()
    }
}

async fn start_actor(data_dir: &Path, cfg: DocumentsConfig) -> ActorRef<DocumentActor> {
    let rt = runtime::Runtime::new(figment::Figment::new(), data_dir.to_path_buf());
    document::memory::install(std::sync::Arc::new(MainMemory(rt.clone())));
    let store = store::Store::open(data_dir).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let h = helper::Helper::new(tx, rt.shutdown.clone());
    let cfg = DocumentsConfig {
        export_debounce_ms: 100,
        ..cfg
    };
    let actor = DocumentActor::spawn(DocumentActor::new(store, h, cfg, rt));
    let a = actor.clone();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if a.tell(ev).await.is_err() {
                break;
            }
        }
    });
    let a = actor.clone();
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_millis(50));
        loop {
            t.tick().await;
            if a.tell(Tick).await.is_err() {
                break;
            }
        }
    });
    actor
}

fn cx_for(session: uuid::Uuid) -> ToolCx {
    ToolCx {
        session: runtime::SessionId(session),
        call_id: String::new(),
        quiet: false,
        resources: std::sync::Arc::new(tools::SessionResources {
            root: std::env::temp_dir(),
            retention: tools::Retention::Durable,
            generation: 1,
        }),
        cancel: tools::CancellationToken::new(),
        promote_after: None,
    }
}

async fn read_block_ids(docs: &Docs, doc: &str, session: uuid::Uuid) -> Vec<String> {
    let out = ReadTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let blocks = out.structured.unwrap()["blocks"]
        .as_array()
        .unwrap()
        .clone();
    blocks
        .iter()
        .filter(|b| b["type"].as_str() != Some("frontmatter"))
        .map(|b| b["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn read_markdown(docs: &Docs, doc: &str, session: uuid::Uuid) -> String {
    let out = ReadTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc, "format": "markdown" }))
                .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    out.structured.unwrap()["text"].as_str().unwrap().to_owned()
}

#[test]
fn prompt_stays_compact_and_documents_new_tools() {
    let words = PROMPT.split_whitespace().count();
    assert!(
        words <= 175,
        "Documents PROMPT should stay <= ~170 words, got {words} words:\n{PROMPT}"
    );
    for needle in [
        "doc_list()",
        "doc_attach()",
        "doc_read_attachment()",
        "doc_snapshots()",
        "doc_restore()",
        "doc_undo()",
        "doc_replace",
        "theuth://notes/<id>",
        "`notes` skill",
        "doc-member:",
    ] {
        assert!(
            PROMPT.contains(needle),
            "PROMPT missing expected guidance `{needle}`:\n{PROMPT}"
        );
    }
}

#[tokio::test]
async fn doc_list_filters_kind_project_query_limit_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let data_dir = dir.path().join("data");
    let actor = start_actor(&data_dir, DocumentsConfig::default()).await;
    let docs = Docs::new(actor.clone(), data_dir.clone());
    let session = uuid::Uuid::new_v4();

    // Create two notes and one board with distinct projects and timestamps.
    let n1 = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Alpha Plan",
                "markdown": "# Alpha Plan\n\nfirst\n",
                "project": "apollo"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!n1.is_error, "{}", n1.content);
    let n1_id = n1.structured.unwrap()["doc"].as_str().unwrap().to_owned();

    tokio::time::sleep(Duration::from_millis(15)).await;
    let b1 = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Architecture Map",
                "markdown": "# Architecture Map\n\noverview\n",
                "kind": "board",
                "root": repo_dir.to_str().unwrap(),
                "project": "apollo"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!b1.is_error, "{}", b1.content);
    let b1_id = b1.structured.unwrap()["doc"].as_str().unwrap().to_owned();

    tokio::time::sleep(Duration::from_millis(15)).await;
    let n2 = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Beta Retro",
                "markdown": "# Beta Retro\n\nsecond\n",
                "project": "gemini"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!n2.is_error, "{}", n2.content);
    let n2_id = n2.structured.unwrap()["doc"].as_str().unwrap().to_owned();

    // No query required: returns all notes + boards, newest first.
    let all = ListTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({})).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!all.is_error, "{}", all.content);
    let items = all.structured.unwrap();
    let arr = items.as_array().unwrap();
    assert_eq!(arr.len(), 3, "{items}");
    assert_eq!(arr[0]["doc"], n2_id);
    assert_eq!(arr[0]["title"], "Beta Retro");
    assert_eq!(arr[0]["kind"], "note");
    assert_eq!(arr[0]["project"], "gemini");
    assert!(arr[0]["updated"].as_str().unwrap().ends_with('Z'));
    assert_eq!(arr[1]["doc"], b1_id);
    assert_eq!(arr[1]["kind"], "board");
    assert_eq!(arr[2]["doc"], n1_id);

    // Filter by kind="note".
    let notes_only = ListTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "kind": "note" })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = notes_only.structured.unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert!(arr.iter().all(|x| x["kind"] == "note"));

    // Filter by kind="board".
    let boards_only = ListTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "kind": "board" })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = boards_only.structured.unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["doc"], b1_id);

    // Filter by project="apollo".
    let apollo = ListTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "project": "apollo" })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = apollo.structured.unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["doc"], b1_id);
    assert_eq!(arr[1]["doc"], n1_id);

    // Filter by query (case-insensitive title match).
    let matched = ListTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "query": "alpha" })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = matched.structured.unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["doc"], n1_id);

    // Limit caps output.
    let limited = ListTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "limit": 1 })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = limited.structured.unwrap();
    assert_eq!(arr.as_array().unwrap().len(), 1);
    assert_eq!(arr[0]["doc"], n2_id);

    // Invalid kind refused cleanly.
    let bad = ListTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "kind": "bogus" })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(bad.is_error);
}

#[tokio::test]
async fn doc_snapshots_create_read_and_restore_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let actor = start_actor(&data_dir, DocumentsConfig::default()).await;
    let docs = Docs::new(actor, data_dir);
    let session = uuid::Uuid::new_v4();

    let created = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "History Note",
                "markdown": "# History Note\n\noriginal paragraph\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let doc_id = created.structured.unwrap()["doc"]
        .as_str()
        .unwrap()
        .to_owned();

    // Create a labelled snapshot.
    let snap = SnapshotCreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "label": "v1-baseline"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!snap.is_error, "{}", snap.content);
    let snap_name = snap.structured.unwrap()["name"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(snap_name.ends_with("-v1-baseline"), "{snap_name}");

    // Modify the document.
    let ins = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "markdown": "edited addition\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!ins.is_error, "{}", ins.content);
    assert!(
        read_markdown(&docs, &doc_id, session)
            .await
            .contains("edited addition")
    );

    // List snapshots -> includes v1-baseline with {name, label, created, bytes}.
    let list = SnapshotsTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!list.is_error, "{}", list.content);
    let snaps = list.structured.unwrap();
    let arr = snaps.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], snap_name);
    assert_eq!(arr[0]["label"], "v1-baseline");
    assert!(arr[0]["created"].as_str().unwrap().ends_with('Z'));
    assert!(arr[0]["bytes"].as_i64().unwrap() > 0);

    // Read snapshot markdown -> contains original, not edited addition.
    let read_snap = SnapshotReadTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "snapshot": snap_name
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!read_snap.is_error, "{}", read_snap.content);
    let snap_md = read_snap.structured.unwrap()["markdown"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(snap_md.contains("original paragraph"), "{snap_md}");
    assert!(!snap_md.contains("edited addition"), "{snap_md}");

    // Restore snapshot -> live doc reverts, and `before_restore` holds the pre-restore state.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let restored = RestoreTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "snapshot": snap_name
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!restored.is_error, "{}", restored.content);
    let rv = restored.structured.unwrap();
    assert_eq!(rv["restored"], snap_name);
    let before_restore = rv["before_restore"].as_str().unwrap().to_owned();
    assert!(
        before_restore.ends_with("-before-restore"),
        "{before_restore}"
    );

    let live_md = read_markdown(&docs, &doc_id, session).await;
    assert!(live_md.contains("original paragraph"), "{live_md}");
    assert!(!live_md.contains("edited addition"), "{live_md}");

    // The `before-restore` snapshot holds the pre-restore addition so restore is reversible.
    let pre_snap = SnapshotReadTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "snapshot": before_restore
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!pre_snap.is_error, "{}", pre_snap.content);
    assert!(
        pre_snap.structured.unwrap()["markdown"]
            .as_str()
            .unwrap()
            .contains("edited addition")
    );
}

#[tokio::test]
async fn doc_undo_reverts_own_edit_and_refuses_others() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let actor = start_actor(&data_dir, DocumentsConfig::default()).await;
    let docs = Docs::new(actor.clone(), data_dir);
    let session_a = uuid::Uuid::new_v4();
    let session_b = uuid::Uuid::new_v4();

    let created = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Undo Note",
                "markdown": "# Undo Note\n\nbase line\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    let doc_id = created.structured.unwrap()["doc"]
        .as_str()
        .unwrap()
        .to_owned();

    // Nothing to undo before any edit.
    let none = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(none.is_error);
    assert_eq!(none.structured.unwrap()["undone"], false);

    // Session A inserts a block and undoes its own edit.
    let ins_a = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "markdown": "from session A\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(!ins_a.is_error, "{}", ins_a.content);
    assert!(
        read_markdown(&docs, &doc_id, session_a)
            .await
            .contains("from session A")
    );

    let undo_a = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(!undo_a.is_error, "{}", undo_a.content);
    assert_eq!(undo_a.structured.unwrap()["undone"], true);
    assert!(
        !read_markdown(&docs, &doc_id, session_a)
            .await
            .contains("from session A")
    );

    // Second undo by session A refuses.
    let again = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(again.is_error);
    assert_eq!(again.structured.unwrap()["undone"], false);

    // Session A edits, then Session B edits:
    // - Session A's undo MUST be refused (another session edited after it).
    // - Session B's undo MUST succeed.
    let ins_a2 = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "markdown": "A second edit\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(!ins_a2.is_error, "{}", ins_a2.content);

    let ins_b = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "markdown": "B latest edit\n"
            }))
            .unwrap(),
            cx_for(session_b),
        )
        .await
        .unwrap();
    assert!(!ins_b.is_error, "{}", ins_b.content);

    let refused_a = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(
        refused_a.is_error,
        "expected refusal: {}",
        refused_a.content
    );
    let rv = refused_a.structured.unwrap();
    assert_eq!(rv["undone"], false);
    assert!(
        rv["detail"]
            .as_str()
            .unwrap()
            .contains("another agent session"),
        "{rv}"
    );

    let undo_b = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
            cx_for(session_b),
        )
        .await
        .unwrap();
    assert!(!undo_b.is_error, "{}", undo_b.content);
    assert_eq!(undo_b.structured.unwrap()["undone"], true);
    let md_after_b = read_markdown(&docs, &doc_id, session_b).await;
    assert!(md_after_b.contains("A second edit"), "{md_after_b}");
    assert!(!md_after_b.contains("B latest edit"), "{md_after_b}");

    // Session A edits, then Owner edits -> Session A's undo MUST be refused.
    let ins_a3 = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "markdown": "A before owner\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(!ins_a3.is_error, "{}", ins_a3.content);

    let owner_edit = actor
        .ask(Edit {
            doc: document::DocId::parse(&doc_id).unwrap(),
            edits: vec![document::BlockEdit::Insert {
                markdown: "owner note\n".into(),
                after: None,
                before: None,
                at: Some("end".into()),
            }],
            by: Principal::Owner { device: None },
        })
        .await
        .unwrap();
    assert!(!owner_edit.inserted.is_empty());

    let refused_after_owner = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(refused_after_owner.is_error);
    let rv = refused_after_owner.structured.unwrap();
    assert_eq!(rv["undone"], false);
    assert!(rv["detail"].as_str().unwrap().contains("owner"), "{rv}");
}

#[tokio::test]
async fn auto_safety_before_agent_edit_snapshot_threshold_and_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    // snapshots_keep = 1 so we also verify `before-agent-edit` is prunable (in AUTO_LABELS).
    let cfg = DocumentsConfig {
        snapshots_keep: 1,
        ..DocumentsConfig::default()
    };
    let actor = start_actor(&data_dir, cfg).await;
    let docs = Docs::new(actor, data_dir);
    let session = uuid::Uuid::new_v4();

    // 1. Small doc (6 body blocks): removing <= 50% (3 blocks) does NOT snapshot;
    //    removing > 50% (4 blocks) DOES take a `before-agent-edit` snapshot.
    let body_6 = (1..=6)
        .map(|i| format!("paragraph {i}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let small = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Small Threshold",
                "markdown": format!("# Small Threshold\n\n{body_6}\n")
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let small_id = small.structured.unwrap()["doc"]
        .as_str()
        .unwrap()
        .to_owned();
    let ids = read_block_ids(&docs, &small_id, session).await;
    // Heading + 6 paragraphs = 7 body blocks.
    assert_eq!(ids.len(), 7);

    // Replace 3 of 7 (42.8%, <= 50% and <= 20): NO snapshot.
    let rep_small = ReplaceTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": small_id,
                "blocks": ids[1..4],
                "markdown": "replaced A\n\nreplaced B\n\nreplaced C\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!rep_small.is_error, "{}", rep_small.content);

    let snaps = SnapshotsTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": small_id })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert_eq!(
        snaps.structured.unwrap().as_array().unwrap().len(),
        0,
        "<= 50% edit should not trigger before-agent-edit snapshot"
    );

    // Failing delete (nonexistent block id) must NOT trigger a snapshot.
    let bad_del = DeleteTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": small_id,
                "blocks": ["does-not-exist"]
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(bad_del.is_error);
    let snaps = SnapshotsTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": small_id })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert_eq!(snaps.structured.unwrap().as_array().unwrap().len(), 0);

    // Delete 4 of 7 (> 50%): MUST take `before-agent-edit` snapshot containing pre-delete text.
    let ids = read_block_ids(&docs, &small_id, session).await;
    assert_eq!(ids.len(), 7);
    let del_big = DeleteTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": small_id,
                "blocks": ids[3..7]
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!del_big.is_error, "{}", del_big.content);

    let snaps = SnapshotsTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": small_id })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = snaps.structured.unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 1, "{arr:?}");
    assert_eq!(arr[0]["label"], "before-agent-edit");
    let snap1 = arr[0]["name"].as_str().unwrap().to_owned();
    let snap1_md = SnapshotReadTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": small_id,
                "snapshot": snap1
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(
        snap1_md.structured.unwrap()["markdown"]
            .as_str()
            .unwrap()
            .contains("paragraph 6")
    );

    // Verify `before-agent-edit` is pruned by `snapshots_keep = 1` while manual snapshots stay.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let manual = SnapshotCreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": small_id,
                "label": "keep-me"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!manual.is_error, "{}", manual.content);

    tokio::time::sleep(Duration::from_millis(5)).await;
    let ids = read_block_ids(&docs, &small_id, session).await;
    // Now 3 body blocks remain; deleting 2 of 3 (> 50%) triggers a second `before-agent-edit`.
    let del2 = DeleteTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": small_id,
                "blocks": ids[1..3]
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!del2.is_error, "{}", del2.content);

    let snaps = SnapshotsTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": small_id })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = snaps.structured.unwrap();
    let arr = arr.as_array().unwrap();
    let auto_count = arr
        .iter()
        .filter(|s| s["label"] == "before-agent-edit")
        .count();
    let manual_count = arr.iter().filter(|s| s["label"] == "keep-me").count();
    assert_eq!(
        auto_count, 1,
        "older before-agent-edit should be pruned: {arr:?}"
    );
    assert_eq!(manual_count, 1, "manual snapshot must be kept: {arr:?}");

    // 2. Large doc (50 body blocks): deleting 20 blocks (40%, == 20) does NOT snapshot;
    //    deleting 21 blocks (> 20, even though < 50% of 50) DOES take `before-agent-edit`.
    let body_50 = (1..=49)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let big = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Large Threshold",
                "markdown": format!("# Large Threshold\n\n{body_50}\n")
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let big_id = big.structured.unwrap()["doc"].as_str().unwrap().to_owned();
    let ids = read_block_ids(&docs, &big_id, session).await;
    assert_eq!(ids.len(), 50);

    // Replace 20 of 50 (40%, not > 20): NO snapshot.
    let rep_20 = ReplaceTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": big_id,
                "blocks": ids[1..21],
                "markdown": (1..=20).map(|i| format!("kept {i}")).collect::<Vec<_>>().join("\n\n")
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!rep_20.is_error, "{}", rep_20.content);
    let snaps = SnapshotsTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": big_id })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert_eq!(
        snaps.structured.unwrap().as_array().unwrap().len(),
        0,
        "20 of 50 blocks must not trigger before-agent-edit"
    );

    // Delete 21 of 50 (42%, > 20): MUST trigger `before-agent-edit`!
    let ids = read_block_ids(&docs, &big_id, session).await;
    assert_eq!(ids.len(), 50);
    let del_21 = DeleteTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": big_id,
                "blocks": ids[1..22]
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!del_21.is_error, "{}", del_21.content);
    let snaps = SnapshotsTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": big_id })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let arr = snaps.structured.unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(
        arr.len(),
        1,
        "21 of 50 blocks must trigger before-agent-edit: {arr:?}"
    );
    assert_eq!(arr[0]["label"], "before-agent-edit");
}

/// Start a [`DocumentActor`] with manual `Tick` control and a `watch` gate on `HelperEvent`
/// delivery (when the gate value is `false`, helper events wait in the channel until set to `true`).
async fn start_controlled_actor(
    data_dir: &Path,
    cfg: DocumentsConfig,
    auto_tick: bool,
) -> (ActorRef<DocumentActor>, watch::Sender<bool>) {
    let rt = runtime::Runtime::new(figment::Figment::new(), data_dir.to_path_buf());
    document::memory::install(Arc::new(MainMemory(rt.clone())));
    let store = store::Store::open(data_dir).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let h = helper::Helper::new(tx, rt.shutdown.clone());
    let actor = DocumentActor::spawn(DocumentActor::new(store, h, cfg, rt));
    let (gate_tx, mut gate_rx) = watch::channel(true);
    let a = actor.clone();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            while !*gate_rx.borrow_and_update() {
                if gate_rx.changed().await.is_err() {
                    return;
                }
            }
            if a.tell(ev).await.is_err() {
                break;
            }
        }
    });
    if auto_tick {
        let a = actor.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_millis(50));
            loop {
                t.tick().await;
                if a.tell(Tick).await.is_err() {
                    break;
                }
            }
        });
    }
    (actor, gate_tx)
}

fn scratch_yjs_update(text: &str) -> String {
    let doc = Doc::new();
    let t = doc.get_or_insert_text("scratch");
    let mut txn = doc.transact_mut();
    t.insert(&mut txn, 0, text);
    base64::engine::general_purpose::STANDARD.encode(txn.encode_update_v1())
}

/// Regression: `start_import` echo-suppression (`last_export == sha256(md)`) must only apply to
/// `Principal::File`. A `Restore` (`Principal::Owner`, `ImportMode::Diff`) of an older snapshot
/// whose markdown hash still equals `meta.last_export` (e.g. before a subsequent edit's export
/// debounce fires) must NOT be silently skipped.
#[tokio::test]
async fn restore_not_skipped_when_snapshot_matches_last_export() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cfg = DocumentsConfig {
        export_debounce_ms: 10,
        ..DocumentsConfig::default()
    };
    // Manual Tick so we control exactly when exports run.
    let (actor, _gate) = start_controlled_actor(&data_dir, cfg, false).await;
    let docs = Docs::new(actor.clone(), data_dir);
    let session = uuid::Uuid::new_v4();

    let created = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Echo Restore",
                "markdown": "# Echo Restore\n\noriginal paragraph\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!created.is_error, "{}", created.content);
    let doc_id_str = created.structured.unwrap()["doc"]
        .as_str()
        .unwrap()
        .to_owned();
    let doc_id = DocId::parse(&doc_id_str).unwrap();

    // Subscribe and drive one Tick past export_debounce_ms so `meta.last_export` is stamped with
    // the exact exported markdown hash of v1.
    let mut sub = actor
        .ask(Subscribe {
            doc: doc_id.clone(),
            by: Principal::Owner { device: Some(1) },
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    actor.tell(Tick).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(sub.recv().await, Some(DocEvent::Exported)) {
                break;
            }
        }
    })
    .await
    .expect("initial export should complete");

    // Take a labelled snapshot of v1 and verify its markdown hash matches `meta.last_export`.
    let snap = SnapshotCreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id_str,
                "label": "v1"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!snap.is_error, "{}", snap.content);
    let snap_name = snap.structured.unwrap()["name"]
        .as_str()
        .unwrap()
        .to_owned();

    let snap_read = SnapshotReadTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id_str,
                "snapshot": snap_name
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let snap_md = snap_read.structured.unwrap()["markdown"]
        .as_str()
        .unwrap()
        .to_owned();
    let meta_before = actor
        .ask(MetaOf {
            doc: doc_id.clone(),
            by: Principal::Owner { device: None },
        })
        .await
        .unwrap();
    assert_eq!(
        meta_before.last_export.as_deref(),
        Some(store::sha256(snap_md.as_bytes()).as_str()),
        "precondition: last_export must equal v1 snapshot markdown hash"
    );

    // Edit the document directly on the actor WITHOUT sending Tick, so `last_export`
    // deterministically still equals v1 (avoiding `InsertTool`'s global memory-router check).
    let ins = actor
        .ask(Edit {
            doc: doc_id.clone(),
            edits: vec![BlockEdit::Insert {
                markdown: "later edit before export\n".into(),
                after: None,
                before: None,
                at: Some("end".into()),
            }],
            by: Principal::Agent { session },
        })
        .await
        .unwrap();
    assert!(!ins.inserted.is_empty());
    assert!(
        read_markdown(&docs, &doc_id_str, session)
            .await
            .contains("later edit before export")
    );
    let meta_after_edit = actor
        .ask(MetaOf {
            doc: doc_id.clone(),
            by: Principal::Owner { device: None },
        })
        .await
        .unwrap();
    assert_eq!(
        meta_after_edit.last_export, meta_before.last_export,
        "precondition: last_export must still equal v1 before restore"
    );

    // A `Principal::File` diff import of the same v1 text is still echo-suppressed.
    let file_echo = actor
        .ask(ImportMarkdown {
            doc: doc_id.clone(),
            markdown: snap_md.clone(),
            by: Principal::File,
            mode: ImportMode::Diff,
        })
        .await
        .unwrap();
    assert!(
        file_echo.skipped,
        "Principal::File echo must remain skipped"
    );

    // Restoring v1 (`Principal::Owner`, `ImportMode::Diff`) MUST NOT be skipped!
    let outcome = actor
        .ask(Restore {
            doc: doc_id.clone(),
            snapshot: snap_name,
        })
        .await
        .unwrap();
    assert!(!outcome.skipped, "Restore must never be echo-suppressed");
    assert_eq!(
        outcome.total, 2,
        "Restore should revert back to the 2 original blocks (heading + paragraph)"
    );

    let live_md = read_markdown(&docs, &doc_id_str, session).await;
    assert!(live_md.contains("original paragraph"), "{live_md}");
    assert!(
        !live_md.contains("later edit before export"),
        "Restore should have removed the post-snapshot edit: {live_md}"
    );
}

/// Regression: `doc_undo` called immediately after an edit (including when `EditDone` reaches
/// `DocumentActor` before `HelperEvent::Update` bumps `edit_seq`) waits for the update and
/// cleanly reverts the edit.
#[tokio::test]
async fn doc_undo_immediately_after_edit_and_pending_update_race() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let (actor, gate) = start_controlled_actor(&data_dir, DocumentsConfig::default(), true).await;
    let docs = Docs::new(actor.clone(), data_dir);
    let session = uuid::Uuid::new_v4();

    let created = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Immediate Undo",
                "markdown": "# Immediate Undo\n\nbase\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!created.is_error, "{}", created.content);
    let doc_id = created.structured.unwrap()["doc"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. Back-to-back insert -> undo with no intermediate read or sleep.
    for i in 0..8 {
        let marker = format!("immediate-line-{i}");
        let ins = InsertTool(docs.clone())
            .call(
                serde_json::from_value(serde_json::json!({
                    "doc": doc_id,
                    "markdown": format!("{marker}\n")
                }))
                .unwrap(),
                cx_for(session),
            )
            .await
            .unwrap();
        assert!(!ins.is_error, "iter {i}: {}", ins.content);
        let undo = UndoTool(docs.clone())
            .call(
                serde_json::from_value(serde_json::json!({ "doc": doc_id })).unwrap(),
                cx_for(session),
            )
            .await
            .unwrap();
        assert!(!undo.is_error, "iter {i}: {}", undo.content);
        assert_eq!(undo.structured.unwrap()["undone"], true);
    }
    let md = read_markdown(&docs, &doc_id, session).await;
    assert!(!md.contains("immediate-line-"), "{md}");

    // 2. Deterministic `EditDone`-before-`HelperEvent::Update` race: hold helper events back so
    //    `InsertTool` finishes while `pending_req.is_some()`, then call `UndoTool` immediately.
    gate.send(false).unwrap();
    let ins = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id,
                "markdown": "held-update-line\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!ins.is_error, "{}", ins.content);

    let undo_docs = docs.clone();
    let undo_doc_id = doc_id.clone();
    let undo_task = tokio::spawn(async move {
        UndoTool(undo_docs)
            .call(
                serde_json::from_value(serde_json::json!({ "doc": undo_doc_id })).unwrap(),
                cx_for(session),
            )
            .await
            .unwrap()
    });

    // Give `UndoSessionEdit` a moment to arrive at `DocumentActor` while `HelperEvent::Update` is
    // still held at the gate; it must wait rather than compare a stale `edit_seq`.
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !undo_task.is_finished(),
        "UndoSessionEdit should wait for its pending HelperEvent::Update"
    );

    // Release helper events -> Update lands, stamps `entry.seq`, and runs the parked undo.
    gate.send(true).unwrap();
    let undo_res = tokio::time::timeout(Duration::from_secs(3), undo_task)
        .await
        .expect("parked undo should complete once update lands")
        .unwrap();
    assert!(!undo_res.is_error, "{}", undo_res.content);
    assert_eq!(undo_res.structured.unwrap()["undone"], true);

    let md = read_markdown(&docs, &doc_id, session).await;
    assert!(!md.contains("held-update-line"), "{md}");
}

/// Regression: if another edit lands between `EditDone` and `HelperEvent::Update` (bumping
/// `edit_seq` by more than one), `HelperEvent::Update` must NOT overwrite `entry.seq`, and a
/// parked or subsequent `doc_undo` must be refused rather than clobbering the intervening edit.
#[tokio::test]
async fn doc_undo_refuses_intervening_edit_during_pending_update() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let (actor, gate) = start_controlled_actor(&data_dir, DocumentsConfig::default(), true).await;
    let docs = Docs::new(actor.clone(), data_dir);
    let session = uuid::Uuid::new_v4();

    let created = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Pending Intervene",
                "markdown": "# Pending Intervene\n\nbase\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    let doc_id_str = created.structured.unwrap()["doc"]
        .as_str()
        .unwrap()
        .to_owned();
    let doc_id = DocId::parse(&doc_id_str).unwrap();
    assert!(
        read_markdown(&docs, &doc_id_str, session)
            .await
            .contains("base")
    );

    // Hold `HelperEvent::Update` so `EditDone` records `pending_req = Some(req)`.
    gate.send(false).unwrap();
    let ins = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id_str,
                "markdown": "agent pending line\n"
            }))
            .unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(!ins.is_error, "{}", ins.content);

    // Owner applies an update directly while `pending_req` is still unapplied -> bumps `edit_seq` +1.
    actor
        .ask(ApplyUpdate {
            doc: doc_id.clone(),
            update: scratch_yjs_update("owner-intervened"),
            by: Principal::Owner { device: Some(1) },
        })
        .await
        .unwrap();

    // Queue `doc_undo` while still held; once released, `HelperEvent::Update` bumps `edit_seq`
    // by +1 again (total +2), must NOT overwrite `entry.seq`, and must refuse the parked undo.
    let undo_docs = docs.clone();
    let undo_doc_id = doc_id_str.clone();
    let parked_undo = tokio::spawn(async move {
        UndoTool(undo_docs)
            .call(
                serde_json::from_value(serde_json::json!({ "doc": undo_doc_id })).unwrap(),
                cx_for(session),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    gate.send(true).unwrap();

    let parked_res = tokio::time::timeout(Duration::from_secs(3), parked_undo)
        .await
        .expect("parked undo should settle after release")
        .unwrap();
    assert!(
        parked_res.is_error,
        "undo must be refused after intervening edit: {}",
        parked_res.content
    );
    assert_eq!(parked_res.structured.unwrap()["undone"], false);

    // A follow-up `doc_undo` after release must also refuse.
    let after_res = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id_str })).unwrap(),
            cx_for(session),
        )
        .await
        .unwrap();
    assert!(after_res.is_error, "{}", after_res.content);
    assert_eq!(after_res.structured.unwrap()["undone"], false);

    // Agent edit remained intact (was not undone on top of the owner's edit).
    let md = read_markdown(&docs, &doc_id_str, session).await;
    assert!(md.contains("agent pending line"), "{md}");
}

/// Regression: TOCTOU closed in `UndoSessionEdit` —
/// (1) an undo arriving while another session's edit is already in flight is refused instead of
///     queuing behind and clobbering it;
/// (2) an undo submitted immediately before a concurrent edit starts synchronously in `handle`
///     (before the next mailbox message), so the undo applies first and the concurrent edit is
///     preserved rather than clobbered.
#[tokio::test]
async fn doc_undo_concurrent_edit_refused_and_never_clobbered() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let (actor, gate) = start_controlled_actor(&data_dir, DocumentsConfig::default(), true).await;
    let docs = Docs::new(actor.clone(), data_dir);
    let session_a = uuid::Uuid::new_v4();
    let session_b = uuid::Uuid::new_v4();

    let created = CreateTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "title": "Concurrent Undo",
                "markdown": "# Concurrent Undo\n\nbase\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    let doc_id_str = created.structured.unwrap()["doc"]
        .as_str()
        .unwrap()
        .to_owned();
    let doc_id = DocId::parse(&doc_id_str).unwrap();

    // Case 1: Session A edits (settled), then Session B's edit is in-flight (`!applied`) when
    // Session A calls `doc_undo` -> Session A's undo is refused, Session B's edit is preserved.
    let ins_a = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id_str,
                "markdown": "from A1\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(!ins_a.is_error, "{}", ins_a.content);
    assert!(
        read_markdown(&docs, &doc_id_str, session_a)
            .await
            .contains("from A1")
    );

    gate.send(false).unwrap();
    let ins_b = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id_str,
                "markdown": "from B1\n"
            }))
            .unwrap(),
            cx_for(session_b),
        )
        .await
        .unwrap();
    assert!(!ins_b.is_error, "{}", ins_b.content);

    // Session B's update has not applied yet (`o.edit_seq` still equals A's seq), yet B's edit
    // is in `self.edits` with `!applied`: A's undo MUST be refused.
    let undo_a = UndoTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({ "doc": doc_id_str })).unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(
        undo_a.is_error,
        "undo while another session's edit is in-flight must be refused: {}",
        undo_a.content
    );
    let rv = undo_a.structured.unwrap();
    assert_eq!(rv["undone"], false);
    assert!(
        rv["detail"]
            .as_str()
            .unwrap()
            .contains("another agent session"),
        "{rv}"
    );

    gate.send(true).unwrap();
    let md = read_markdown(&docs, &doc_id_str, session_b).await;
    assert!(md.contains("from A1"), "{md}");
    assert!(md.contains("from B1"), "{md}");

    // Case 2: Session A edits (settled), then submits `UndoSessionEdit` and immediately (without
    // awaiting) Session B submits `Edit`. Because `UndoSessionEdit` starts its edit synchronously
    // inside `handle`, the undo executes first and Session B's concurrent edit is never clobbered.
    let ins_a2 = InsertTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id_str,
                "markdown": "from A2\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(!ins_a2.is_error, "{}", ins_a2.content);
    assert!(
        read_markdown(&docs, &doc_id_str, session_a)
            .await
            .contains("from A2")
    );

    let undo_req = actor.ask(UndoSessionEdit {
        doc: doc_id.clone(),
        session: session_a,
    });
    let edit_b_req = actor.ask(Edit {
        doc: doc_id.clone(),
        edits: vec![BlockEdit::Insert {
            markdown: "from B2\n".into(),
            after: None,
            before: None,
            at: Some("end".into()),
        }],
        by: Principal::Agent { session: session_b },
    });
    let (undo_res, edit_b_res) = tokio::join!(undo_req, edit_b_req);
    assert!(undo_res.is_ok(), "{undo_res:?}");
    assert!(edit_b_res.is_ok(), "{edit_b_res:?}");

    let md = read_markdown(&docs, &doc_id_str, session_b).await;
    assert!(!md.contains("from A2"), "A2 should be undone: {md}");
    assert!(md.contains("from B2"), "B2 must not be clobbered: {md}");

    // Case 3: Concurrent Replace on the exact block Session A replaced — either undo wins first
    // (restoring original and B's stale-id replace errors) or B wins first (undo is refused and
    // B's replacement survives intact). Never both succeeding and never clobbering B's edit.
    let ids = read_block_ids(&docs, &doc_id_str, session_a).await;
    let base_id = ids[1].clone();
    let rep_a = ReplaceTool(docs.clone())
        .call(
            serde_json::from_value(serde_json::json!({
                "doc": doc_id_str,
                "blocks": [base_id],
                "markdown": "from A3\n"
            }))
            .unwrap(),
            cx_for(session_a),
        )
        .await
        .unwrap();
    assert!(!rep_a.is_error, "{}", rep_a.content);
    let a3_id = rep_a.structured.unwrap()["inserted"][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        read_markdown(&docs, &doc_id_str, session_a)
            .await
            .contains("from A3")
    );

    let edit_b3 = actor.ask(Edit {
        doc: doc_id.clone(),
        edits: vec![BlockEdit::Replace {
            blocks: vec![a3_id],
            markdown: "from B3\n".into(),
        }],
        by: Principal::Agent { session: session_b },
    });
    let undo_a3 = actor.ask(UndoSessionEdit {
        doc: doc_id.clone(),
        session: session_a,
    });
    let (b3_res, undo_a3_res) = tokio::join!(edit_b3, undo_a3);
    let md = read_markdown(&docs, &doc_id_str, session_b).await;
    match (b3_res.is_ok(), undo_a3_res.is_ok()) {
        (true, false) => {
            assert!(md.contains("from B3"), "B3 must survive: {md}");
            assert!(
                !md.contains("base"),
                "stale undo must not restore base: {md}"
            );
        }
        (false, true) => {
            assert!(md.contains("base"), "undo must restore base: {md}");
            assert!(!md.contains("from B3"), "{md}");
        }
        other => panic!("expected mutually exclusive winner, got {other:?}, md:\n{md}"),
    }
}
