//! `t tx …` (issue #15, Phase 1): inspect and roll back per-file copy-on-write
//! transactions recorded by builtin file-writing tools (`edit`, `write_file`,
//! `move_text`, `copy_text`, `indent`). Runs completely offline against
//! `<data_dir>/tx` with no running engine required.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use figment::Figment;
use runtime::SessionId;
use tools::tx::{ListFilter, RestoreAction, TxConfig, TxEntry, TxStore, UndoFilter, UndoOutcome};

/// `t tx …`: file transaction history and conflict-safe rollback.
#[derive(clap::Subcommand, Debug)]
pub(crate) enum TxCmd {
    /// List recorded file transactions (newest first).
    List {
        /// Filter to transactions from one session id.
        #[arg(long)]
        session: Option<SessionId>,
        /// Filter to transactions touching this file path.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Maximum entries to show (`0` for all).
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Include already-undone transactions.
        #[arg(long)]
        all: bool,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show full details for one transaction (exact id or unique prefix).
    Show {
        /// Transaction id or unique prefix (see `t tx list`).
        id: String,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Roll back one transaction by id, or the last N active transactions in reverse order.
    Undo {
        /// Specific transaction id or unique prefix to undo.
        #[arg(conflicts_with_all = ["last", "session", "path"])]
        id: Option<String>,
        /// Number of active transactions to roll back newest-first (default 1 when no id is given).
        #[arg(long)]
        last: Option<usize>,
        /// Restrict `--last` to transactions from one session id.
        #[arg(long)]
        session: Option<SessionId>,
        /// Restrict `--last` to transactions touching this file path.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Overwrite files even if they were modified externally since the transaction.
        #[arg(long)]
        force: bool,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Compact the transaction journal and sweep unreferenced pre-image blobs.
    Prune {
        /// Override `tools.tx.max_entries` for this run (`0` clears all entries).
        #[arg(long)]
        max_entries: Option<usize>,
        /// Override `tools.tx.max_bytes` for this run.
        #[arg(long)]
        max_bytes: Option<u64>,
        /// Override `tools.tx.max_age_days` for this run (`0` disables age limit).
        #[arg(long)]
        max_age_days: Option<u64>,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
}

pub(crate) fn run(data_dir: &Path, config: &Figment, cmd: TxCmd) -> anyhow::Result<()> {
    let store = TxStore::for_data_dir(data_dir);
    match cmd {
        TxCmd::List {
            session,
            path,
            limit,
            all,
            json,
        } => {
            let entries = store.list(&ListFilter {
                session,
                path,
                include_undone: all,
                limit: (limit > 0).then_some(limit),
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&entries)?);
                return Ok(());
            }
            if entries.is_empty() {
                println!("no file transactions recorded");
                return Ok(());
            }
            for e in &entries {
                println!("{}", format_summary(e));
            }
            Ok(())
        }
        TxCmd::Show { id, json } => {
            let entry = store
                .get(&id)?
                .ok_or_else(|| anyhow::anyhow!("transaction not found: {id}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&entry)?);
                return Ok(());
            }
            print!("{}", format_detail(&entry));
            Ok(())
        }
        TxCmd::Undo {
            id,
            last,
            session,
            path,
            force,
            json,
        } => {
            let outcomes = match id {
                Some(id) => vec![store.undo_id(&id, force)?],
                None => store.undo_last(last.unwrap_or(1), &UndoFilter { session, path }, force)?,
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&outcomes)?);
                return Ok(());
            }
            if outcomes.is_empty() {
                println!("nothing to undo");
                return Ok(());
            }
            for o in &outcomes {
                print!("{}", format_undo(o));
            }
            Ok(())
        }
        TxCmd::Prune {
            max_entries,
            max_bytes,
            max_age_days,
            json,
        } => {
            let mut cfg: TxConfig = config.extract_inner("tools.tx").unwrap_or_default();
            if let Some(v) = max_entries {
                cfg.max_entries = v;
            }
            if let Some(v) = max_bytes {
                cfg.max_bytes = v;
            }
            if let Some(v) = max_age_days {
                cfg.max_age_days = v;
            }
            let report = store.prune(&cfg)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            println!(
                "pruned {} entries (kept {}), removed {} blobs ({} freed; {} blobs / {} kept)",
                report.entries_removed,
                report.entries_kept,
                report.blobs_removed,
                format_bytes(report.bytes_freed),
                report.blobs_kept,
                format_bytes(report.bytes_kept),
            );
            Ok(())
        }
    }
}

fn format_ts(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let nanos = ((ms % 1000) * 1_000_000) as u32;
    DateTime::<Utc>::from_timestamp(secs, nanos)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| ms.to_string())
}

fn format_bytes(b: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if b >= MIB {
        format!("{:.1} MiB", b as f64 / MIB as f64)
    } else if b >= KIB {
        format!("{:.1} KiB", b as f64 / KIB as f64)
    } else {
        format!("{b} B")
    }
}

fn format_summary(e: &TxEntry) -> String {
    let status = if e.undone_at_ms.is_some() {
        " [undone]"
    } else {
        ""
    };
    let files = match e.files.as_slice() {
        [] => "(no files)".to_owned(),
        [only] => {
            let verb = if only.existed { "edit" } else { "create" };
            format!("{verb} {}", only.path.display())
        }
        many => format!("{} files ({}, …)", many.len(), many[0].path.display()),
    };
    format!(
        "{}  {}  {:10}  {}{}",
        e.id,
        format_ts(e.created_at_ms),
        e.tool,
        files,
        status
    )
}

fn format_detail(e: &TxEntry) -> String {
    let mut out = String::new();
    out.push_str(&format!("id:       {}\n", e.id));
    out.push_str(&format!("tool:     {}\n", e.tool));
    out.push_str(&format!("session:  {}\n", e.session));
    if !e.call_id.is_empty() {
        out.push_str(&format!("call_id:  {}\n", e.call_id));
    }
    out.push_str(&format!("created:  {}\n", format_ts(e.created_at_ms)));
    if let Some(u) = e.undone_at_ms {
        out.push_str(&format!("undone:   {}\n", format_ts(u)));
    }
    out.push_str("files:\n");
    for f in &e.files {
        let kind = if f.existed { "modified" } else { "created" };
        let cow = if f.cow_cloned { " cow" } else { "" };
        let mode = f
            .pre_mode
            .map(|m| format!(" mode={m:04o}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  - {} ({kind}, {} -> {}{mode}{cow})\n",
            f.path.display(),
            format_bytes(f.pre_bytes),
            format_bytes(f.post_bytes),
        ));
    }
    out
}

fn format_undo(o: &UndoOutcome) -> String {
    if o.already_undone {
        return format!("{} ({}): already undone\n", o.id, o.tool);
    }
    let mut out = format!("undid {} ({}):\n", o.id, o.tool);
    for f in &o.restored {
        let verb = match f.action {
            RestoreAction::Restored => "restored",
            RestoreAction::Removed => "removed",
            RestoreAction::AlreadyAtPreImage => "unchanged (already at pre-image)",
        };
        out.push_str(&format!("  {verb}: {}\n", f.path.display()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[test]
    fn cli_parses_tx_subcommands_and_runs_offline_round_trip() {
        let parsed = crate::Cli::try_parse_from(["t", "tx", "list", "--all", "--limit", "5"]);
        assert!(parsed.is_ok(), "{parsed:?}");
        let parsed = crate::Cli::try_parse_from(["t", "tx", "undo", "--last", "2", "--force"]);
        assert!(parsed.is_ok(), "{parsed:?}");
        let parsed = crate::Cli::try_parse_from(["t", "tx", "undo", "tx-123"]);
        assert!(parsed.is_ok(), "{parsed:?}");
        // Passing both an explicit id and --last is rejected by clap.
        assert!(crate::Cli::try_parse_from(["t", "tx", "undo", "tx-123", "--last", "2"]).is_err());

        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let target = tmp.path().join("sample.conf");
        std::fs::write(&target, "before\n").unwrap();

        let store = TxStore::for_data_dir(&data_dir);
        let prepared = store
            .prepare_sync(
                SessionId::new(),
                "call-cli".to_owned(),
                "edit".to_owned(),
                std::slice::from_ref(&target),
            )
            .unwrap();
        std::fs::write(&target, "after\n").unwrap();
        let id = prepared
            .commit_sync(&[(target.clone(), b"after\n".to_vec())])
            .unwrap()
            .unwrap();

        let cfg = Figment::new();
        run(
            &data_dir,
            &cfg,
            TxCmd::List {
                session: None,
                path: None,
                limit: 20,
                all: false,
                json: false,
            },
        )
        .unwrap();
        run(
            &data_dir,
            &cfg,
            TxCmd::Show {
                id: id.clone(),
                json: false,
            },
        )
        .unwrap();
        run(
            &data_dir,
            &cfg,
            TxCmd::Undo {
                id: None,
                last: Some(1),
                session: None,
                path: None,
                force: false,
                json: false,
            },
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "before\n");

        run(
            &data_dir,
            &cfg,
            TxCmd::Prune {
                max_entries: Some(0),
                max_bytes: None,
                max_age_days: None,
                json: false,
            },
        )
        .unwrap();
        assert!(
            store
                .list(&ListFilter {
                    include_undone: true,
                    ..Default::default()
                })
                .unwrap()
                .is_empty()
        );
    }
}
