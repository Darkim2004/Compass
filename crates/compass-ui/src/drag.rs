use crate::{catalog, windows_settings};

const BUSY: &str = "Wait for the current drop to finish.";

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Dropped,
    Kept,
    Failed(String),
}

#[derive(Clone, Copy, Debug)]
pub struct Ticket {
    press: u64,
    epoch: u64,
}

impl Ticket {
    pub fn epoch(self) -> u64 {
        self.epoch
    }
}

#[derive(Default)]
pub struct Presses {
    pub running: bool,
    latest: u64,
    cancelled: u64,
    epoch: u64,
}

impl Presses {
    // None for a press that was superseded or cancelled: nothing to say.
    pub fn admit(&mut self, press: u64) -> Result<Option<Ticket>, String> {
        if press <= self.latest || press <= self.cancelled {
            return Ok(None);
        }
        // Seen even when refused, so that it cannot start once the drop ends.
        self.latest = press;
        if self.running {
            return Err(BUSY.into());
        }
        Ok(Some(Ticket {
            press,
            epoch: self.epoch,
        }))
    }

    // A cancellation can arrive before the drag it is for.
    pub fn cancel(&mut self, press: u64) {
        self.cancelled = self.cancelled.max(press);
    }

    pub fn invalidate(&mut self) {
        self.epoch += 1;
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn is_current(&self, ticket: Ticket) -> bool {
        !self.running
            && ticket.press == self.latest
            && ticket.press > self.cancelled
            && ticket.epoch == self.epoch
    }
}

pub fn draggable(path: &str) -> bool {
    !catalog::is_app(path) && windows_settings::id_of(path).is_none()
}

#[cfg(test)]
mod tests;
