use crate::windows_settings::WindowsSettings;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Default)]
pub struct Loaded {
    settings: Arc<WindowsSettings>,
}

impl Loaded {
    pub fn start(self: &Arc<Self>) {}

    pub fn current(&self) -> Arc<WindowsSettings> {
        Arc::clone(&self.settings)
    }
}

pub fn symbols_file() -> Option<PathBuf> {
    None
}
