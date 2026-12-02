use std::sync::{Arc, Mutex};
use std::thread;

/// Runs numeric jobs across worker threads and returns their sum.
pub fn run_batch(jobs: Vec<i64>) -> i64 {
    let total = Arc::new(Mutex::new(0i64));
    let mut handles = Vec::new();
    for job in jobs {
        let acc = Arc::clone(&total);
        handles.push(thread::spawn(move || {
            let mut guard = acc.lock().unwrap();
            *guard += job;
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let result = *total.lock().unwrap();
    result
}
