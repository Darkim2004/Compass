use compass_core::path_identity_key;
use std::collections::HashMap;

#[cfg(windows)]
mod handle;

#[cfg(windows)]
pub use handle::CatalogHandle;

pub const APPS_FOLDER: &str = "shell:AppsFolder\\";

pub fn is_app(path: &str) -> bool {
    launch_name(path).is_some()
}

pub fn launch_name(path: &str) -> Option<&str> {
    let prefix = path.get(..APPS_FOLDER.len())?;
    prefix
        .eq_ignore_ascii_case(APPS_FOLDER)
        .then(|| &path[APPS_FOLDER.len()..])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub id: String,
    pub name: String,
    pub launch_name: String,
    pub aumid: Option<String>,
    pub packaged: bool,
    pub target: Option<String>,
    pub arguments: String,
    pub keys: Vec<String>,
    pub duplicates: Vec<String>,
}

impl App {
    pub fn program(&self) -> Option<&str> {
        self.target.as_deref().filter(|_| !self.packaged)
    }
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub apps: Vec<App>,
    by_duplicate: HashMap<String, usize>,
    pub problems: Vec<String>,
    pub failed: Option<String>,
}

impl Catalog {
    pub fn new(apps: Vec<App>, problems: Vec<String>) -> Self {
        let mut by_duplicate = HashMap::new();
        for (index, app) in apps.iter().enumerate() {
            for duplicate in &app.duplicates {
                by_duplicate.entry(duplicate.clone()).or_insert(index);
            }
        }
        Self {
            apps,
            by_duplicate,
            problems,
            failed: None,
        }
    }

    #[cfg(windows)]
    pub fn not_built(failure: String) -> Self {
        Self {
            failed: Some(failure),
            ..Self::default()
        }
    }

    pub fn by_launch_name(&self, launch_name: &str) -> Option<&App> {
        self.apps
            .iter()
            .find(|app| app.launch_name.eq_ignore_ascii_case(launch_name))
    }

    #[cfg(test)]
    pub fn app_of(&self, path: &str) -> Option<&App> {
        self.index_of(path).map(|index| &self.apps[index])
    }

    pub fn index_of(&self, path: &str) -> Option<usize> {
        self.by_duplicate.get(&path_identity_key(path)).copied()
    }
}
