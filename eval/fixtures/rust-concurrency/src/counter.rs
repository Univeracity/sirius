use std::sync::atomic::{AtomicU64, Ordering};

/// Concurrent metrics counter (baseline uses non-atomic load+store in `inc` for eval tasks).
#[derive(Debug, Default)]
pub struct MetricsCounter {
    value: AtomicU64,
}

impl MetricsCounter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deliberately non-atomic read-modify-write for concurrency repair task.
    pub fn inc(&self) {
        let cur = self.value.load(Ordering::Relaxed);
        self.value.store(cur + 1, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.value.load(Ordering::SeqCst)
    }
}
