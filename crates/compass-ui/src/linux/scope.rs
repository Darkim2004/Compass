use super::instance;
use anyhow::{Context, Result};
use gtk::gio::{prelude::*, AppLaunchContext};
use gtk::glib::{Variant, VariantDict};
use zbus::zvariant::Value;

const SYSTEMD: &str = "org.freedesktop.systemd1";

// What stays in the launcher's own unit is ended with it where systemd ends a unit as a whole.
pub fn give_to_launched(context: &impl IsA<AppLaunchContext>) {
    context.connect_launched(|_, entry, launched| {
        let Some(pid) = pid_of(launched) else {
            return;
        };
        let name = unit_name(&entry.id().unwrap_or_default(), pid);
        let started = std::thread::Builder::new()
            .name("compass-scope".into())
            .spawn(move || {
                if let Err(error) = start(&name, pid) {
                    compass_log::info(&format!("{name} cannot be started: {error:#}"));
                }
            });
        if let Err(error) = started {
            compass_log::warn(&format!("cannot start a thread: {error}"));
        }
    });
}

// None for a program that the session bus started, which has a unit already.
fn pid_of(launched: &Variant) -> Option<u32> {
    let pid = VariantDict::new(Some(launched)).lookup::<i32>("pid");
    u32::try_from(pid.ok()??).ok().filter(|pid| *pid != 0)
}

fn start(name: &str, pid: u32) -> Result<()> {
    let bus = instance::bus().context("no session bus")?;
    let properties = vec![
        ("PIDs", Value::from(vec![pid])),
        ("CollectMode", Value::from("inactive-or-failed")),
    ];
    let auxiliary: Vec<(&str, Vec<(&str, Value)>)> = Vec::new();
    bus.call_method(
        Some(SYSTEMD),
        "/org/freedesktop/systemd1",
        Some("org.freedesktop.systemd1.Manager"),
        "StartTransientUnit",
        &(name, "fail", properties, auxiliary),
    )?;
    Ok(())
}

fn unit_name(id: &str, pid: u32) -> String {
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    let escaped: String = id
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'_' => char::from(byte).to_string(),
            _ => format!("\\x{byte:02x}"),
        })
        .collect();
    format!("app-compass-{escaped}-{pid}.scope")
}

#[cfg(test)]
mod tests;
