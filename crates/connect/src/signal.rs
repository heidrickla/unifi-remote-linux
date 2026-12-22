//! Something changed: a count that threads wait on.

use std::{
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub struct Signal {
    count: Mutex<u64>,
    raised: Condvar,
}

impl Signal {
    pub fn raise(&self) {
        *lock(&self.count) += 1;
        self.raised.notify_all();
    }

    pub fn now(&self) -> u64 {
        *lock(&self.count)
    }

    /// Waits until it was raised after `seen`, or for `limit`, and gives the count.
    pub fn wait(&self, seen: u64, limit: Duration) -> u64 {
        let count = lock(&self.count);
        let same = |count: &mut u64| *count == seen;
        let waited = self.raised.wait_timeout_while(count, limit, same);
        *waited.unwrap_or_else(PoisonError::into_inner).0
    }
}
