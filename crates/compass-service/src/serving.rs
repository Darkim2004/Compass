use crate::log::{self, Recurring};
use crate::platform::{CHANNEL, REBUILDER};
use crate::protocol::{read_request, write_reply};
use crate::scanner::{ScanSignal, ScanTrigger};
use crate::state::{SharedState, Viewer};
use crate::{Reply, Request};
use anyhow::{anyhow, Result};
use compass_core::{Account, Severity, Way};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

pub(crate) const CLIENT_PATIENCE: Duration = Duration::from_secs(30);

// An account that sees only what it could open.
#[cfg_attr(windows, allow(dead_code))] // Every account of Windows sees all.
pub(crate) struct Limited {
    pub(crate) account: Account,
    pub(crate) ways_to: fn(&Account, &[PathBuf]) -> Vec<Way>,
}

impl Limited {
    // The folders are read with the state unlocked.
    fn viewer(self, shared: &SharedState) -> Result<Viewer> {
        let roots = shared
            .read()
            .map_err(|_| anyhow!("service state lock poisoned"))?
            .roots();
        let ways = (self.ways_to)(&self.account, &roots);
        Ok(Viewer::new(self.account, ways))
    }
}

pub(crate) fn serve_client<S: Read + Write>(
    mut stream: S,
    shared: SharedState,
    scan_tx: ScanSignal,
    limited: Option<Limited>,
    may_rebuild: impl FnOnce(&S) -> Result<bool>,
) -> Result<()> {
    let request = match read_request(&mut stream)? {
        Ok(request) => request,
        Err(rejection) => return write_reply(&mut stream, &rejection),
    };
    let viewer = || {
        let viewer = limited.map(|limited| limited.viewer(&shared));
        viewer.transpose()
    };
    let reply = match request {
        Request::Search(query) => {
            let viewer = viewer()?;
            let state = shared
                .read()
                .map_err(|_| anyhow!("service state lock poisoned"))?;
            match state.query_for(&query, viewer.as_ref()) {
                Ok(response) => Reply::Search(response),
                Err(err) => Reply::Error(format!("search failed: {err:#}")),
            }
        }
        Request::Status => {
            let viewer = viewer()?;
            let state = shared
                .read()
                .map_err(|_| anyhow!("service state lock poisoned"))?;
            Reply::Status(state.status_for(viewer.as_ref()))
        }
        Request::Rebuild => match may_rebuild(&stream) {
            Ok(true) => {
                log::info(&format!("rebuild requested by {REBUILDER}"));
                let _ = scan_tx.send(ScanTrigger::Full);
                Reply::Ack
            }
            Ok(false) => Reply::Error("administrator privileges are required".into()),
            Err(err) => Reply::Error(format!("unable to authorize rebuild: {err:#}")),
        },
    };
    write_reply(&mut stream, &reply)
}

pub(crate) fn listener_backoff(failures: &mut u32) {
    *failures = failures.saturating_add(1);
    thread::sleep(Duration::from_millis(50u64 << (*failures).min(5)));
}

#[derive(Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code))] // Only a pipe has instances to create.
pub(crate) enum Operation {
    CreateInstance,
    CreateSuccessor,
    AcceptClient,
    StartHandler,
}

pub(crate) struct ListenerReports {
    operations: [Recurring; 4],
}

impl ListenerReports {
    pub(crate) fn new() -> Self {
        Self {
            operations: [const { Recurring::new() }; 4],
        }
    }

    fn record(
        &mut self,
        operation: Operation,
        outcome: Result<(), String>,
    ) -> Option<(Severity, String)> {
        let (failure, recovery) = match operation {
            Operation::CreateInstance => {
                ("cannot create an instance", "can create instances again")
            }
            Operation::CreateSuccessor => (
                "cannot create the next instance while one waits",
                "can create the next instance again",
            ),
            Operation::AcceptClient => ("cannot accept a client", "can accept clients again"),
            Operation::StartHandler => (
                "cannot start a client handler",
                "can start client handlers again",
            ),
        };
        let recurring = &mut self.operations[operation as usize];
        match outcome {
            Err(error) => {
                let line = format!("{CHANNEL} listener: {failure}: {error}");
                recurring.failed(&line).then_some((Severity::Warning, line))
            }
            Ok(()) => recurring
                .recovered()
                .then(|| (Severity::Info, format!("{CHANNEL} listener: {recovery}"))),
        }
    }

    pub(crate) fn report(&mut self, operation: Operation, outcome: Result<(), String>) {
        if let Some((severity, line)) = self.record(operation, outcome) {
            log::write(severity, None, &line);
        }
    }
}

pub(crate) fn io_outcome<T>(result: &std::io::Result<T>, context: &str) -> Result<(), String> {
    match result {
        Ok(_) => Ok(()),
        Err(err) => Err(format!("{context}: {err}")),
    }
}

#[cfg(test)]
mod tests;
