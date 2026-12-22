//! A job publishes one result and coalesces progress into atomic counters.
//! Dropping the receiver cancels the work and isolates any late result.
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::thread;

use crossbeam_queue::ArrayQueue;

#[derive(Default)]
pub struct Progress {
    cancelled: AtomicBool,
    pub items: AtomicU64,
    pub total: AtomicU64,
    pub bytes: AtomicU64,
    pub verified: AtomicU64,
    pub verifying: AtomicBool,
    pub sorting: AtomicBool,
}

impl Progress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }

    pub fn check(&self) -> io::Result<()> {
        if self.cancelled() {
            Err(io::Error::other("Cancelled"))
        } else {
            Ok(())
        }
    }
}

pub struct Job<T: Send + 'static> {
    pub progress: Arc<Progress>,
    delivered: bool,
    result: Arc<ArrayQueue<io::Result<T>>>,
}

impl<T: Send + 'static> Job<T> {
    pub fn start(work: impl FnOnce(&Progress) -> io::Result<T> + Send + 'static) -> Self {
        let job = Self {
            progress: Arc::default(),
            delivered: false,
            result: Arc::new(ArrayQueue::new(1)),
        };
        let progress = Arc::clone(&job.progress);
        let result = Arc::clone(&job.result);
        let worker = thread::Builder::new().spawn(move || {
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&progress)))
                    .unwrap_or_else(|_| Err(io::Error::other("Worker stopped unexpectedly")));
            let _ = result.push(outcome);
        });
        if let Err(error) = worker {
            let _ = job.result.push(Err(error));
        }
        job
    }

    pub fn poll(slot: &mut Option<Self>) -> Option<io::Result<T>> {
        let job = slot.as_mut()?;
        let outcome = job.result.pop()?;
        job.delivered = true;
        *slot = None;
        Some(outcome)
    }
}

impl<T: Send + 'static> Drop for Job<T> {
    fn drop(&mut self) {
        if self.delivered {
            return;
        }
        self.progress.cancel();
        if let Some(value) = self.result.pop() {
            retire(value);
        }
    }
}

// Replacing a large snapshot can release hundreds of thousands of path
// allocations. Give that work to one recycler, including abandoned results.
pub fn retire<T: Send + 'static>(value: T) {
    use crossbeam_queue::SegQueue;
    use std::sync::OnceLock;
    static DISCARDS: SegQueue<Box<dyn Send>> = SegQueue::new();
    static RECYCLER: OnceLock<Option<thread::Thread>> = OnceLock::new();
    let worker = RECYCLER.get_or_init(|| {
        thread::Builder::new()
            .name("wims-recycler".into())
            .spawn(|| {
                loop {
                    while let Some(value) = DISCARDS.pop() {
                        drop(value);
                    }
                    thread::park();
                }
            })
            .ok()
            .map(|handle| handle.thread().clone())
    });
    if let Some(worker) = worker {
        DISCARDS.push(Box::new(value));
        worker.unpark();
    }
}
