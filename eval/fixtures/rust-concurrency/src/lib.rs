pub mod counter;
pub mod queue;
pub mod worker;

#[cfg(test)]
mod tests {
    use crate::counter::MetricsCounter;
    use crate::queue::AccountBucket;
    use crate::worker::run_batch;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn counter_tracks_single_thread_increment() {
        let c = MetricsCounter::new();
        c.inc();
        assert_eq!(c.get(), 1);
    }

    #[test]
    fn account_transfer_preserves_total() {
        let a = Arc::new(AccountBucket::new(1, 100));
        let b = Arc::new(AccountBucket::new(2, 100));
        let a2 = Arc::clone(&a);
        let b2 = Arc::clone(&b);
        let h = thread::spawn(move || AccountBucket::transfer(&a2, &b2, 10));
        AccountBucket::transfer(&a, &b, 5);
        h.join().unwrap();
        assert_eq!(a.balance() + b.balance(), 200);
    }

    #[test]
    fn batch_executes_jobs() {
        let sum = run_batch(vec![1, 2, 3, 4]);
        assert_eq!(sum, 10);
    }
}
