use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub fn unix_now() -> u64 {
    since_epoch().as_secs()
}

fn unix_millis_now() -> u64 {
    u64::try_from(since_epoch().as_millis()).unwrap_or(u64::MAX)
}

#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> u64 + Send + Sync>);

impl Clock {
    pub fn of_system() -> Self {
        Self(Arc::new(unix_millis_now))
    }

    #[cfg(test)]
    pub fn showing(millis: Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self(Arc::new(move || {
            millis.load(std::sync::atomic::Ordering::Relaxed)
        }))
    }

    pub fn unix_millis(&self) -> u64 {
        let Self(read) = self;
        read()
    }
}

impl Debug for Clock {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Clock").field(&self.unix_millis()).finish()
    }
}
