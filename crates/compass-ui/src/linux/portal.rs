use super::{instance, tray};
use crate::settings::editor::DesktopHotkey;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use zbus::blocking::{connection, Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{
    DeserializeDict, DynamicType, ObjectPath, OwnedObjectPath, OwnedValue, Type, Value,
};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.portal.Request";
const REGISTRY: &str = "org.freedesktop.host.portal.Registry";
const GRANTED: u32 = 0;
// Always the same: KDE keeps the keys under it when it does not know which program asks.
const SESSION: &str = "compass";
const PROPOSED: &str = "LOGO+ALT+space";

static STATE: Mutex<Option<DesktopHotkey>> = Mutex::new(None);

type Options<'a> = HashMap<&'a str, Value<'a>>;
type Shortcuts = Vec<(String, Shortcut)>;

#[derive(Debug, Default, DeserializeDict, Type)]
#[zvariant(signature = "dict")]
struct Shortcut {
    trigger_description: Option<String>,
}

#[derive(Debug, Default, DeserializeDict, Type)]
#[zvariant(signature = "dict")]
struct Results {
    session_handle: Option<String>,
    shortcuts: Option<Shortcuts>,
}

fn state() -> MutexGuard<'static, Option<DesktopHotkey>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn hotkey() -> Option<DesktopHotkey> {
    state().clone()
}

fn set(hotkey: DesktopHotkey) {
    tray::set_hotkey(match &hotkey {
        DesktopHotkey::Keys(keys) => Some(keys.clone()),
        _ => None,
    });
    *state() = Some(hotkey);
}

// The desktop asks the user, the first time, and keeps the keys and the answer.
pub fn ask() {
    if std::env::var("KDE_SESSION_VERSION").is_ok_and(|version| version == "5") {
        // Its half of the portal never gets the request, and opens the system's settings instead.
        set(DesktopHotkey::Unsupported);
        return;
    }
    set(DesktopHotkey::NoKeys);
    let started = std::thread::Builder::new()
        .name("compass-portal".into())
        .spawn(|| {
            if let Err(error) = listen() {
                compass_log::info(&format!("hotkey: the desktop assigns none: {error}"));
                set(DesktopHotkey::Unsupported);
            }
        });
    if let Err(error) = started {
        compass_log::warn(&format!("hotkey: the desktop cannot be asked: {error}"));
    }
}

fn listen() -> zbus::Result<()> {
    // The desktop knows a program by its connection, from the first call on.
    let bus = connection::Builder::session()?.build()?;
    let mut messages = MessageIterator::from(&bus);
    let program = (instance::NAME, Options::new());
    if let Err(error) = bus.call_method(Some(DESKTOP), PATH, Some(REGISTRY), "Register", &program) {
        compass_log::info(&format!(
            "hotkey: the desktop may not know that Compass asks: {error}"
        ));
    }
    let session = open_session(&bus, &mut messages)?;
    let proposed = Options::from([
        ("description", Value::from("Show or hide Compass")),
        ("preferred_trigger", Value::from(PROPOSED)),
    ]);
    let wanted = [(instance::TOGGLE, proposed)];
    let request = (&session, wanted.as_slice(), "", Options::new());
    let (_, results) = asked(&bus, &mut messages, "BindShortcuts", &request)?;
    // Refused now, it may still be given keys in the desktop's settings.
    assigned(given(results.shortcuts.unwrap_or_default()));
    for message in messages {
        let message = message?;
        let header = message.header();
        if header.message_type() != MessageType::Signal
            || header.interface().is_none_or(|name| name != SHORTCUTS)
        {
            continue;
        }
        match header.member().map(|name| name.as_str()) {
            Some("Activated") => {
                let body = message.body();
                let (_, shortcut, ..): (ObjectPath, String, u64, HashMap<String, OwnedValue>) =
                    body.deserialize()?;
                if shortcut == instance::TOGGLE {
                    instance::toggle();
                }
            }
            Some("ShortcutsChanged") => {
                let body = message.body();
                let (_, shortcuts): (ObjectPath, Shortcuts) = body.deserialize()?;
                assigned(given(shortcuts));
            }
            _ => {}
        }
    }
    Ok(())
}

fn open_session(bus: &Connection, messages: &mut MessageIterator) -> zbus::Result<OwnedObjectPath> {
    let options = Options::from([("session_handle_token", Value::from(SESSION))]);
    let (answer, results) = asked(bus, messages, "CreateSession", &(options,))?;
    let session = results.session_handle.filter(|_| answer == GRANTED);
    let session =
        session.ok_or_else(|| zbus::Error::Failure(format!("no session, answer {answer}")))?;
    Ok(OwnedObjectPath::try_from(session)?)
}

// The portal answers a call with a signal of the request that the call began.
fn asked<B>(
    bus: &Connection,
    messages: &mut MessageIterator,
    method: &str,
    body: &B,
) -> zbus::Result<(u32, Results)>
where
    B: Serialize + DynamicType,
{
    let begun = bus.call_method(Some(DESKTOP), PATH, Some(SHORTCUTS), method, body)?;
    let request: OwnedObjectPath = begun.body().deserialize()?;
    for message in messages {
        let message = message?;
        let header = message.header();
        if header.message_type() == MessageType::Signal
            && header.interface().is_some_and(|name| name == REQUEST)
            && header.path().is_some_and(|path| *path == *request)
        {
            return message.body().deserialize();
        }
    }
    Err(zbus::Error::Failure("the session's D-Bus is gone".into()))
}

fn assigned(hotkey: DesktopHotkey) {
    match &hotkey {
        DesktopHotkey::Keys(keys) => {
            compass_log::info(&format!("hotkey {keys}, given by the desktop"))
        }
        _ => compass_log::info("hotkey: the desktop gave no keys"),
    }
    set(hotkey);
}

fn given(shortcuts: Shortcuts) -> DesktopHotkey {
    shortcuts
        .into_iter()
        .find(|(id, _)| id == instance::TOGGLE)
        .and_then(|(_, shortcut)| shortcut.trigger_description)
        .filter(|keys| !keys.trim().is_empty())
        .map_or(DesktopHotkey::NoKeys, DesktopHotkey::Keys)
}

#[cfg(test)]
mod tests;
