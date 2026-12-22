use crate::{platform, Status, VolumeState};
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Response, Unopened};

pub fn settle_search(response: &mut Response) {
    settle_search_with(response, platform::google_drives);
}

pub fn settle_status(status: &mut Status) {
    settle_status_with(status, platform::google_drives);
}

fn settle_search_with(response: &mut Response, google: impl FnOnce(Vec<String>) -> Vec<bool>) {
    let unopened = response.unopened.take();
    let recognised = leave_out(
        unopened,
        &mut response.complete,
        &mut response.conditions,
        google,
    );
    if !recognised.is_empty() {
        response.warnings = messages(&response.conditions);
    }
}

fn settle_status_with(status: &mut Status, google: impl FnOnce(Vec<String>) -> Vec<bool>) {
    let unopened = status.unopened.take();
    let recognised = leave_out(
        unopened,
        &mut status.complete,
        &mut status.conditions,
        google,
    );
    if recognised.is_empty() {
        return;
    }
    let keys: Vec<String> = recognised
        .iter()
        .map(|path| path_identity_key(path))
        .collect();
    for volume in &mut status.volumes {
        if keys.contains(&path_identity_key(&volume.path)) {
            volume.state = VolumeState::Unsupported;
        }
    }
    status
        .conditions
        .extend(recognised.into_iter().map(|drive| {
            Condition::info(
                code::SCAN_DRIVE_UNSUPPORTED,
                format!(
                "Google Drive ({drive}) is not indexed: only the account that uses it can open it"
            ),
            )
            .with_path(drive)
        }));
    status.warnings = messages(&status.conditions);
}

fn leave_out(
    unopened: Option<Unopened>,
    complete: &mut bool,
    conditions: &mut Vec<Condition>,
    google: impl FnOnce(Vec<String>) -> Vec<bool>,
) -> Vec<String> {
    let Some(unopened) = unopened else {
        return Vec::new();
    };
    let offered = unopened.drives.len();
    let answers = google(
        unopened
            .drives
            .iter()
            .map(|drive| drive.device.clone())
            .collect(),
    );
    let recognised: Vec<String> = unopened
        .drives
        .into_iter()
        .zip(answers)
        .filter(|(_, google)| *google)
        .map(|(drive, _)| drive.path)
        .collect();
    if recognised.is_empty() {
        return recognised;
    }
    let keys: Vec<String> = recognised
        .iter()
        .map(|path| path_identity_key(path))
        .collect();
    conditions.retain(|condition| {
        let of_the_drive =
            [code::SCAN_DRIVE_UNREADABLE, code::WATCH_UNAVAILABLE].contains(&&*condition.code);
        let path = condition.path.as_deref().map(path_identity_key);
        !(of_the_drive && path.is_some_and(|path| keys.contains(&path)))
    });
    if recognised.len() == offered {
        *complete = unopened.complete_without;
    }
    recognised
}

fn messages(conditions: &[Condition]) -> Vec<String> {
    conditions
        .iter()
        .map(|condition| condition.message.clone())
        .collect()
}

#[cfg(test)]
mod tests;
