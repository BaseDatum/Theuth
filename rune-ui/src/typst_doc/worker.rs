//! Dedicated off-UI-thread worker for Typst document RPCs and disk file I/O.
//!
//! All network RPC calls (`typst_doc_open`, `typst_doc_update`, `typst_doc_save`,
//! `typst_doc_jump`, `typst_doc_close`, `typst_export`, `typst_compile`) and local `.typ`
//! file reads/writes/stats execute on a background thread using [`crate::rpc::BlockingRpc`],
//! never blocking the Rune UI thread.
//!
//! A [`TypstBackend`] trait abstracts the RPC + filesystem boundary so unit tests can inject a
//! deterministic mock backend (mirroring `crates/desktop/ui/src/components/typst/doc.test.ts`).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::SystemTime;

use rune::Waker;

use crate::rpc::BlockingRpc;
use crate::typst_doc::session::ExportFormat;
use crate::wire::{methods, types};

/// Lightweight filesystem fingerprint for detecting external edits to `DocTarget::Path`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
}

impl FileStamp {
    pub fn of_path(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}

/// Result of a save operation (either an engine artifact version or a local file write).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedOutcome {
    Artifact {
        artifact: String,
        version: u32,
    },
    Path {
        stamp: Option<FileStamp>,
    },
}

/// Commands dispatched from `TypstDoc` (UI thread) to the background worker thread.
#[derive(Debug)]
pub enum WorkerCmd {
    OpenArtifact {
        generation: u64,
        artifact: String,
    },
    OpenPath {
        generation: u64,
        path: PathBuf,
    },
    UpdateSession {
        generation: u64,
        session: String,
        source: String,
    },
    CompileSource {
        generation: u64,
        source: String,
    },
    SaveSession {
        generation: u64,
        session: String,
        saved_source: String,
    },
    SavePath {
        generation: u64,
        path: PathBuf,
        saved_source: String,
    },
    Export {
        generation: u64,
        session: Option<String>,
        source: Option<String>,
        format: ExportFormat,
        page: Option<usize>,
        dest: Option<PathBuf>,
    },
    JumpFromClick {
        generation: u64,
        source_rev: u64,
        session: String,
        page: usize,
        x_pt: f32,
        y_pt: f32,
    },
    PollPathChange {
        generation: u64,
        path: PathBuf,
        known_stamp: Option<FileStamp>,
    },
    CloseSession {
        session: String,
    },
    Shutdown,
}

/// Events posted by the background worker back to `TypstDoc::poll` on the UI thread.
#[derive(Debug)]
pub enum WorkerEvent {
    OpenedArtifact {
        generation: u64,
        result: Result<types::TypstDocOpened, String>,
    },
    OpenedPath {
        generation: u64,
        path: PathBuf,
        result: Result<OpenedPathPayload, String>,
    },
    Updated {
        generation: u64,
        result: Result<types::CompileOutput, String>,
    },
    Saved {
        generation: u64,
        saved_source: String,
        result: Result<SavedOutcome, String>,
    },
    Exported {
        generation: u64,
        format: ExportFormat,
        dest: Option<PathBuf>,
        result: Result<types::TypstExported, String>,
    },
    Jumped {
        generation: u64,
        source_rev: u64,
        page: usize,
        x_pt: f32,
        y_pt: f32,
        result: Result<Option<types::TypstJump>, String>,
    },
    ExternalPathChanged {
        generation: u64,
        path: PathBuf,
        source: String,
        stamp: Option<FileStamp>,
    },
    PathPollUnchanged {
        generation: u64,
    },
}

#[derive(Debug)]
pub struct OpenedPathPayload {
    pub source: String,
    pub stamp: Option<FileStamp>,
    pub compile: Result<types::CompileOutput, String>,
}

/// Transport + filesystem boundary executed exclusively on the background worker thread.
pub trait TypstBackend: Send + 'static {
    fn open_artifact(&mut self, artifact: &str) -> Result<types::TypstDocOpened, String>;
    fn update_session(&mut self, session: &str, source: &str) -> Result<types::CompileOutput, String>;
    fn save_session(&mut self, session: &str) -> Result<types::TypstDocSaved, String>;
    fn jump_session(
        &mut self,
        session: &str,
        page: u32,
        x_pt: f64,
        y_pt: f64,
    ) -> Result<Option<types::TypstJump>, String>;
    fn close_session(&mut self, session: &str);
    fn compile_source(&mut self, source: &str) -> Result<types::CompileOutput, String>;
    fn export(
        &mut self,
        session: Option<String>,
        source: Option<String>,
        format: types::TypstExportFormat,
        page: Option<u32>,
        scale: Option<f32>,
    ) -> Result<types::TypstExported, String>;

    fn read_path(&mut self, path: &Path) -> Result<(String, Option<FileStamp>), String> {
        let source = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let stamp = FileStamp::of_path(path);
        Ok((source, stamp))
    }

    fn write_path(&mut self, path: &Path, source: &str) -> Result<Option<FileStamp>, String> {
        std::fs::write(path, source)
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        Ok(FileStamp::of_path(path))
    }

    fn stat_path(&mut self, path: &Path) -> Option<FileStamp> {
        FileStamp::of_path(path)
    }

    fn copy_export_to_dest(
        &mut self,
        exported: &types::TypstExported,
        dest: &Path,
    ) -> Result<(), String> {
        let Some(first) = exported.paths.first() else {
            return Err("export produced no files".to_owned());
        };
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::copy(first, dest)
            .map(|_| ())
            .map_err(|e| format!("copy export to {}: {e}", dest.display()))
    }
}

/// Production backend talking to the local theuth engine over [`BlockingRpc`].
///
/// Connects lazily on the worker thread and retries once automatically if a cached WebSocket
/// drops between calls.
pub struct EngineRpcBackend {
    client: Option<BlockingRpc>,
}

impl EngineRpcBackend {
    pub fn new() -> Self {
        Self { client: None }
    }

    fn call_with_reconnect<M>(&mut self, params: M::Params) -> Result<M::Result, String>
    where
        M: crate::wire::Method,
        M::Params: Clone,
    {
        if self.client.is_none() {
            self.client = Some(
                BlockingRpc::connect_local(Some("rune-typst".to_owned()))
                    .map_err(|e| e.message)?,
            );
        }

        let first = self
            .client
            .as_mut()
            .expect("client initialized")
            .call::<M>(params.clone());

        match first {
            Ok(res) => Ok(res),
            Err(err) if err.is_transport() => {
                if let Some(mut old) = self.client.take() {
                    old.close();
                }
                let mut fresh = BlockingRpc::connect_local(Some("rune-typst".to_owned()))
                    .map_err(|e| e.message)?;
                let retry = fresh.call::<M>(params).map_err(|e| e.message);
                if retry.is_ok() {
                    self.client = Some(fresh);
                } else {
                    fresh.close();
                }
                retry
            }
            Err(err) => Err(err.message),
        }
    }
}

impl Default for EngineRpcBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EngineRpcBackend {
    fn drop(&mut self) {
        if let Some(mut c) = self.client.take() {
            c.close();
        }
    }
}

impl TypstBackend for EngineRpcBackend {
    fn open_artifact(&mut self, artifact: &str) -> Result<types::TypstDocOpened, String> {
        // Paged documents compile unthemed (black on white paper, Design 250 §1),
        // matching `crates/desktop/ui/src/components/typst/rpc.ts` line 27.
        self.call_with_reconnect::<methods::TypstDocOpen>((artifact.to_owned(), None))
    }

    fn update_session(&mut self, session: &str, source: &str) -> Result<types::CompileOutput, String> {
        self.call_with_reconnect::<methods::TypstDocUpdate>((session.to_owned(), source.to_owned()))
    }

    fn save_session(&mut self, session: &str) -> Result<types::TypstDocSaved, String> {
        self.call_with_reconnect::<methods::TypstDocSave>((session.to_owned(),))
    }

    fn jump_session(
        &mut self,
        session: &str,
        page: u32,
        x_pt: f64,
        y_pt: f64,
    ) -> Result<Option<types::TypstJump>, String> {
        self.call_with_reconnect::<methods::TypstDocJump>((session.to_owned(), page, x_pt, y_pt))
    }

    fn close_session(&mut self, session: &str) {
        let _ = self.call_with_reconnect::<methods::TypstDocClose>((session.to_owned(),));
    }

    fn compile_source(&mut self, source: &str) -> Result<types::CompileOutput, String> {
        self.call_with_reconnect::<methods::TypstCompile>((
            source.to_owned(),
            types::Layout::Paged,
            None,
            None,
            None,
        ))
    }

    fn export(
        &mut self,
        session: Option<String>,
        source: Option<String>,
        format: types::TypstExportFormat,
        page: Option<u32>,
        scale: Option<f32>,
    ) -> Result<types::TypstExported, String> {
        self.call_with_reconnect::<methods::TypstExport>((session, source, format, page, scale))
    }
}

/// Handle to one background worker thread communicating over non-blocking `mpsc` channels.
pub struct TypstWorker {
    cmd_tx: Sender<WorkerCmd>,
    ev_rx: Receiver<WorkerEvent>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl TypstWorker {
    pub fn spawn<B: TypstBackend>(
        mut backend: B,
        initial_waker: Option<Waker>,
        global_waker: fn() -> Option<Waker>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<WorkerEvent>();
        let waker = Arc::new(Mutex::new(initial_waker));
        let worker_waker = Arc::clone(&waker);

        let _ = thread::Builder::new()
            .name("theuth-typst-doc".to_owned())
            .spawn(move || {
                let notify = || {
                    let local = worker_waker
                        .lock()
                        .ok()
                        .and_then(|g| g.clone());
                    if let Some(w) = local.or_else(global_waker) {
                        w();
                    }
                };

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        WorkerCmd::OpenArtifact {
                            generation,
                            artifact,
                        } => {
                            let result = backend.open_artifact(&artifact);
                            if ev_tx
                                .send(WorkerEvent::OpenedArtifact { generation, result })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::OpenPath { generation, path } => {
                            let result = backend.read_path(&path).map(|(source, stamp)| {
                                let compile = backend.compile_source(&source);
                                OpenedPathPayload {
                                    source,
                                    stamp,
                                    compile,
                                }
                            });
                            if ev_tx
                                .send(WorkerEvent::OpenedPath {
                                    generation,
                                    path,
                                    result,
                                })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::UpdateSession {
                            generation,
                            session,
                            source,
                        } => {
                            let result = backend.update_session(&session, &source);
                            if ev_tx
                                .send(WorkerEvent::Updated { generation, result })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::CompileSource { generation, source } => {
                            let result = backend.compile_source(&source);
                            if ev_tx
                                .send(WorkerEvent::Updated { generation, result })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::SaveSession {
                            generation,
                            session,
                            saved_source,
                        } => {
                            let result = backend.save_session(&session).map(|r| {
                                SavedOutcome::Artifact {
                                    artifact: r.artifact,
                                    version: r.version,
                                }
                            });
                            if ev_tx
                                .send(WorkerEvent::Saved {
                                    generation,
                                    saved_source,
                                    result,
                                })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::SavePath {
                            generation,
                            path,
                            saved_source,
                        } => {
                            let result = backend
                                .write_path(&path, &saved_source)
                                .map(|stamp| SavedOutcome::Path { stamp });
                            if ev_tx
                                .send(WorkerEvent::Saved {
                                    generation,
                                    saved_source,
                                    result,
                                })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::Export {
                            generation,
                            session,
                            source,
                            format,
                            page,
                            dest,
                        } => {
                            let wire_fmt = format.to_wire();
                            let page_u32 = match format {
                                ExportFormat::Pdf => None,
                                ExportFormat::Png | ExportFormat::Svg => {
                                    page.and_then(|p| u32::try_from(p).ok())
                                }
                            };
                            let result = backend
                                .export(session, source, wire_fmt, page_u32, None)
                                .and_then(|exported| {
                                    if let Some(dest_path) = dest.as_deref() {
                                        backend.copy_export_to_dest(&exported, dest_path)?;
                                    }
                                    Ok(exported)
                                });
                            if ev_tx
                                .send(WorkerEvent::Exported {
                                    generation,
                                    format,
                                    dest,
                                    result,
                                })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::JumpFromClick {
                            generation,
                            source_rev,
                            session,
                            page,
                            x_pt,
                            y_pt,
                        } => {
                            let page_u32 = u32::try_from(page).unwrap_or(u32::MAX);
                            let result = backend.jump_session(
                                &session,
                                page_u32,
                                f64::from(x_pt),
                                f64::from(y_pt),
                            );
                            if ev_tx
                                .send(WorkerEvent::Jumped {
                                    generation,
                                    source_rev,
                                    page,
                                    x_pt,
                                    y_pt,
                                    result,
                                })
                                .is_ok()
                            {
                                notify();
                            }
                        }
                        WorkerCmd::PollPathChange {
                            generation,
                            path,
                            known_stamp,
                        } => {
                            let current = backend.stat_path(&path);
                            if current.is_some()
                                && current != known_stamp
                                && let Ok((source, stamp)) = backend.read_path(&path)
                            {
                                if ev_tx
                                    .send(WorkerEvent::ExternalPathChanged {
                                        generation,
                                        path,
                                        source,
                                        stamp,
                                    })
                                    .is_ok()
                                {
                                    notify();
                                }
                            } else {
                                // Clear `in_flight_path_poll` on the next poll without waking the UI.
                                let _ = ev_tx.send(WorkerEvent::PathPollUnchanged { generation });
                            }
                        }
                        WorkerCmd::CloseSession { session } => {
                            backend.close_session(&session);
                        }
                        WorkerCmd::Shutdown => break,
                    }
                }
            });

        Self {
            cmd_tx,
            ev_rx,
            waker,
        }
    }

    pub fn send(&self, cmd: WorkerCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn try_recv(&self) -> Option<WorkerEvent> {
        self.ev_rx.try_recv().ok()
    }

    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut g) = self.waker.lock() {
            *g = Some(waker);
        }
    }

    pub fn has_local_waker(&self) -> bool {
        self.waker.lock().ok().is_some_and(|g| g.is_some())
    }
}

impl Drop for TypstWorker {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
    }
}
