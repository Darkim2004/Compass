use crate::platform::CHANNEL;
use crate::protocol::{read_reply_frames, write_request, NoReply};
use crate::{Reply, Request};
use anyhow::{anyhow, Result};
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

pub(crate) const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const CONNECT_PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug)]
pub(crate) enum Limit {
    Idle(Duration),
    Total { at: Instant, after: Duration },
}

impl Limit {
    pub(crate) fn total(after: Duration) -> Self {
        Limit::Total {
            at: Instant::now() + after,
            after,
        }
    }

    pub(crate) fn remaining(self) -> Duration {
        match self {
            Limit::Idle(idle) => idle,
            Limit::Total { at, .. } => at.saturating_duration_since(Instant::now()),
        }
    }

    pub(crate) fn expired(self) -> bool {
        matches!(self, Limit::Total { at, .. } if Instant::now() >= at)
    }

    fn named(self) -> Duration {
        match self {
            Limit::Idle(idle) => idle,
            Limit::Total { after, .. } => after,
        }
    }
}

pub(crate) fn converse(
    stream: &mut (impl Read + Write),
    request: &Request,
    limit: Limit,
) -> Result<Reply> {
    write_request(stream, request).map_err(|error| not_replying(error, limit, false))?;
    let reply = read_reply_frames(stream).map_err(|error| not_replying(error, limit, false))?;
    if limit.expired() {
        return Err(not_replying(
            anyhow!("the reply was complete only after the deadline"),
            limit,
            true,
        ));
    }
    Ok(reply)
}

pub(crate) fn not_replying(error: anyhow::Error, limit: Limit, timed_out: bool) -> anyhow::Error {
    let timed_out = timed_out
        || error.chain().any(|cause| {
            cause
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut)
        });
    if timed_out {
        error.context(NoReply(limit.named()))
    } else {
        error
    }
}

pub(crate) fn timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("no progress on the service {CHANNEL} in time"),
    )
}

#[cfg(test)]
mod tests;
