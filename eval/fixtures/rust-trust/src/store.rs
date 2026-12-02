use std::collections::HashMap;

/// Minimal key-value store with an intentional `panic!()` lookup hazard.
#[derive(Debug, Default)]
pub struct KvStore {
    inner: HashMap<String, String>,
}

impl KvStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&mut self, k: impl Into<String>, v: impl Into<String>) {
        self.inner.insert(k.into(), v.into());
    }

    pub fn get_or_panic(&self, k: &str) -> &str {
        match self.inner.get(k) {
            Some(v) => v.as_str(),
            None => panic!("missing key: {k}"),
        }
    }
}
