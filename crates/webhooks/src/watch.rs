//! `notify` watcher on `<data_dir>/events/`, 300 ms debounce (design doc 231 §2; same pattern as
//! `crates/plugins/src/watch.rs`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use notify::Watcher as _;

use crate::service::WebhookService;

/// Debounce window before reloading changed endpoint files.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// Extract the endpoint name (`<name>.yaml`) if `path` is a non-hidden `.yaml` file directly under
/// `root`.
pub fn endpoint_of(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = rel.components();
    let first = parts.next()?.as_os_str().to_str()?;
    if parts.next().is_some() {
        return None;
    }
    if first.starts_with('.') {
        return None;
    }
    let stem = first.strip_suffix(".yaml")?;
    if stem.is_empty() {
        return None;
    }
    Some(stem.to_owned())
}

/// Watch `root` until `rt.shutdown`; each debounced burst reloads endpoint files and updates
/// approval cards in `service`.
pub async fn run(rt: runtime::Runtime, root: PathBuf, service: Arc<WebhookService>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            for p in ev.paths {
                let _ = tx.send(p);
            }
        }
    });
    let mut watcher = match watcher {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "webhooks: no folder watcher; edits need a restart");
            return;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&root) {
        tracing::warn!(error = %e, dir = %root.display(), "webhooks: cannot create events folder");
        return;
    }
    if let Err(e) = watcher.watch(&root, notify::RecursiveMode::NonRecursive) {
        tracing::warn!(error = %e, dir = %root.display(), "webhooks: cannot watch events folder");
        return;
    }
    // Canonical root for macOS (`/var/...` → `/private/var/...`).
    let canon = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());

    loop {
        let first = tokio::select! {
            _ = rt.shutdown.cancelled() => return,
            p = rx.recv() => match p {
                Some(p) => p,
                None => return,
            },
        };
        tokio::time::sleep(DEBOUNCE).await;
        let mut names = BTreeSet::new();
        let mut add = |p: &Path| {
            if let Some(n) = endpoint_of(&root, p).or_else(|| endpoint_of(&canon, p)) {
                names.insert(n);
            }
        };
        add(&first);
        while let Ok(p) = rx.try_recv() {
            add(&p);
        }
        if names.is_empty() {
            continue;
        }
        if let Err(e) = service.reload_all().await {
            tracing::warn!(error = %e, ?names, "webhooks: reload after file change failed");
        }
    }
}
