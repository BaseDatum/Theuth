//! Live document sessions (design doc 250 §2, §7): one persistent [`TsWorld`] per open document.
//!
//! An update swaps the main source in place (incremental reparse) and recompiles in the same
//! world, so comemo reuses everything the edit did not touch; sessions never evict the memo per
//! compile. Pages whose hash the client already received come back with `svg: ""`. Sessions idle
//! for 10 minutes are dropped on the next call; closing or dropping one runs a bounded
//! `comemo::evict`.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use typst::introspection::PagedPosition;
use typst::layout::{Abs, Point};
use typst_layout::PagedDocument;

use crate::world::TsWorld;
use crate::{CompileOutput, CompileRequest, EVICT_AGE, ExportFormat, cache_key, elapsed, run};

/// Sessions idle this long are dropped.
pub const IDLE: Duration = Duration::from_secs(10 * 60);

/// One open document.
pub struct DocSession {
    world: TsWorld,
    req: CompileRequest,
    doc: Option<PagedDocument>,
    /// Page hashes the client holds (the last successful output's).
    sent: HashSet<String>,
    touched: Instant,
    /// Caller's handle on what this document is (the artifact id for `.typ` artifacts).
    pub artifact: String,
}

impl DocSession {
    fn compile(&mut self, start: Instant) -> CompileOutput {
        let key = cache_key(&self.req);
        let sent = &self.sent;
        let (mut out, doc) = run(&self.world, key, |hash| sent.contains(hash));
        if let Some(doc) = doc {
            self.sent = out.pages.iter().map(|p| p.hash.clone()).collect();
            self.doc = Some(doc);
        }
        out.millis = elapsed(start);
        out
    }

    /// The current source text.
    pub fn source(&self) -> &str {
        &self.req.source
    }
}

/// All open sessions, process-wide.
#[derive(Default)]
pub struct DocSessions {
    map: Mutex<HashMap<String, Arc<Mutex<DocSession>>>>,
    next: AtomicU64,
}

/// The process-wide sessions.
pub fn sessions() -> &'static DocSessions {
    static SESSIONS: LazyLock<DocSessions> = LazyLock::new(DocSessions::default);
    &SESSIONS
}

impl DocSessions {
    /// Open `req` as a session tagged `artifact`; returns its id and the first full output.
    pub fn open(&self, req: CompileRequest, artifact: String) -> (String, CompileOutput) {
        self.sweep();
        let start = Instant::now();
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let id = format!("typ-{n:x}-{nanos:08x}");
        let mut session = DocSession {
            world: TsWorld::new(&req),
            req,
            doc: None,
            sent: HashSet::new(),
            touched: Instant::now(),
            artifact,
        };
        let out = session.compile(start);
        self.map
            .lock()
            .insert(id.clone(), Arc::new(Mutex::new(session)));
        (id, out)
    }

    fn get(&self, id: &str) -> anyhow::Result<Arc<Mutex<DocSession>>> {
        self.sweep();
        let session = self.map.lock().get(id).cloned().ok_or_else(|| {
            anyhow::anyhow!("no open typst session {id} (closed or idle > 10 min)")
        })?;
        session.lock().touched = Instant::now();
        Ok(session)
    }

    /// Replace the source and recompile; pages the client already has carry `svg: ""`.
    pub fn update(&self, id: &str, source: &str) -> anyhow::Result<CompileOutput> {
        let start = Instant::now();
        let session = self.get(id)?;
        let mut s = session.lock();
        s.req.source = source.to_owned();
        s.world.set_main(source);
        Ok(s.compile(start))
    }

    /// Recompile unchanged source (sibling files or packages changed) with full SVGs.
    pub fn refresh(&self, id: &str) -> anyhow::Result<CompileOutput> {
        let start = Instant::now();
        let session = self.get(id)?;
        let mut s = session.lock();
        s.world.reset();
        s.sent.clear();
        Ok(s.compile(start))
    }

    /// `(source, artifact)` of an open session.
    pub fn snapshot(&self, id: &str) -> anyhow::Result<(String, String)> {
        let session = self.get(id)?;
        let s = session.lock();
        Ok((s.req.source.clone(), s.artifact.clone()))
    }

    /// Re-point a session at another artifact id (after saving a new version).
    pub fn set_artifact(&self, id: &str, artifact: String) -> anyhow::Result<()> {
        self.get(id)?.lock().artifact = artifact;
        Ok(())
    }

    /// The 1-based `(line, col)` in the user's source under a click at `(x_pt, y_pt)` on 0-based
    /// `page` of the last successful compile; `None` when the click hits nothing of the source.
    pub fn jump(
        &self,
        id: &str,
        page: u32,
        x_pt: f64,
        y_pt: f64,
    ) -> anyhow::Result<Option<(u32, u32)>> {
        let session = self.get(id)?;
        let s = session.lock();
        let Some(doc) = &s.doc else { return Ok(None) };
        let Some(page) = NonZeroUsize::new(page as usize + 1) else {
            return Ok(None);
        };
        let position = PagedPosition {
            page,
            point: Point::new(Abs::pt(x_pt), Abs::pt(y_pt)),
        };
        let Some(typst_ide::Jump::File(file, offset)) =
            typst_ide::jump_from_click(&s.world, doc, &position)
        else {
            return Ok(None);
        };
        if file != s.world.main_id() {
            return Ok(None);
        }
        let lines = s.world.main_source().lines();
        let line = lines.byte_to_line(offset);
        let col = lines.byte_to_column(offset);
        Ok(line.zip(col).map(|(l, c)| {
            (
                u32::try_from(l + 1).unwrap_or(u32::MAX),
                u32::try_from(c + 1).unwrap_or(u32::MAX),
            )
        }))
    }

    /// Export the last successful compile.
    pub fn export(&self, id: &str, fmt: ExportFormat, scale: f32) -> anyhow::Result<Vec<Vec<u8>>> {
        let session = self.get(id)?;
        let s = session.lock();
        let doc = s
            .doc
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("the document has not compiled yet"))?;
        crate::export_doc(doc, fmt, scale)
    }

    /// Drop a session (no-op when unknown).
    pub fn close(&self, id: &str) {
        if self.map.lock().remove(id).is_some() {
            typst::comemo::evict(EVICT_AGE);
        }
        self.sweep();
    }

    /// Open sessions.
    pub fn len(&self) -> usize {
        self.map.lock().len()
    }

    /// No open sessions.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn sweep(&self) {
        let mut map = self.map.lock();
        let before = map.len();
        map.retain(|_, s| s.try_lock().is_none_or(|s| s.touched.elapsed() < IDLE));
        if map.len() < before {
            drop(map);
            typst::comemo::evict(EVICT_AGE);
        }
    }
}
