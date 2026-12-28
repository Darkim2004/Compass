use super::instance;
use crate::shell::log_once;
use anyhow::{Context, Result};
use compass_log::Recurring;
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use zbus::blocking::Connection;
use zbus::fdo;

const NAME: &str = "org.kde.KWin";
const PATH: &str = "/KWin";
const PATIENCE: Duration = Duration::from_millis(100);

static ANSWER: Mutex<Recurring> = Mutex::new(Recurring::new());

// The name of the monitor in use. None on a desktop that is not KWin's.
pub fn active_output() -> Option<String> {
    let bus = instance::bus()?;
    let (output, outcome) = match ask_in_time(bus) {
        Ok(output) => (output, Ok(())),
        Err(error) => (None, Err(format!("{error:#}"))),
    };
    log_once(&ANSWER, "KWin does not tell the monitor in use", outcome);
    output
}

// On a thread of its own, since nothing else bounds the wait for the bus.
fn ask_in_time(bus: &'static Connection) -> Result<Option<String>> {
    let (answer, result) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("compass-kwin".into())
        .spawn(move || {
            let _ = answer.send(ask(bus));
        })
        .context("cannot start a thread")?;
    match result.recv_timeout(PATIENCE).context("no answer")? {
        Ok(output) => Ok(Some(output)),
        Err(fdo::Error::ServiceUnknown(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn ask(bus: &Connection) -> fdo::Result<String> {
    let answer = bus.call_method(Some(NAME), PATH, Some(NAME), "activeOutputName", &())?;
    Ok(answer.body().deserialize()?)
}
