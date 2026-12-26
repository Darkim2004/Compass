use crate::settings;

fn installed_executable() -> Option<std::path::PathBuf> {
    let installed_in: Vec<std::path::PathBuf> = [
        std::env::var_os("ProgramFiles").map(std::path::PathBuf::from),
        std::env::var_os("LOCALAPPDATA").map(|local| std::path::Path::new(&local).join("Programs")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let executable = std::env::current_exe().ok()?;
    settings::is_installed(&executable, &installed_in).then_some(executable)
}

pub fn is_installed_copy() -> bool {
    installed_executable().is_some()
}

pub fn set(on: bool) -> Result<(), String> {
    let Some(executable) = installed_executable() else {
        return Ok(());
    };
    compass_service::startup::sync_current_user(&executable, on)
        .map(|_| ())
        .map_err(|error| format!("cannot change autostart at login: {error:#}"))
}
