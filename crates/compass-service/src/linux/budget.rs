use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const MAXIMUM: &str = "/proc/sys/fs/inotify/max_user_watches";
const SHARE_PERCENT: usize = 80;
const USUAL_MAXIMUM: usize = 524_288;

#[derive(Default)]
pub(super) struct Budget {
    pub(super) used: AtomicUsize,
    #[cfg(test)]
    pub(super) allowed: Option<usize>,
}

pub(super) struct Share {
    budget: Arc<Budget>,
    maximum: Option<usize>,
    allowed: usize,
    taken: usize,
}

impl Share {
    pub(super) fn of(budget: &Arc<Budget>) -> Self {
        let maximum = std::fs::read_to_string(MAXIMUM)
            .ok()
            .and_then(|text| text.trim().parse::<usize>().ok());
        let allowed = maximum.map_or(usize::MAX, |maximum| maximum / 100 * SHARE_PERCENT);
        #[cfg(test)]
        let allowed = budget.allowed.unwrap_or(allowed);
        Self {
            budget: Arc::clone(budget),
            maximum,
            allowed,
            taken: 0,
        }
    }

    pub(super) fn take(&mut self) -> bool {
        let taken = self.budget.used.fetch_add(1, Ordering::Relaxed) < self.allowed;
        if taken {
            self.taken += 1;
        } else {
            self.budget.used.fetch_sub(1, Ordering::Relaxed);
        }
        taken
    }

    pub(super) fn give_back(&mut self) {
        self.taken -= 1;
        self.budget.used.fetch_sub(1, Ordering::Relaxed);
    }

    pub(super) fn exhausted(&self) -> String {
        self.explained(&format!(
            "there are more folders than Compass may watch, {} in all, {SHARE_PERCENT}% of",
            self.allowed
        ))
    }

    pub(super) fn refused(&self) -> String {
        self.explained("the system gives this account no more watches, up to")
    }

    fn explained(&self, why: &str) -> String {
        let maximum = self.maximum.unwrap_or_default();
        let larger = maximum.saturating_mul(2).max(USUAL_MAXIMUM);
        format!(
            "{why} fs.inotify.max_user_watches ({maximum}); changes are found by the scan every \
             15 minutes. To raise it: sudo sysctl fs.inotify.max_user_watches={larger}, and the \
             same line in /etc/sysctl.d/ to keep it"
        )
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.taken, Ordering::Relaxed);
    }
}
