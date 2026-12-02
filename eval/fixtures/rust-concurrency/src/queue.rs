use std::sync::Mutex;

/// Account bucket with an ID used to order locks consistently.
pub struct AccountBucket {
    pub id: u64,
    balance: Mutex<i64>,
}

impl AccountBucket {
    pub fn new(id: u64, initial: i64) -> Self {
        Self {
            id,
            balance: Mutex::new(initial),
        }
    }

    pub fn balance(&self) -> i64 {
        *self.balance.lock().unwrap()
    }

    /// Deliberately locks `from` then `to` without ID ordering (deadlock risk on opposite transfers).
    pub fn transfer(from: &Self, to: &Self, amount: i64) {
        if from.id == to.id {
            return;
        }
        let mut src = from.balance.lock().unwrap();
        let mut dst = to.balance.lock().unwrap();
        *src -= amount;
        *dst += amount;
    }
}
