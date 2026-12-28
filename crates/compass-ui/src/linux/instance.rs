use super::quit;
use crate::shell;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tauri::AppHandle;
use zbus::blocking::{connection, Connection};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::{OwnedValue, Value};

// The name of the desktop entry too, without its extension.
pub const NAME: &str = "dev.compass.launcher";
pub const PATH: &str = "/dev/compass/launcher";
const INTERFACE: &str = "org.freedesktop.Application";
pub const TOGGLE: &str = "toggle";
const QUIT: &str = "quit";
const HIDDEN_ARGUMENT: &str = "--hidden";
const PATIENCE: Duration = Duration::from_secs(5);

static BUS: OnceLock<Connection> = OnceLock::new();
static INBOX: Mutex<Inbox> = Mutex::new(Inbox {
    app: None,
    waiting: None,
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Show,
    Toggle,
    Quit,
}

impl Command {
    fn from_arguments(arguments: impl Iterator<Item = String>) -> Option<Self> {
        let mut command = Some(Self::Show);
        for argument in arguments {
            match argument.as_str() {
                HIDDEN_ARGUMENT => command = None,
                "--toggle" => command = Some(Self::Toggle),
                "--quit" => command = Some(Self::Quit),
                _ => {}
            }
        }
        command
    }

    // What to do of two commands that wait for the page: nothing is shown yet, so
    // a toggle shows, and leaving comes before anything else.
    fn after(self, waiting: Option<Self>) -> Self {
        match (waiting, self) {
            (Some(Self::Quit), _) | (_, Self::Quit) => Self::Quit,
            _ => Self::Show,
        }
    }

    fn carry_out(self, app: &AppHandle) {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || match self {
            Self::Show => shell::show(&handle),
            Self::Toggle => shell::on_desktop_hotkey(&handle),
            Self::Quit => quit::ask(&handle),
        });
    }
}

struct Inbox {
    app: Option<AppHandle>,
    waiting: Option<Command>,
}

impl Inbox {
    fn keep(&mut self, command: Command) {
        self.waiting = Some(command.after(self.waiting));
    }
}

fn inbox() -> MutexGuard<'static, Inbox> {
    INBOX.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn toggle() {
    put(Command::Toggle);
}

pub fn show() {
    put(Command::Show);
}

pub fn quit() {
    put(Command::Quit);
}

fn put(command: Command) {
    let mut inbox = inbox();
    match inbox.app.clone() {
        Some(app) => {
            drop(inbox);
            command.carry_out(&app);
        }
        None => inbox.keep(command),
    }
}

pub fn open(app: &AppHandle) {
    let mut inbox = inbox();
    let first = inbox.app.replace(app.clone()).is_none();
    let waiting = inbox.waiting.take();
    drop(inbox);
    if first {
        compass_log::info("window: the page is ready");
    }
    if let Some(command) = waiting {
        command.carry_out(app);
    }
}

struct Application;

type PlatformData = HashMap<String, OwnedValue>;

#[zbus::interface(name = "org.freedesktop.Application")]
impl Application {
    fn activate(&self, _platform_data: PlatformData) {
        put(Command::Show);
    }

    fn open(&self, _uris: Vec<String>, _platform_data: PlatformData) {
        put(Command::Show);
    }

    fn activate_action(
        &self,
        action_name: &str,
        _parameter: Vec<OwnedValue>,
        _platform_data: PlatformData,
    ) -> zbus::fdo::Result<()> {
        match action_name {
            TOGGLE => put(Command::Toggle),
            QUIT => put(Command::Quit),
            other => {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "{other} is not an action of Compass"
                )))
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    First,
    PassedOn,
}

pub fn claim(arguments: impl Iterator<Item = String>) -> Result<Claim> {
    let command = Command::from_arguments(arguments);
    // Served before the name is asked for: a call may come as soon as it is held.
    let bus = connection::Builder::session()
        .and_then(|builder| builder.serve_at(PATH, Application))
        .and_then(|builder| builder.method_timeout(PATIENCE).build())
        .context("the launcher needs the session's D-Bus")?;
    if !is_first(&bus)? {
        if let Some(command) = command {
            pass_on(&bus, command).context("the Compass that is running does not answer")?;
        }
        return Ok(Claim::PassedOn);
    }
    if command == Some(Command::Quit) {
        return Ok(Claim::PassedOn);
    }
    // Others may have asked for something since the name was given.
    if let Some(command) = command {
        inbox().keep(command);
    }
    let _ = BUS.set(bus);
    Ok(Claim::First)
}

fn is_first(bus: &Connection) -> Result<bool> {
    match bus.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into()) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(true),
        Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => Ok(false),
        Err(zbus::Error::NameTaken) => Ok(false),
        Err(error) => Err(error).context("ask for the launcher's name on D-Bus"),
    }
}

fn pass_on(bus: &Connection, command: Command) -> zbus::Result<()> {
    let platform_data: HashMap<&str, Value> = HashMap::new();
    let action = match command {
        Command::Show => {
            let call = (platform_data,);
            bus.call_method(Some(NAME), PATH, Some(INTERFACE), "Activate", &call)?;
            return Ok(());
        }
        Command::Toggle => TOGGLE,
        Command::Quit => QUIT,
    };
    let call = (action, Vec::<Value>::new(), platform_data);
    bus.call_method(Some(NAME), PATH, Some(INTERFACE), "ActivateAction", &call)?;
    Ok(())
}

// Without the name, the bus starts the program that is installed now, and that one shows its bar.
pub fn start_again() -> Result<()> {
    let bus = bus().context("there is no session bus")?;
    bus.release_name(NAME)?;
    let Err(error) = pass_on(bus, Command::Show) else {
        return Ok(());
    };
    // One that was only slow to answer has the name by now.
    if is_first(bus)? {
        return Err(error).context("it does not answer");
    }
    Ok(())
}

pub fn bus() -> Option<&'static Connection> {
    BUS.get()
}

pub fn notify(message: &str) {
    let message = message.to_owned();
    let spawned = std::thread::Builder::new()
        .name("compass-notify".into())
        .spawn(move || {
            if let Err(error) = send_notification(&message) {
                compass_log::warn(&format!("a notification cannot be shown: {error}"));
            }
        });
    if let Err(error) = spawned {
        compass_log::warn(&format!("a notification cannot be shown: {error}"));
    }
}

fn send_notification(message: &str) -> zbus::Result<()> {
    const SERVICE: &str = "org.freedesktop.Notifications";
    const EXPIRES_AS_USUAL: i32 = -1;
    let Some(bus) = bus() else {
        return Ok(());
    };
    let hints = HashMap::from([("desktop-entry", Value::from(NAME))]);
    let actions: Vec<&str> = Vec::new();
    bus.call_method(
        Some(SERVICE),
        "/org/freedesktop/Notifications",
        Some(SERVICE),
        "Notify",
        &(
            "Compass",
            0u32,
            NAME,
            "Compass",
            message.replace('&', "&amp;").replace('<', "&lt;"),
            actions,
            hints,
            EXPIRES_AS_USUAL,
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
