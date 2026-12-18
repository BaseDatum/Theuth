//! Design 254 P6: the first isolate is built on the main thread *beside* the plugin starts, not before them.
//!
//! `t` used to build the browser's warm isolate and [`crate::init_platform`]'s first isolate on the main thread
//! before `Runtime::new` started any plugin (≈ 200 ms of a 450 ms start on an empty data dir). Both must still
//! come first among isolates and on the main thread (the first isolate built off it once segfaulted in
//! `InitializeBuiltinJSDispatchTable`; the browser's must precede js-runtime's, see `browser::warmup`). So `t`
//! now hands that work to [`defer_platform`], starts the plugins, and runs it on the main thread with
//! [`run_deferred_platform`] while they start; every isolate builder calls [`wait_platform`] first, which
//! blocks until the deferred work is done. Only the plugins that build an isolate wait; the rest do not.
//!
//! With nothing deferred (tests, standalone users of this crate) [`wait_platform`] returns at once and the
//! old behaviour holds: deno_core initialises V8 on the first runtime.
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::ThreadId;

type Job = Box<dyn FnOnce() + Send>;

enum State {
    /// Nothing deferred: isolate builders go straight ahead.
    Idle,
    /// The first-isolate work, waiting for the main thread.
    Deferred(Job),
    /// The main thread is running it.
    Running,
    /// Done: every isolate builder may go.
    Done,
}

struct Latch {
    state: Mutex<State>,
    done: Condvar,
}

fn latch() -> &'static Latch {
    static LATCH: OnceLock<Latch> = OnceLock::new();
    LATCH.get_or_init(|| Latch {
        state: Mutex::new(State::Idle),
        done: Condvar::new(),
    })
}

/// The thread that called [`defer_platform`]: the one that must run the job.
static OWNER: OnceLock<ThreadId> = OnceLock::new();

/// Defer the first-isolate work (`job`, e.g. the browser warmup isolate then [`crate::init_platform`]) to a
/// later [`run_deferred_platform`] on the calling thread, which must be the main thread. Isolate builders
/// on other threads wait for it in [`wait_platform`]. Call it once, before any plugin starts; a second call,
/// or one after the work ran, runs `job` at once instead.
pub fn defer_platform(job: impl FnOnce() + Send + 'static) {
    let l = latch();
    let mut state = l.state.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*state, State::Idle) && OWNER.set(std::thread::current().id()).is_ok() {
        *state = State::Deferred(Box::new(job));
        return;
    }
    drop(state);
    job();
}

/// Run the deferred first-isolate work now, on this (the main) thread, and release every waiter. A no-op
/// when nothing is deferred or it already ran.
pub fn run_deferred_platform() {
    let l = latch();
    let job = {
        let mut state = l.state.lock().unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(&mut *state, State::Running) {
            State::Deferred(job) => job,
            other => {
                *state = other;
                return;
            }
        }
    };
    // Released however the job ends: a panic here must not leave every isolate builder blocked forever.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            let l = latch();
            *l.state.lock().unwrap_or_else(|e| e.into_inner()) = State::Done;
            l.done.notify_all();
        }
    }
    let _release = Release;
    job();
}

/// Block until the deferred first-isolate work has run. Every isolate builder calls it before building one.
/// On the thread that deferred the work it runs the work itself (it would otherwise wait on itself); with
/// nothing deferred it returns at once.
pub fn wait_platform() {
    let l = latch();
    let mut state = l.state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        match *state {
            State::Idle | State::Done => return,
            State::Deferred(_) if OWNER.get() == Some(&std::thread::current().id()) => {
                drop(state);
                run_deferred_platform();
                return;
            }
            State::Deferred(_) | State::Running => {
                state = l.done.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

/// The deferred work has run, or nothing was deferred.
pub fn platform_ready() -> bool {
    matches!(
        *latch().state.lock().unwrap_or_else(|e| e.into_inner()),
        State::Idle | State::Done
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // One process-wide latch: the whole sequence is one test.
    #[test]
    fn builders_wait_for_the_main_thread_and_the_owner_never_deadlocks() {
        assert!(platform_ready());
        wait_platform(); // nothing deferred: no wait
        let ran = Arc::new(AtomicUsize::new(0));
        let r = ran.clone();
        defer_platform(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            r.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!platform_ready());
        let r = ran.clone();
        let builder = std::thread::spawn(move || {
            wait_platform();
            r.load(Ordering::SeqCst)
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
        // The owner (this thread) asking first runs the work itself instead of waiting on itself.
        wait_platform();
        assert_eq!(
            builder.join().unwrap(),
            1,
            "the builder went before the work ran"
        );
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert!(platform_ready());
        run_deferred_platform(); // already ran: no-op
        let late = Arc::new(AtomicUsize::new(0));
        let l2 = late.clone();
        defer_platform(move || {
            l2.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(late.load(Ordering::SeqCst), 1, "a late defer runs at once");
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }
}
