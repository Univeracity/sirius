use std::collections::HashMap;

/// Intentional repair fixture: missing Hash+Eq bounds and overlapping mutable borrows.
pub struct SimpleCache<K, V> {
    entries: HashMap<K, V>,
}

impl<K, V> SimpleCache<K, V> {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn insert_if_absent(&mut self, key: K, value: V) -> Option<&V> {
        if !self.entries.contains_key(&key) {
            self.entries.insert(key, value);
        }
        self.entries.get(&key)
    }
}
