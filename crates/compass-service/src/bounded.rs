use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub struct Bounded {
    name: &'static str,
    patience: Duration,
    asking: AtomicBool,
}

impl Bounded {
    pub const fn new(name: &'static str, patience: Duration) -> Self {
        Self {
            name,
            patience,
            asking: AtomicBool::new(false),
        }
    }

    pub fn ask<T: Default + Send + 'static>(
        &'static self,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        if self.asking.swap(true, Ordering::AcqRel) {
            return T::default();
        }
        let (answer, answered) = mpsc::channel();
        let worker = thread::Builder::new()
            .name(self.name.into())
            .spawn(move || {
                let found = look();
                self.asking.store(false, Ordering::Release);
                let _ = answer.send(found);
            });
        if worker.is_err() {
            self.asking.store(false, Ordering::Release);
        }
        answered.recv_timeout(self.patience).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
