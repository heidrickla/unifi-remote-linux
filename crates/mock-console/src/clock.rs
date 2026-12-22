use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The time both sides go by. A set clock stands still until a test moves it.
#[derive(Clone, Debug)]
pub struct Clock(Arc<Source>);

#[derive(Debug)]
enum Source {
    Set(Mutex<Duration>),
    Real(Instant),
}

/// 2027-01-01, where a set clock starts.
const START_MS: i64 = 1_798_761_600_000;

impl Clock {
    pub fn set() -> Self {
        Self(Arc::new(Source::Set(Mutex::default())))
    }

    pub fn real() -> Self {
        Self(Arc::new(Source::Real(Instant::now())))
    }

    /// Moves a set clock on. A real one goes by itself.
    pub fn advance(&self, by: Duration) {
        if let Source::Set(since) = &*self.0 {
            *since.lock().unwrap_or_else(PoisonError::into_inner) += by;
        }
    }

    pub fn uptime(&self) -> Duration {
        match &*self.0 {
            Source::Set(since) => *since.lock().unwrap_or_else(PoisonError::into_inner),
            Source::Real(start) => start.elapsed(),
        }
    }

    pub fn wall_ms(&self) -> i64 {
        let ms = |time: Duration| i64::try_from(time.as_millis()).unwrap_or(i64::MAX);
        match &*self.0 {
            Source::Set(_) => START_MS + ms(self.uptime()),
            Source::Real(_) => ms(SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()),
        }
    }
}
