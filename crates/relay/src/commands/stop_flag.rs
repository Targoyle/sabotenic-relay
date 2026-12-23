use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::signal::wait_for_stop_request;

#[derive(Debug, Clone, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub fn raised_by_signal() -> io::Result<Self> {
        let flag = Self::default();
        let raised = flag.clone();
        std::thread::Builder::new()
            .name("signal".to_owned())
            .spawn(move || {
                if wait_for_stop_request().is_ok() {
                    raised.raise();
                }
            })?;
        Ok(flag)
    }

    pub fn raise(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_raised(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
