//! Process-wide project archive gate and session-project lookup hook (design doc 233 §4, §6.2).
//!
//! `agent::projects` keeps the archived-project set current; every store that writes
//! project-labelled content checks [`is_project_archived`] without taking a dependency on
//! `agent`. Similarly, `agent` registers a session-project resolver at startup so tools in
//! crates that do not depend on `agent` (such as `document`) default to the calling
//! session's project.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, RwLock};

use futures::future::BoxFuture;
use runtime::SessionId;

/// Structured error code prefix returned whenever a write targets an archived project.
pub const PROJECT_ARCHIVED: &str = "project_archived";

/// Longest accepted project label in UTF-8 bytes after trimming (mirrors `agent::project::MAX_BYTES`).
pub const MAX_PROJECT_BYTES: usize = 128;

static ARCHIVED: LazyLock<RwLock<HashSet<String>>> = LazyLock::new(|| RwLock::new(HashSet::new()));

/// Resolver that maps a calling [`SessionId`] to its (root) project label.
pub type SessionProjectResolver =
    Arc<dyn Fn(SessionId) -> BoxFuture<'static, Option<String>> + Send + Sync>;

static SESSION_PROJECT_RESOLVER: LazyLock<RwLock<Option<SessionProjectResolver>>> =
    LazyLock::new(|| RwLock::new(None));

/// Resolver that maps a meeting id to its owning meeting's project label.
pub type MeetingProjectResolver =
    Arc<dyn Fn(&str) -> BoxFuture<'static, Option<String>> + Send + Sync>;

static MEETING_PROJECT_RESOLVER: LazyLock<RwLock<Option<MeetingProjectResolver>>> =
    LazyLock::new(|| RwLock::new(None));

/// Replace the entire process-wide set of archived project labels.
///
/// Labels are stored after `trim()`, ignoring empty entries.
pub fn set_archived_projects<I: IntoIterator<Item = String>>(names: I) {
    let next: HashSet<String> = names
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let mut guard = ARCHIVED.write().unwrap_or_else(|e| e.into_inner());
    *guard = next;
}

/// Snapshot of all currently archived project labels (sorted for deterministic queries).
pub fn archived_projects() -> Vec<String> {
    let mut out: Vec<String> = ARCHIVED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect();
    out.sort();
    out
}

/// True iff `project` (after `trim()`) is currently in the archived project set.
///
/// Returns `false` if the set was never populated or if `project` is blank.
pub fn is_project_archived(project: &str) -> bool {
    let trimmed = project.trim();
    if trimmed.is_empty() {
        return false;
    }
    ARCHIVED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(trimmed)
}

/// Standard user-facing error message for writes rejected by the archive gate.
pub fn archived_error(project: &str) -> String {
    let p = project.trim();
    format!(
        "{PROJECT_ARCHIVED}: project `{p}` is archived — unarchive it or move this item to an active project"
    )
}

/// Convenience guard: returns `Err(archived_error(p))` iff `project` is `Some(p)` and archived.
pub fn check_not_archived(project: Option<&str>) -> Result<(), String> {
    if let Some(p) = project
        && is_project_archived(p)
    {
        return Err(archived_error(p));
    }
    Ok(())
}

/// Normalize a project label without depending on `agent`: no control characters, trimmed,
/// 1..=[`MAX_PROJECT_BYTES`] UTF-8 bytes. `None` returns `Ok(None)`.
pub fn normalize_project(input: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = input else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) {
        return Err("project must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("project must not be empty".into());
    }
    if trimmed.len() > MAX_PROJECT_BYTES {
        return Err(format!("project must be at most {MAX_PROJECT_BYTES} bytes"));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Register the process-wide resolver that maps a `SessionId` to its project label.
pub fn register_session_project_resolver(resolver: SessionProjectResolver) {
    let mut guard = SESSION_PROJECT_RESOLVER
        .write()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(resolver);
}

/// Look up the calling session's project label via the registered resolver, if any.
pub async fn session_project(session: SessionId) -> Option<String> {
    let resolver = SESSION_PROJECT_RESOLVER
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match resolver {
        Some(f) => f(session).await,
        None => None,
    }
}

/// Register the process-wide resolver that maps a meeting id to its project label.
pub fn register_meeting_project_resolver(resolver: MeetingProjectResolver) {
    let mut guard = MEETING_PROJECT_RESOLVER
        .write()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(resolver);
}

/// Look up a meeting's project label via the registered resolver, if any.
pub async fn meeting_project(meeting_id: &str) -> Option<String> {
    let resolver = MEETING_PROJECT_RESOLVER
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match resolver {
        Some(f) => f(meeting_id).await,
        None => None,
    }
}

/// Resolve the `project` argument for an agent creation tool:
/// - `None` (omitted): defaults to the calling session's project (normalized).
/// - `Some("")` or whitespace-only: explicitly opts out to Unfiled (`Ok(None)`).
/// - `Some(label)`: validated & trimmed via [`normalize_project`].
pub async fn resolve_tool_project(
    explicit: Option<&str>,
    session: SessionId,
) -> Result<Option<String>, String> {
    match explicit {
        Some(raw) => {
            if raw.chars().any(char::is_control) {
                return Err("project must not contain control characters".into());
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            normalize_project(Some(trimmed))
        }
        None => match session_project(session).await {
            Some(p) => {
                let trimmed = p.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    normalize_project(Some(trimmed))
                }
            }
            None => Ok(None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Mutex;

    static TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    #[tokio::test]
    async fn archived_set_replaces_and_trims() {
        let _g = TEST_LOCK.lock().await;
        set_archived_projects(Vec::<String>::new());
        assert!(!is_project_archived("Alpha"));
        assert!(!is_project_archived(""));
        assert!(!is_project_archived("   "));

        set_archived_projects([" Alpha ".to_owned(), "Beta".to_owned(), "  ".to_owned()]);
        assert_eq!(archived_projects(), vec!["Alpha", "Beta"]);
        assert!(is_project_archived("Alpha"));
        assert!(is_project_archived("  Alpha  "));
        assert!(is_project_archived("Beta"));
        assert!(!is_project_archived("Gamma"));
        assert!(!is_project_archived(""));

        // Replacing clears old entries.
        set_archived_projects(["Gamma".to_owned()]);
        assert!(!is_project_archived("Alpha"));
        assert!(is_project_archived("Gamma"));

        set_archived_projects(Vec::<String>::new());
    }

    #[test]
    fn archived_error_format_matches_contract() {
        assert_eq!(PROJECT_ARCHIVED, "project_archived");
        assert_eq!(
            archived_error(" Alpha "),
            "project_archived: project `Alpha` is archived — unarchive it or move this item to an active project"
        );
    }

    #[tokio::test]
    async fn check_not_archived_allows_none_and_active_refuses_archived() {
        let _g = TEST_LOCK.lock().await;
        set_archived_projects(["Frozen".to_owned()]);
        assert!(check_not_archived(None).is_ok());
        assert!(check_not_archived(Some("Active")).is_ok());
        let err = check_not_archived(Some(" Frozen ")).unwrap_err();
        assert!(err.starts_with(PROJECT_ARCHIVED));
        assert!(err.contains("`Frozen`"));
        set_archived_projects(Vec::<String>::new());
    }

    #[test]
    fn normalize_project_matches_agent_rules() {
        assert_eq!(normalize_project(None), Ok(None));
        assert_eq!(
            normalize_project(Some("  Alpha  ")),
            Ok(Some("Alpha".into()))
        );
        assert!(normalize_project(Some("   ")).is_err());
        assert!(normalize_project(Some("bad\nname")).is_err());
        let too_long = "a".repeat(MAX_PROJECT_BYTES + 1);
        assert!(normalize_project(Some(&too_long)).is_err());
    }

    #[tokio::test]
    async fn resolve_tool_project_defaults_and_opt_out() {
        let _g = TEST_LOCK.lock().await;
        let sid = SessionId::new();
        register_session_project_resolver(Arc::new(move |s| {
            Box::pin(async move { (s == sid).then(|| "  Client A ".to_owned()) })
        }));

        // Omitted -> inherits session project (trimmed)
        assert_eq!(
            resolve_tool_project(None, sid).await,
            Ok(Some("Client A".into()))
        );
        // Unknown session -> None
        assert_eq!(resolve_tool_project(None, SessionId::new()).await, Ok(None));
        // Explicit empty string -> opts out (Unfiled)
        assert_eq!(resolve_tool_project(Some(""), sid).await, Ok(None));
        assert_eq!(resolve_tool_project(Some("   "), sid).await, Ok(None));
        // Explicit value -> overrides session project and trims
        assert_eq!(
            resolve_tool_project(Some("  Client B "), sid).await,
            Ok(Some("Client B".into()))
        );
        // Control chars -> error
        assert!(resolve_tool_project(Some("bad\tproj"), sid).await.is_err());

        // Clear resolver
        *SESSION_PROJECT_RESOLVER
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[tokio::test]
    async fn meeting_project_resolver_round_trip() {
        let _g = TEST_LOCK.lock().await;
        *MEETING_PROJECT_RESOLVER
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(meeting_project("m-1").await, None);

        register_meeting_project_resolver(Arc::new(|id| {
            let found = (id == "m-1").then(|| "Frozen".to_owned());
            Box::pin(async move { found })
        }));
        assert_eq!(meeting_project("m-1").await, Some("Frozen".into()));
        assert_eq!(meeting_project("m-other").await, None);

        *MEETING_PROJECT_RESOLVER
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}
