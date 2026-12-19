//! Compiles a pipeline state starts when it is made and does not wait for.
//!
//! Metal's `newRenderPipelineState` returns only once the pipeline is usable,
//! so a game makes its states where a stall is affordable, usually many in a
//! row while loading. Vulkan has no such contract: the driver compile for the
//! first draw state, and for each variant a previous launch drew, can run on
//! other cores while the game goes on making states. A draw which needs one
//! of them waits for those compiles to finish rather than starting its own, so
//! a variant is never compiled twice and a failed one is reported as before.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, LazyLock, Mutex};

/// Set to `0` to compile on the thread making the state, for a run measured
/// against one which does not.
const VARIABLE: &str = "ROSEMARY_METAL_ASYNC_PIPELINES";

/// Workers are capped because each is a driver compiler, which brings its own
/// threads and memory, and the game's own threads still need cores.
const MAX_WORKERS: usize = 4;

type Job = Box<dyn FnOnce() + Send>;

/// The compiles of one pipeline state which have started and not finished.
#[derive(Default)]
pub(crate) struct Ahead {
    running: Mutex<usize>,
    done: Condvar,
}

impl Ahead {
    /// Run `compile` on a worker, or here where there is none or it is off.
    pub(crate) fn start(&self, compile: impl FnOnce() + Send) {
        let Some(pool) = Pool::get() else {
            compile();
            return;
        };
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        let done = Finish(self as *const Self);
        let job: Box<dyn FnOnce() + Send + '_> = Box::new(move || {
            // Dropped last, so a panicking compile still releases its waiters.
            let done = done;
            compile();
            drop(done);
        });
        // SAFETY: the owner of `self` waits for `running` to reach zero before
        // it is freed, and so before anything `compile` borrows is.
        let job: Job = unsafe { std::mem::transmute(job) };
        if let Err(rejected) = pool.send(job) {
            // No worker is left to take it: run it here, which also finishes it.
            (rejected.0)();
        }
    }

    /// Block until every compile started so far has finished.
    pub(crate) fn wait(&self) {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        while *running != 0 {
            running = self.done.wait(running).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Marks one compile of an [`Ahead`] finished when dropped.
struct Finish(*const Ahead);

// SAFETY: `Ahead` is `Sync` and outlives the compile, see `start`.
unsafe impl Send for Finish {}

impl Drop for Finish {
    fn drop(&mut self) {
        // SAFETY: the owner is still waiting for this compile.
        let ahead = unsafe { &*self.0 };
        let mut running = ahead.running.lock().unwrap_or_else(|e| e.into_inner());
        *running -= 1;
        if *running == 0 {
            ahead.done.notify_all();
        }
    }
}

struct Pool(Sender<Job>);

impl Pool {
    fn get() -> Option<&'static Self> {
        static POOL: LazyLock<Option<Pool>> = LazyLock::new(Pool::spawn);
        if std::env::var_os(VARIABLE).is_some_and(|value| value == "0") {
            return None;
        }
        POOL.as_ref()
    }

    fn spawn() -> Option<Self> {
        let workers = std::thread::available_parallelism()
            .map_or(1, |cores| cores.get() / 2)
            .clamp(1, MAX_WORKERS);
        let (sender, receiver) = channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        let mut started = 0;
        for index in 0..workers {
            let receiver = receiver.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("metal:pipeline-compile-{index}"))
                .spawn(move || {
                    loop {
                        let job = receiver.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        match job {
                            Ok(job) => {
                                // A failed compile must not take a worker with it.
                                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                            }
                            Err(_) => return,
                        }
                    }
                });
            started += usize::from(spawned.is_ok());
        }
        (started > 0).then_some(Self(sender))
    }

    fn send(&self, job: Job) -> Result<(), std::sync::mpsc::SendError<Job>> {
        self.0.send(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn wait_returns_after_every_started_compile() {
        let ahead = Ahead::default();
        let count = Arc::new(AtomicUsize::new(0));
        for _ in 0..8 {
            let count = count.clone();
            ahead.start(move || {
                std::thread::sleep(std::time::Duration::from_millis(5));
                count.fetch_add(1, Ordering::SeqCst);
            });
        }
        ahead.wait();
        assert_eq!(count.load(Ordering::SeqCst), 8);
    }

    #[test]
    fn a_panicking_compile_releases_the_waiter_and_keeps_the_pool() {
        let ahead = Ahead::default();
        ahead.start(|| panic!("a driver compile died"));
        ahead.wait();
        let ran = Arc::new(AtomicUsize::new(0));
        let again = ran.clone();
        ahead.start(move || {
            again.fetch_add(1, Ordering::SeqCst);
        });
        ahead.wait();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }
}
