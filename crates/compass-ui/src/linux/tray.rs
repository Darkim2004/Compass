use super::update::Updates;
use super::{instance, ui_thread};
use crate::shell;
use crate::update::UpdateStatus;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use ksni::{MenuItem, OfflineReason, ToolTip};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use tauri::image::Image;
use tauri::AppHandle;
use zbus::blocking::fdo::DBusProxy;
use zbus::blocking::Connection;
use zbus::names::BusName;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const PICTURES: [&[u8]; 6] = [
    include_bytes!("../../icons/tray-16.png"),
    include_bytes!("../../icons/tray-22.png"),
    include_bytes!("../../icons/tray-24.png"),
    include_bytes!("../../icons/tray-32.png"),
    include_bytes!("../../icons/tray-44.png"),
    include_bytes!("../../icons/tray-64.png"),
];

static SHOWN: Mutex<Contents> = Mutex::new(Contents {
    hotkey: None,
    history: true,
    update: UpdateStatus::Idle,
});
static WAKE: OnceLock<SyncSender<()>> = OnceLock::new();
static IS_THERE: AtomicBool = AtomicBool::new(false);

struct Contents {
    hotkey: Option<String>,
    history: bool,
    update: UpdateStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Show,
    OpenSettings,
    ClearHistory,
    Update,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    action: Action,
    label: String,
    enabled: bool,
}

impl Contents {
    fn entries(&self) -> [Entry; 5] {
        let entry = |action, label: &str, enabled| Entry {
            action,
            // One underscore would mark the letter after it as the item's key.
            label: label.replace('_', "__"),
            enabled,
        };
        [
            entry(Action::Show, &self.with_hotkey("Show"), true),
            entry(Action::OpenSettings, "Open settings file", true),
            entry(Action::ClearHistory, "Clear history", self.history),
            entry(
                Action::Update,
                &self.update.label(),
                self.update.is_choosable(),
            ),
            entry(Action::Quit, "Quit", true),
        ]
    }

    fn with_hotkey(&self, text: &str) -> String {
        match &self.hotkey {
            Some(hotkey) => format!("{text} ({hotkey})"),
            None => text.to_owned(),
        }
    }
}

impl Action {
    fn carry_out(self, app: &AppHandle) {
        match self {
            Self::Show => instance::show(),
            Self::OpenSettings => in_background(app, shell::open_settings),
            Self::ClearHistory => in_background(app, |app| {
                if let Err(message) = shell::clear_history(app) {
                    instance::notify(&message);
                }
            }),
            Self::Update => in_background(app, Updates::choose),
            Self::Quit => instance::quit(),
        }
    }
}

fn in_background(app: &AppHandle, work: fn(&AppHandle)) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || work(&app));
}

fn shown() -> MutexGuard<'static, Contents> {
    SHOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn set_hotkey(hotkey: Option<String>) {
    shown().hotkey = hotkey;
    wake();
}

pub fn set_history(on: bool) {
    shown().history = on;
    wake();
}

pub fn set_update(update: UpdateStatus) {
    shown().update = update;
    wake();
}

fn wake() {
    if let Some(sender) = WAKE.get() {
        // One that waits already is enough: the contents are read after it.
        let _ = sender.try_send(());
    }
}

// Whether the tray has the icon now.
pub fn is_there() -> bool {
    IS_THERE.load(Ordering::SeqCst)
}

pub fn start(app: &AppHandle) {
    let (sender, wakes) = mpsc::sync_channel(1);
    let _ = WAKE.set(sender);
    let app = app.clone();
    let icon = Icon {
        chosen: Arc::new(move |action| action.carry_out(&app)),
    };
    let spawned = std::thread::Builder::new()
        .name("compass-tray".into())
        .spawn(move || {
            if let Err(error) = run(&icon, &wakes) {
                compass_log::info(&format!("tray: the desktop cannot be asked: {error}"));
            }
        });
    if let Err(error) = spawned {
        compass_log::warn(&format!("tray: no icon: {error}"));
    }
}

fn run(icon: &Icon, wakes: &Receiver<()>) -> zbus::Result<()> {
    let Some(bus) = instance::bus() else {
        return Ok(());
    };
    if let Some(handle) = appear(bus, icon)? {
        compass_log::info("tray: the icon is there");
        for () in wakes {
            handle.update(|_| {});
        }
    }
    Ok(())
}

// Waits for a tray, which may start later than Compass or never. ksni registers the icon before it
// follows the tray, and so misses one that takes over in between.
fn appear(bus: &Connection, icon: &Icon) -> zbus::Result<Option<Handle<Icon>>> {
    let names = DBusProxy::new(bus)?;
    let mut changes = names.receive_name_owner_changed_with_args(&[(0, WATCHER)])?;
    let watcher = BusName::try_from(WATCHER)?;
    let owner = || names.get_name_owner(watcher.clone()).ok();
    loop {
        if let Some(found) = owner() {
            IS_THERE.store(true, Ordering::SeqCst);
            match icon.clone().assume_sni_available(true).spawn() {
                Ok(handle) if owner().as_ref() == Some(&found) => return Ok(Some(handle)),
                Ok(handle) => handle.shutdown().wait(),
                Err(error) => compass_log::info(&format!("tray: no icon: {error}")),
            }
            IS_THERE.store(false, Ordering::SeqCst);
        }
        if changes.next().is_none() {
            return Ok(None);
        }
    }
}

#[derive(Clone)]
struct Icon {
    chosen: Arc<dyn Fn(Action) + Send + Sync>,
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        instance::NAME.to_owned()
    }

    fn title(&self) -> String {
        "Compass".to_owned()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        static ICONS: LazyLock<Vec<ksni::Icon>> = LazyLock::new(icons);
        ICONS.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: shown().with_hotkey("Compass"),
            ..ToolTip::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        end_launch();
        (self.chosen)(Action::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut menu: Vec<MenuItem<Self>> = shown().entries().into_iter().map(item).collect();
        menu.insert(menu.len() - 1, MenuItem::Separator);
        menu
    }

    fn watcher_online(&self) {
        IS_THERE.store(true, Ordering::SeqCst);
    }

    // The icon comes back with the tray.
    fn watcher_offline(&self, reason: OfflineReason) -> bool {
        IS_THERE.store(false, Ordering::SeqCst);
        if let OfflineReason::Error(error) = reason {
            compass_log::info(&format!("tray: the icon is not taken: {error}"));
        }
        true
    }
}

// GNOME's extension counts a click as the launch of a program, with a busy pointer until that ends.
fn end_launch() {
    let Some(launch) = ksni::current_xdg_activation_token() else {
        return;
    };
    ui_thread::later(move || {
        if let Some(display) = gtk::gdk::Display::default() {
            display.notify_startup_complete(&launch);
        }
    });
}

fn item(entry: Entry) -> MenuItem<Icon> {
    let action = entry.action;
    StandardItem {
        label: entry.label,
        enabled: entry.enabled,
        activate: Box::new(move |icon: &mut Icon| {
            end_launch();
            (icon.chosen)(action);
        }),
        ..StandardItem::default()
    }
    .into()
}

fn icons() -> Vec<ksni::Icon> {
    let read = |bytes| match Image::from_bytes(bytes) {
        Ok(image) => Some(picture(&image)),
        Err(error) => {
            compass_log::warn(&format!("tray: a picture of the icon is unusable: {error}"));
            None
        }
    };
    PICTURES.into_iter().filter_map(read).collect()
}

fn picture(image: &Image) -> ksni::Icon {
    let mut data = image.rgba().to_vec();
    for pixel in data.as_chunks_mut::<4>().0 {
        // From red, green, blue, alpha to alpha first.
        pixel.rotate_right(1);
    }
    ksni::Icon {
        width: image.width() as i32,
        height: image.height() as i32,
        data,
    }
}

#[cfg(test)]
mod tests;
