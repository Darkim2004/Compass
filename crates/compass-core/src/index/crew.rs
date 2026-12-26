use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

const MOST_THREADS: usize = 4;

const PATIENCE: Duration = Duration::from_millis(1);

// Whoever asks holds the index meanwhile, and the scanner waits.
const GIVE_UP: Duration = Duration::from_secs(10);

const BLOCK: usize = 4096;

const LEAST_LEFT: usize = 8 * BLOCK;

static BUSY: AtomicUsize = AtomicUsize::new(0);

pub(super) struct Crew<'b> {
    busy: &'b AtomicUsize,
    helpers: usize,
    pub(super) patience: Duration,
    pub(super) give_up: Duration,
    pub(super) block: usize,
    pub(super) least_left: usize,
}

impl Crew<'static> {
    pub(super) fn of_machine() -> &'static Self {
        static CREW: OnceLock<Crew<'static>> = OnceLock::new();
        CREW.get_or_init(|| {
            let processors = std::thread::available_parallelism().map_or(1, usize::from);
            Self {
                busy: &BUSY,
                helpers: helpers_on(processors),
                patience: PATIENCE,
                give_up: GIVE_UP,
                block: BLOCK,
                least_left: LEAST_LEFT,
            }
        })
    }
}

impl<'b> Crew<'b> {
    #[cfg(test)]
    pub(super) fn eager(busy: &'b AtomicUsize, helpers: usize) -> Self {
        Self {
            busy,
            helpers,
            patience: Duration::ZERO,
            give_up: GIVE_UP,
            block: 7,
            least_left: 1,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.helpers == 0
    }

    pub(super) fn hire(&self) -> Hired<'b> {
        let busy = self.busy.fetch_max(self.helpers, Ordering::Relaxed);
        Hired {
            busy: self.busy,
            count: self.helpers.saturating_sub(busy),
        }
    }
}

fn helpers_on(processors: usize) -> usize {
    (processors / 2).clamp(1, MOST_THREADS) - 1
}

pub(super) struct Hired<'b> {
    busy: &'b AtomicUsize,
    pub(super) count: usize,
}

impl Drop for Hired<'_> {
    fn drop(&mut self) {
        self.busy.fetch_sub(self.count, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;
