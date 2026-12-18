//! Guarded extraction into one directory: only [`safe_rel_path`] paths, regular files and directories, no
//! links, no writes through a symlink already under the root, no overwrite unless asked, total size and
//! entry caps, nested archives written as plain files (never opened).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{
    CopyBody, Entry, EntryKind, Kind, Limits, ReadSeek, Step, Visitor, is_cap_reached,
    safe_rel_path,
};

/// What [`extract`] may do.
#[derive(Clone, Debug)]
pub struct ExtractOptions {
    /// Members to extract: exact member paths or directory prefixes; empty = all.
    pub members: Vec<String>,
    /// Replace existing files (never a symlink or a directory).
    pub overwrite: bool,
    /// Most bytes written in total.
    pub max_total_bytes: u64,
    /// Most files and directories created.
    pub max_entries: u64,
    /// Decoder bounds.
    pub limits: Limits,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions {
            members: Vec::new(),
            overwrite: false,
            max_total_bytes: 1 << 30,
            max_entries: 10_000,
            limits: Limits::default(),
        }
    }
}

/// A member [`extract`] did not write, and why.
#[derive(Clone, Debug, Serialize)]
pub struct Skipped {
    /// Member path as stored.
    pub path: String,
    /// Why.
    pub reason: String,
}

/// What [`extract`] did.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ExtractReport {
    /// Member paths written as files, in archive order.
    pub written: Vec<String>,
    /// Directories created.
    pub dirs: u64,
    /// Members left out.
    pub skipped: Vec<Skipped>,
    /// Bytes written.
    pub total_bytes: u64,
    /// Why extraction stopped before the end (a cap), if it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
}

struct Extractor<'a> {
    root: PathBuf,
    opts: &'a ExtractOptions,
    report: ExtractReport,
    target: Option<PathBuf>,
}

impl Extractor<'_> {
    fn wanted(&self, path: &str) -> bool {
        let p = path.trim_start_matches("./").trim_end_matches('/');
        self.opts.members.is_empty()
            || self.opts.members.iter().any(|m| {
                let m = m.trim_start_matches("./").trim_end_matches('/');
                p == m || p.strip_prefix(m).is_some_and(|rest| rest.starts_with('/'))
            })
    }

    fn skip(&mut self, e: &Entry, reason: impl Into<String>) -> anyhow::Result<Step> {
        self.report.skipped.push(Skipped {
            path: e.path.clone(),
            reason: reason.into(),
        });
        Ok(Step::Skip)
    }

    /// Create every directory of `rel` under the root, refusing any existing component that is not a real
    /// directory (a symlink planted under the root must not redirect writes).
    fn make_dirs(&mut self, rel: &Path) -> io::Result<()> {
        let mut cur = self.root.clone();
        for c in rel.components() {
            cur.push(c);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} is not a directory", cur.display()),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&cur)?;
                    self.report.dirs += 1;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn entries_used(&self) -> u64 {
        self.report.written.len() as u64 + self.report.dirs
    }
}

impl Visitor for Extractor<'_> {
    fn entry(&mut self, e: &Entry) -> anyhow::Result<Step> {
        if !self.wanted(&e.path) {
            return Ok(Step::Skip);
        }
        if self.entries_used() >= self.opts.max_entries {
            self.report.stopped = Some(format!("entry cap of {} reached", self.opts.max_entries));
            return Ok(Step::Stop);
        }
        let Some(rel) = safe_rel_path(&e.path) else {
            return self.skip(e, "unsafe path (absolute or `..`): not written");
        };
        match e.kind {
            EntryKind::Symlink | EntryKind::Hardlink => {
                return self.skip(
                    e,
                    format!(
                        "link to {:?}: links are never extracted",
                        e.link.as_deref().unwrap_or("?")
                    ),
                );
            }
            EntryKind::Other => return self.skip(e, "not a regular file"),
            _ if e.encrypted => return self.skip(e, "encrypted; no password was given"),
            EntryKind::Dir => {
                if let Err(err) = self.make_dirs(&rel) {
                    return self.skip(e, err.to_string());
                }
                return Ok(Step::Skip);
            }
            EntryKind::File => {}
        }
        if self.report.total_bytes.saturating_add(e.size) > self.opts.max_total_bytes {
            self.report.stopped = Some(format!(
                "total size cap of {} bytes reached",
                self.opts.max_total_bytes
            ));
            return Ok(Step::Stop);
        }
        if let Some(parent) = rel.parent()
            && let Err(err) = self.make_dirs(parent)
        {
            return self.skip(e, err.to_string());
        }
        let target = self.root.join(&rel);
        match fs::symlink_metadata(&target) {
            Ok(m) if !m.file_type().is_file() => {
                return self.skip(e, "exists and is not a regular file");
            }
            Ok(_) if !self.opts.overwrite => {
                return self.skip(e, "exists (pass overwrite to replace)");
            }
            _ => {}
        }
        self.target = Some(target);
        Ok(Step::Read)
    }

    fn body(&mut self, e: &Entry, copy: &mut CopyBody<'_>) -> anyhow::Result<Step> {
        let Some(target) = self.target.take() else {
            return Ok(Step::Skip);
        };
        let mut o = OpenOptions::new();
        o.write(true);
        if self.opts.overwrite {
            o.create(true).truncate(true);
        } else {
            o.create_new(true);
        }
        let file = match o.open(&target) {
            Ok(f) => f,
            Err(err) => return self.skip(e, err.to_string()),
        };
        let room = self.opts.max_total_bytes - self.report.total_bytes;
        let mut w = Budget {
            file,
            room,
            written: 0,
        };
        let res = copy(&mut w);
        self.report.total_bytes += w.written;
        match res {
            Ok(_) => {
                self.report.written.push(e.path.clone());
                Ok(Step::Skip)
            }
            Err(err) if is_cap_reached(&err) => {
                drop(w);
                let _ = fs::remove_file(&target);
                self.report.stopped = Some(format!(
                    "total size cap of {} bytes reached inside {} (its header understated its size)",
                    self.opts.max_total_bytes, e.path
                ));
                Ok(Step::Stop)
            }
            Err(err) => {
                drop(w);
                let _ = fs::remove_file(&target);
                self.skip(e, err.to_string())
            }
        }
    }
}

/// A file writer that stops (with [`crate::CapReached`]) past `room` bytes.
struct Budget {
    file: fs::File,
    room: u64,
    written: u64,
}

impl Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written + buf.len() as u64 > self.room {
            return Err(io::Error::other(crate::CapReached));
        }
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Extract `src` (as `kind`) under `out_dir` (created if missing) within `opts`.
pub fn extract(
    src: &mut dyn ReadSeek,
    kind: Kind,
    out_dir: &Path,
    opts: &ExtractOptions,
) -> anyhow::Result<ExtractReport> {
    fs::create_dir_all(out_dir)?;
    let root = out_dir.canonicalize()?;
    let mut x = Extractor {
        root,
        opts,
        report: ExtractReport::default(),
        target: None,
    };
    crate::walk(src, kind, &opts.limits, &mut x)?;
    Ok(x.report)
}
