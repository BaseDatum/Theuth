//! Tool calls whose card is the answer: never folded into a collapsed run.
//!
//! Mirror of `DELIVERABLE_TOOLS` in the desktop's `ToolRunCard.tsx` (see the
//! rationale there); `matches_the_desktop_list` fails when the two drift.
//! Lives in this crate because the commit that introduced it was scoped to
//! `crates/tui`; `tools` is the lowest crate both the TUI and `agent` depend
//! on, so the list can move there without a new dependency edge.

/// Tool names that stay full cards, in the desktop's order.
pub const DELIVERABLE_TOOLS: &[&str] = &[
    "show",
    "show_web",
    "show_view",
    "show_deck",
    "show_time",
    "show_pty",
    "show_note",
    "show_whiteboard",
    "wb_create",
    "show_file",
    "show_diff",
    "app",
    "agent_draft",
    "task_draft",
    "routine_draft",
    "profile_draft",
    "env_draft",
    "env_login",
    "env_request_access",
    "ask_user",
    "desktop_handoff",
    "send_message",
    "browser_show_element",
    "share_publish",
    "secret_show",
];

/// Whether a call is a deliverable. `name` may carry the `↳ ` mark of a call
/// made inside a `python` cell; `args` are the [`describe`](crate::model::describe)
/// lines, which is where the board-create rule (`doc_create` with
/// `kind: board`, the desktop's `isBoardCreate`) looks.
pub fn is_deliverable(name: &str, args: &[String]) -> bool {
    let name = name.strip_prefix("↳ ").unwrap_or(name);
    DELIVERABLE_TOOLS.contains(&name)
        || (name == "doc_create" && args.iter().any(|l| l == "kind: board"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_the_list() {
        assert_eq!(
            DELIVERABLE_TOOLS,
            [
                "show",
                "show_web",
                "show_view",
                "show_deck",
                "show_time",
                "show_pty",
                "show_note",
                "show_whiteboard",
                "wb_create",
                "show_file",
                "show_diff",
                "app",
                "agent_draft",
                "task_draft",
                "routine_draft",
                "profile_draft",
                "env_draft",
                "env_login",
                "env_request_access",
                "ask_user",
                "desktop_handoff",
                "send_message",
                "browser_show_element",
                "share_publish",
                "secret_show",
            ]
        );
        for name in DELIVERABLE_TOOLS {
            assert!(is_deliverable(name, &[]), "{name}");
        }
        for name in [
            "read_file",
            "grep",
            "shell",
            "edit",
            "python",
            "doc_create",
            "set_status",
        ] {
            assert!(!is_deliverable(name, &[]), "{name}");
        }
    }

    #[test]
    fn board_create_and_cell_calls() {
        let board = vec!["kind: board".to_owned(), "name: plan".to_owned()];
        assert!(is_deliverable("doc_create", &board));
        assert!(!is_deliverable("doc_create", &["kind: note".to_owned()]));
        assert!(!is_deliverable("read_file", &board));
        assert!(is_deliverable("↳ show", &[]));
        assert!(is_deliverable("↳ doc_create", &board));
    }

    /// The desktop's list is a one-line object literal; read it from the
    /// source tree and compare name for name, in order. Skipped when the
    /// desktop tree is not next to this crate (a packaged crate).
    #[test]
    fn matches_the_desktop_list() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../desktop/ui/src/components/chat/ToolRunCard.tsx");
        let Ok(source) = std::fs::read_to_string(&path) else {
            eprintln!("skipped: {} not readable", path.display());
            return;
        };
        let line = source
            .lines()
            .find(|l| l.starts_with("const DELIVERABLE_TOOLS"))
            .expect("DELIVERABLE_TOOLS line in ToolRunCard.tsx");
        let body = line
            .split_once('{')
            .and_then(|(_, r)| r.rsplit_once('}'))
            .expect("object literal")
            .0;
        let ts: Vec<&str> = body
            .split(',')
            .map(|entry| entry.split(':').next().unwrap_or_default().trim())
            .filter(|name| !name.is_empty())
            .collect();
        assert_eq!(
            ts, DELIVERABLE_TOOLS,
            "ToolRunCard.tsx and deliverable.rs drifted"
        );
    }
}
