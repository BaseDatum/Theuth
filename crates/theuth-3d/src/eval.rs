//! Bounded async evaluation worker: semaphore, per-session token bucket,
//! `spawn_blocking`, `catch_unwind`, wall-clock timeout and zombie cap (design §3.3).

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use artifact::ArtifactActor;
use kameo::actor::ActorRef;
use parking_lot::Mutex;
use runtime::SessionId;
use tokio::sync::Semaphore;

use crate::backend::{
    CpuRenderOpts, Dialect, EvalOpts, EvalOutput, FormaKernel, Format, Kernel, KernelError,
};
use crate::limits::{CONCURRENT_WAIT_MS, Limits, ThreeDConfig};
use crate::scene::Model;

/// Per-session token bucket state.
#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f64,
    last_refill: Instant,
}

impl Bucket {
    fn new(burst: u32) -> Self {
        Self {
            tokens: f64::from(burst),
            last_refill: Instant::now(),
        }
    }

    fn take(&mut self, evals_per_min: u32, burst: u32) -> bool {
        let now = Instant::now();
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        let rate_per_sec = f64::from(evals_per_min) / 60.0;
        self.tokens = (self.tokens + elapsed * rate_per_sec).min(f64::from(burst));
        self.last_refill = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

const TASK_RUNNING: u8 = 0;
const TASK_ABANDONED: u8 = 1;
const TASK_DONE: u8 = 2;

/// Decrements the zombie counter if an abandoned blocking eval eventually finishes.
struct ZombieGuard {
    state: Arc<AtomicU8>,
    zombies: Arc<AtomicUsize>,
}

impl Drop for ZombieGuard {
    fn drop(&mut self) {
        if self
            .state
            .compare_exchange(TASK_RUNNING, TASK_DONE, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            // Timeout already incremented `zombies` and transitioned RUNNING -> ABANDONED.
            self.zombies.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Engine-wide 3D facade holding the configured [`Kernel`], limits, concurrency
/// semaphore, zombie tracker, and per-session rate limiter.
pub struct ThreeD {
    kernel: Arc<dyn Kernel>,
    limits: Limits,
    semaphore: Arc<Semaphore>,
    zombies: Arc<AtomicUsize>,
    buckets: Mutex<HashMap<SessionId, Bucket>>,
    artifact_actor: Option<ActorRef<ArtifactActor>>,
}

impl ThreeD {
    /// Construct a [`ThreeD`] engine backed by [`FormaKernel`] from `cfg`.
    pub fn new(cfg: &ThreeDConfig) -> Self {
        Self::with_kernel(Arc::new(FormaKernel::new()), Limits::from_config(cfg))
    }

    /// Construct a [`ThreeD`] engine with an explicit [`Kernel`] implementation and [`Limits`].
    pub fn with_kernel(kernel: Arc<dyn Kernel>, limits: Limits) -> Self {
        let concurrent = limits.concurrent.max(1);
        Self {
            kernel,
            limits,
            semaphore: Arc::new(Semaphore::new(concurrent)),
            zombies: Arc::new(AtomicUsize::new(0)),
            buckets: Mutex::new(HashMap::new()),
            artifact_actor: None,
        }
    }

    /// Attach an explicit [`ArtifactActor`] (primarily for isolated tests).
    pub fn with_artifact_actor(mut self, actor: ActorRef<ArtifactActor>) -> Self {
        self.artifact_actor = Some(actor);
        self
    }

    /// Explicitly attached [`ArtifactActor`], if any.
    pub fn artifact_actor(&self) -> Option<ActorRef<ArtifactActor>> {
        self.artifact_actor.clone()
    }

    /// Effective clamped limits.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Underlying kernel reference.
    pub fn kernel(&self) -> &Arc<dyn Kernel> {
        &self.kernel
    }

    /// Current number of abandoned (still-running timed-out) evaluations.
    pub fn zombie_count(&self) -> usize {
        self.zombies.load(Ordering::Acquire)
    }

    /// Check rate limit for `session`.
    fn check_rate_limit(&self, session: SessionId) -> Result<(), KernelError> {
        let mut map = self.buckets.lock();
        let bucket = map
            .entry(session)
            .or_insert_with(|| Bucket::new(self.limits.eval_burst));
        if bucket.take(self.limits.evals_per_min, self.limits.eval_burst) {
            Ok(())
        } else {
            Err(KernelError::Refused(format!(
                "slow down: {} evals/min limit reached for this session",
                self.limits.evals_per_min
            )))
        }
    }

    /// Check the zombie cap before admitting a new blocking eval.
    fn check_zombies(&self) -> Result<(), KernelError> {
        let current = self.zombies.load(Ordering::Acquire);
        if current >= self.limits.max_zombies {
            return Err(KernelError::Refused(format!(
                "{current} eval(s) are still running; wait or raise agent.three_d.max_zombies ({})",
                self.limits.max_zombies
            )));
        }
        Ok(())
    }

    /// Evaluate a script inside the bounded worker.
    ///
    /// Enforces: enabled check, zombie cap, per-session token bucket, engine
    /// concurrency semaphore, `spawn_blocking` + `catch_unwind`, and wall-clock timeout.
    pub async fn eval_script(
        &self,
        session: SessionId,
        src: String,
        dialect: Dialect,
        mut opts: EvalOpts,
    ) -> Result<EvalOutput, KernelError> {
        if !self.limits.enabled {
            return Err(KernelError::Refused(
                "3D subsystem is disabled (agent.three_d.enabled = false)".into(),
            ));
        }
        self.check_zombies()?;
        self.check_rate_limit(session)?;

        // Clamp caller opts to configured limits.
        if opts.max_statements == 0 || opts.max_statements > self.limits.max_statements {
            opts.max_statements = self.limits.max_statements;
        }
        if opts.max_faces_per_part == 0 || opts.max_faces_per_part > self.limits.max_faces_per_part
        {
            opts.max_faces_per_part = self.limits.max_faces_per_part;
        }

        let _permit = tokio::time::timeout(
            Duration::from_millis(CONCURRENT_WAIT_MS),
            Arc::clone(&self.semaphore).acquire_owned(),
        )
        .await
        .map_err(|_| {
            KernelError::Refused(format!(
                "eval queue busy: {} concurrent eval(s) active for more than {} s",
                self.limits.concurrent,
                CONCURRENT_WAIT_MS / 1000
            ))
        })?
        .map_err(|_| KernelError::Failed("eval semaphore closed".into()))?;

        // Re-check zombies after waiting in queue.
        self.check_zombies()?;

        let kernel = Arc::clone(&self.kernel);
        let task_state = Arc::new(AtomicU8::new(TASK_RUNNING));
        let state_for_task = Arc::clone(&task_state);
        let zombies_for_task = Arc::clone(&self.zombies);

        let eval_timeout = Duration::from_millis(self.limits.eval_ms);
        let worker_deadline = Instant::now() + eval_timeout;
        opts.deadline = Some(match opts.deadline {
            Some(d) => d.min(worker_deadline),
            None => worker_deadline,
        });

        let handle = tokio::task::spawn_blocking(move || {
            let _guard = ZombieGuard {
                state: state_for_task,
                zombies: zombies_for_task,
            };
            match catch_unwind(AssertUnwindSafe(|| {
                kernel.eval_observed(&src, dialect, &opts)
            })) {
                Ok(res) => res,
                Err(payload) => Err(KernelError::Panic(format!(
                    "forma panicked: {}",
                    panic_message(payload)
                ))),
            }
        });

        match tokio::time::timeout(eval_timeout, handle).await {
            Ok(Ok(result)) => result,
            Ok(Err(join_err)) => Err(KernelError::Panic(format!(
                "forma worker task failed: {join_err}"
            ))),
            Err(_elapsed) => {
                // Increment before CAS so `ZombieGuard::drop` can never underflow.
                self.zombies.fetch_add(1, Ordering::AcqRel);
                if task_state
                    .compare_exchange(
                        TASK_RUNNING,
                        TASK_ABANDONED,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_err()
                {
                    // Blocking task finished right before timeout claimed it.
                    self.zombies.fetch_sub(1, Ordering::AcqRel);
                }
                Err(KernelError::Abandoned)
            }
        }
    }

    /// Export a [`Model`] on the blocking pool with `catch_unwind` and size cap enforcement.
    pub async fn export_model(&self, model: Model, format: Format) -> Result<Vec<u8>, KernelError> {
        let kernel = Arc::clone(&self.kernel);
        let max_glb = self.limits.glb_max_bytes;
        let bytes = tokio::task::spawn_blocking(move || {
            match catch_unwind(AssertUnwindSafe(|| kernel.export(&model, format))) {
                Ok(res) => res,
                Err(payload) => Err(KernelError::Panic(format!(
                    "forma export panicked: {}",
                    panic_message(payload)
                ))),
            }
        })
        .await
        .map_err(|e| KernelError::Panic(format!("export worker failed: {e}")))??;

        if format == Format::Glb && bytes.len() as u64 > max_glb {
            return Err(KernelError::Refused(format!(
                "reduce faces: {} > {} (agent.three_d.glb_max_bytes)",
                platform::fmt::bytes(bytes.len() as u64),
                platform::fmt::bytes(max_glb)
            )));
        }
        Ok(bytes)
    }

    /// Render a [`Model`] via the CPU renderer on the blocking pool with `catch_unwind` and PNG cap.
    pub async fn render_model_cpu(
        &self,
        model: Model,
        opts: CpuRenderOpts,
    ) -> Result<Vec<u8>, KernelError> {
        let kernel = Arc::clone(&self.kernel);
        let max_png = self.limits.png_max_bytes;
        let bytes = tokio::task::spawn_blocking(move || {
            match catch_unwind(AssertUnwindSafe(|| kernel.render_cpu(&model, &opts))) {
                Ok(res) => res,
                Err(payload) => Err(KernelError::Panic(format!(
                    "forma render panicked: {}",
                    panic_message(payload)
                ))),
            }
        })
        .await
        .map_err(|e| KernelError::Panic(format!("render worker failed: {e}")))??;

        if bytes.len() as u64 > max_png {
            return Err(KernelError::Refused(format!(
                "rendered PNG is {}, exceeding agent.three_d.png_max_bytes ({})",
                platform::fmt::bytes(bytes.len() as u64),
                platform::fmt::bytes(max_png)
            )));
        }
        Ok(bytes)
    }

    /// Import an existing mesh blob (`.glb`, `.stl`, `.obj`) into a [`Model`] on the blocking pool.
    pub async fn import_model(&self, bytes: Vec<u8>, ext: String) -> Result<Model, KernelError> {
        let kernel = Arc::clone(&self.kernel);
        tokio::task::spawn_blocking(move || {
            match catch_unwind(AssertUnwindSafe(|| kernel.import(&bytes, &ext))) {
                Ok(res) => res,
                Err(payload) => Err(KernelError::Panic(format!(
                    "forma import panicked: {}",
                    panic_message(payload)
                ))),
            }
        })
        .await
        .map_err(|e| KernelError::Panic(format!("import worker failed: {e}")))?
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}
