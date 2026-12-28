use crate::answer::Answer;
use crate::appearance::Appearance;
use crate::index_status::{DriveName, IndexStatus, Volume};
use crate::layout::{Surface, WindowView};
use crate::query_syntax::{FlagView, View};
use crate::search::{Row, SearchReply, ServiceReply, SettingRow};
use crate::season::Season;
use crate::settings::editor::{
    DesktopHotkey, FieldNote, RecordAnswer, RecordedHotkey, View as SettingsView, WindowKey,
    WindowKeys,
};
use crate::settings::{Edit, Field, ForcedTheme, Settings, Theme};
use crate::update::{CheckOutcome, UpdateSnapshot, UpdateStatus};
use compass_core::{Condition, Severity};
use compass_service::{Followed, VolumeState};
use ts_rs::{Config, TS};

pub const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/src/bindings.ts");
pub const UPDATE_VARIABLE: &str = "UPDATE_BINDINGS";

const HEADER: &str = "\
// Generated from the launcher's Rust payload types by the compass-ui test `bindings`: do not edit.
// To regenerate, on Windows: $env:UPDATE_BINDINGS = \"1\"; cargo test -p compass-ui bindings; Remove-Item Env:UPDATE_BINDINGS
";

pub fn render() -> String {
    let config = Config::new().with_large_int("number");
    let declarations = [
        Severity::decl(&config),
        Condition::decl(&config),
        SettingRow::decl(&config),
        Row::decl(&config),
        SearchReply::decl(&config),
        ServiceReply::decl(&config),
        FlagView::decl(&config),
        Answer::decl(&config),
        View::decl(&config),
        ForcedTheme::decl(&config),
        Season::decl(&config),
        Appearance::decl(&config),
        WindowView::decl(&config),
        Surface::decl(&config),
        Theme::decl(&config),
        Settings::decl(&config),
        Field::decl(&config),
        Edit::decl(&config),
        FieldNote::decl(&config),
        DesktopHotkey::decl(&config),
        SettingsView::decl(&config),
        RecordedHotkey::decl(&config),
        RecordAnswer::decl(&config),
        WindowKey::decl(&config),
        WindowKeys::decl(&config),
        VolumeState::decl(&config),
        Followed::decl(&config),
        Volume::decl(&config),
        IndexStatus::decl(&config),
        DriveName::decl(&config),
        UpdateStatus::decl(&config),
        UpdateSnapshot::decl(&config),
        CheckOutcome::decl(&config),
    ];
    let mut text = HEADER.to_owned();
    for declaration in declarations {
        text.push_str("\nexport ");
        text.push_str(&declaration);
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests;
