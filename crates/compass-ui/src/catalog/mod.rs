pub mod alias;
#[cfg(windows)]
pub mod discover;
pub mod manifest;
pub mod shortcut;
#[cfg(windows)]
pub mod watch;

use compass_core::path_identity_key;
use std::collections::HashMap;

pub use alias::Alias;
pub use manifest::PackageApplication;
pub use shortcut::Shortcut;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellApp {
    pub name: String,
    pub parsing_name: String,
    pub aumid: Option<String>,
    pub target: Option<String>,
    pub arguments: String,
    pub install_path: Option<String>,
}

pub trait Source {
    fn apps(&mut self, problems: &mut Vec<String>) -> Vec<ShellApp>;
    fn manifest(&mut self, install_path: &str) -> Result<String, String>;
    fn aliases(&mut self, problems: &mut Vec<String>) -> Vec<Alias>;
    fn shortcuts(&mut self, problems: &mut Vec<String>) -> Vec<Shortcut>;
    fn squirrel_versions(&mut self, folder: &str) -> Vec<String>;
    fn exists(&mut self, path: &str) -> Option<bool>;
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

pub fn build(source: &mut impl Source) -> Catalog {
    let mut problems = Vec::new();
    let shell_apps = source.apps(&mut problems);
    let aliases = source.aliases(&mut problems);
    let shortcuts = source.shortcuts(&mut problems);

    let mut apps: Vec<App> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut manifests: HashMap<String, Vec<PackageApplication>> = HashMap::new();

    for item in shell_apps {
        let app = if let Some((aumid, install_path)) = packaged(&item) {
            let applications = manifests.entry(install_path.to_owned()).or_insert_with(|| {
                match source.manifest(install_path) {
                    Ok(xml) => manifest::applications(&xml).unwrap_or_else(|error| {
                        problems.push(format!("{install_path}: {error}"));
                        Vec::new()
                    }),
                    Err(error) => {
                        problems.push(format!("{install_path}: {error}"));
                        Vec::new()
                    }
                }
            });
            package_app(&item, aumid, install_path, applications)
        } else {
            match desktop_app(&item, source) {
                Some(app) => app,
                None => continue,
            }
        };
        match by_id.get(&app.id) {
            Some(&index) => merge(&mut apps[index], app),
            None => {
                by_id.insert(app.id.clone(), apps.len());
                apps.push(app);
            }
        }
    }

    let by_aumid: HashMap<String, usize> = apps
        .iter()
        .enumerate()
        .filter_map(|(index, app)| Some((path_identity_key(app.aumid.as_deref()?), index)))
        .collect();
    for alias in aliases {
        if let Some(&index) = by_aumid.get(&path_identity_key(&alias.aumid)) {
            let app = &mut apps[index];
            add_key(app, stem(&alias.path));
            add_duplicate(app, &alias.path);
        }
    }

    for shortcut in shortcuts {
        let (target, arguments) = started(&shortcut.target, &shortcut.arguments);
        let index = by_id.get(&desktop_id(&target, arguments)).or_else(|| {
            let aumid = shortcut.aumid.as_deref()?;
            by_aumid.get(&path_identity_key(aumid))
        });
        if let Some(&index) = index {
            add_duplicate(&mut apps[index], &shortcut.path);
        }
    }

    Catalog::new(apps, problems)
}

fn packaged(item: &ShellApp) -> Option<(&str, &str)> {
    let aumid = item.aumid.as_deref()?;
    let install_path = item.install_path.as_deref()?;
    aumid.contains('!').then_some((aumid, install_path))
}

fn package_app(
    item: &ShellApp,
    aumid: &str,
    install_path: &str,
    applications: &[PackageApplication],
) -> App {
    let mut app = App {
        id: path_identity_key(aumid),
        name: item.name.clone(),
        launch_name: item.parsing_name.clone(),
        aumid: Some(aumid.to_owned()),
        packaged: true,
        target: None,
        arguments: String::new(),
        keys: Vec::new(),
        duplicates: Vec::new(),
    };
    let id = aumid.rsplit_once('!').map_or("", |(_, id)| id);
    if let Some(application) = applications.iter().find(|application| application.id == id) {
        if let Some(executable) = &application.executable {
            let path = format!("{}\\{}", install_path.trim_end_matches('\\'), executable);
            add_key(&mut app, stem(executable));
            add_duplicate(&mut app, &path);
            app.target = Some(path);
        }
        for alias in &application.aliases {
            add_key(&mut app, stem(alias));
        }
    }
    app
}

fn desktop_app(item: &ShellApp, source: &mut impl Source) -> Option<App> {
    let raw = item.target.as_deref().filter(|target| !target.is_empty());
    if raw.is_some_and(|target| source.exists(target) == Some(false)) {
        return None;
    }
    let started = raw.map(|target| started(target, &item.arguments));
    let target = started.as_ref().map(|(target, _)| target.as_str());
    let arguments = started
        .as_ref()
        .map_or("", |(_, arguments)| *arguments)
        .to_owned();
    let mut app = App {
        id: match target {
            Some(target) => desktop_id(target, &arguments),
            None => format!("item:{}", path_identity_key(&item.parsing_name)),
        },
        name: item.name.clone(),
        launch_name: item.parsing_name.clone(),
        aumid: item.aumid.clone(),
        packaged: false,
        target: target.map(str::to_owned),
        arguments: arguments.clone(),
        keys: Vec::new(),
        duplicates: Vec::new(),
    };
    if let Some(target) = target.filter(|_| arguments.is_empty()) {
        if is_program(target) {
            add_key(&mut app, stem(target));
        }
        add_duplicate(&mut app, target);
        if let Some((folder, file)) = target.rsplit_once(['\\', '/']) {
            for version in source.squirrel_versions(folder) {
                add_duplicate(&mut app, &format!("{folder}\\{version}\\{file}"));
            }
        }
    }
    Some(app)
}

fn started<'a>(target: &str, arguments: &'a str) -> (String, &'a str) {
    match squirrel_stub(target, arguments) {
        Some(stub) => (stub, ""),
        None => (target.to_owned(), arguments.trim()),
    }
}

fn squirrel_stub(target: &str, arguments: &str) -> Option<String> {
    let (folder, file) = target.rsplit_once(['\\', '/'])?;
    if !file.eq_ignore_ascii_case("Update.exe") {
        return None;
    }
    const FLAG: &str = "--processStart";
    let arguments = arguments.trim();
    let rest = arguments
        .get(..FLAG.len())
        .filter(|flag| flag.eq_ignore_ascii_case(FLAG))
        .map(|_| &arguments[FLAG.len()..])?;
    let rest = rest
        .strip_prefix('=')
        .or_else(|| rest.strip_prefix(' '))?
        .trim_start();
    let (program, after) = match rest.strip_prefix('"') {
        Some(quoted) => {
            let end = quoted.find('"')?;
            (&quoted[..end], &quoted[end + 1..])
        }
        None => rest.split_at(rest.find(' ').unwrap_or(rest.len())),
    };
    let plain = !program.is_empty() && !program.contains(['\\', '/', '"']);
    (plain && after.trim().is_empty()).then(|| format!("{folder}\\{program}"))
}

fn desktop_id(target: &str, arguments: &str) -> String {
    format!(
        "desktop:{}\u{0}{}",
        path_identity_key(target),
        arguments.trim()
    )
}

fn merge(into: &mut App, other: App) {
    for key in other.keys {
        add_key(into, &key);
    }
    for duplicate in other.duplicates {
        if !into.duplicates.contains(&duplicate) {
            into.duplicates.push(duplicate);
        }
    }
}

fn add_key(app: &mut App, key: &str) {
    if !key.is_empty()
        && !app.keys.iter().any(|known| known.eq_ignore_ascii_case(key))
        && !app.name.eq_ignore_ascii_case(key)
    {
        app.keys.push(key.to_owned());
    }
}

fn add_duplicate(app: &mut App, path: &str) {
    let key = path_identity_key(path);
    if !app.duplicates.contains(&key) {
        app.duplicates.push(key);
    }
}

fn stem(path: &str) -> &str {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

fn is_program(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        ["exe", "com", "bat", "cmd", "msc", "cpl"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

#[cfg(test)]
mod tests;
