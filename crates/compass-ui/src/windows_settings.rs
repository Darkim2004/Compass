pub mod control_panel;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::collections::HashMap;

pub const PATH_PREFIX: &str = "settings:";

const GEAR: char = '\u{E713}';
const INSTALLED_FONTS: [&str; 2] = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];
const OWN_FONT: &str = "Settings Fluent Icons";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Category,
    Page,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub level: Level,
    pub page: String,
    pub target: Option<String>,
}

impl Place {
    fn request(&self) -> String {
        match self.level {
            Level::Category => format!("pagegroup={}", self.page),
            Level::Page => format!("page={}", self.page),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub glyph: char,
    pub own_font: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Settings(Vec<Place>),
    ControlPanel {
        item: Vec<u8>,
        task: bool,
    },
    #[cfg(not(windows))]
    DesktopEntry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Page,
    Tool,
    Single,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsSetting {
    pub id: String,
    pub destination: Destination,
    pub names: Vec<String>,
    pub words: Vec<String>,
    pub symbol: Option<Symbol>,
    pub page_name: Option<String>,
}

impl WindowsSetting {
    pub fn kind(&self) -> Kind {
        match &self.destination {
            Destination::ControlPanel { task: false, .. } => Kind::Tool,
            #[cfg(not(windows))]
            Destination::DesktopEntry => Kind::Page,
            Destination::Settings(places)
                if places.first().is_some_and(|place| place.target.is_none()) =>
            {
                Kind::Page
            }
            _ => Kind::Single,
        }
    }

    pub fn path(&self) -> String {
        format!("{PATH_PREFIX}{}", self.id)
    }

    fn places(&self) -> &[Place] {
        match &self.destination {
            Destination::Settings(places) => places,
            _ => &[],
        }
    }

    // Settings stays on the last request it accepts: the best goes last.
    pub fn requests(&self) -> Vec<String> {
        let pages = self.places().iter().map(Place::request);
        let targets = self.places().iter().filter_map(|place| {
            let target = place.target.as_ref()?;
            Some(format!("{}&target={target}", place.request()))
        });
        pages.rev().chain(targets.rev()).collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct WindowsSettings {
    pub all: Vec<WindowsSetting>,
}

impl WindowsSettings {
    pub fn get(&self, id: &str) -> Option<&WindowsSetting> {
        self.all.iter().find(|setting| setting.id == id)
    }
}

pub fn id_of(path: &str) -> Option<&str> {
    path.strip_prefix(PATH_PREFIX)
}

pub fn build(
    xml: &str,
    own_font_exists: bool,
    resolve: impl Fn(&str) -> Option<String>,
) -> Result<WindowsSettings, String> {
    let mut all: Vec<WindowsSetting> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for entry in entries(xml)? {
        let Some(first) = entry.places.first() else {
            continue;
        };
        let Some(name) = resolve(&entry.name) else {
            continue;
        };
        let id = match &first.target {
            Some(target) => format!("{}/{target}", first.page),
            None => first.page.clone(),
        };
        let index = *by_id.entry(id).or_insert_with_key(|id| {
            all.push(WindowsSetting {
                id: id.clone(),
                destination: Destination::Settings(Vec::new()),
                names: Vec::new(),
                words: Vec::new(),
                symbol: Some(symbol(&entry, own_font_exists)),
                page_name: None,
            });
            all.len() - 1
        });
        let setting = &mut all[index];
        if let Destination::Settings(places) = &mut setting.destination {
            for place in entry.places {
                add(places, place);
            }
        }
        add(&mut setting.names, name);
        for word in resolve(&entry.words)
            .iter()
            .flat_map(|words| words.split(';'))
        {
            let word = word.trim();
            if !word.is_empty() {
                add(&mut setting.words, word.to_owned());
            }
        }
    }
    name_the_pages(&mut all);
    Ok(WindowsSettings { all })
}

fn add<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn name_the_pages(settings: &mut [WindowsSetting]) {
    let names: HashMap<String, String> = settings
        .iter()
        .filter(|setting| setting.kind() == Kind::Page)
        .flat_map(|page| {
            page.places()
                .iter()
                .map(|place| (place.page.clone(), page.names[0].clone()))
        })
        .collect();
    let singles = |setting: &&mut WindowsSetting| setting.kind() == Kind::Single;
    for setting in settings.iter_mut().filter(singles) {
        setting.page_name = setting
            .places()
            .iter()
            .find_map(|place| names.get(&place.page).cloned());
    }
}

fn symbol(entry: &Entry, own_font_exists: bool) -> Symbol {
    let own_font = entry.font == OWN_FONT && own_font_exists;
    let known = own_font || INSTALLED_FONTS.contains(&entry.font.as_str());
    match entry.glyph.chars().next().filter(|_| known) {
        Some(glyph) => Symbol { glyph, own_font },
        None => Symbol {
            glyph: GEAR,
            own_font: false,
        },
    }
}

#[derive(Debug, Default)]
struct Entry {
    classic: bool,
    font: String,
    glyph: String,
    places: Vec<Place>,
    name: String,
    words: String,
}

impl Entry {
    fn enter(&mut self, level: Level, page: &str) {
        self.places.push(Place {
            level,
            page: page.to_owned(),
            target: None,
        });
    }

    fn read(&mut self, element: &str, node: Option<&str>, text: &str) {
        let text = text.trim();
        match (element, node) {
            ("DeepLink", _) => self.classic = true,
            ("FontFamily", _) => self.font = text.to_owned(),
            ("Glyph", _) => self.glyph = text.to_owned(),
            ("Description", _) => self.name = text.to_owned(),
            ("HighKeywords", _) => self.words = text.to_owned(),
            ("PageID", _) | ("Node", Some("Page")) => self.enter(Level::Page, text),
            ("PageGroupID", _) | ("Node", Some("PageGroup")) => self.enter(Level::Category, text),
            ("SettingID", _) | ("Node", Some("Group" | "Setting")) => {
                if let Some(place) = self.places.last_mut() {
                    place.target = Some(text.to_owned());
                }
            }
            ("GroupID", _) => {
                if let Some(place) = self.places.last_mut() {
                    place.target.get_or_insert_with(|| text.to_owned());
                }
            }
            _ => {}
        }
    }
}

fn entries(xml: &str) -> Result<Vec<Entry>, String> {
    let mut reader = Reader::from_str(xml);
    let mut entries = Vec::new();
    let mut entry = Entry::default();
    let mut node = None;
    let mut text = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                if element.name().as_ref() == "SearchableContent" {
                    entry = Entry::default();
                }
                node = node_type(&element);
                text.clear();
            }
            Ok(Event::Text(part)) => text.push_str(&part.xml10_content()),
            Ok(Event::End(element)) => {
                let name = element.name();
                if name.as_ref() == "SearchableContent" {
                    let mut read = std::mem::take(&mut entry);
                    read.places.retain(is_plain);
                    if !read.classic {
                        entries.push(read);
                    }
                } else {
                    entry.read(name.as_ref(), node.as_deref(), &text);
                }
                node = None;
                text.clear();
            }
            Ok(Event::Eof) => return Ok(entries),
            Ok(_) => {}
            Err(error) => {
                return Err(format!(
                    "invalid XML at byte {}: {error}",
                    reader.buffer_position()
                ))
            }
        }
    }
}

fn node_type(element: &BytesStart<'_>) -> Option<String> {
    let attribute = element.try_get_attribute("Type").ok()??;
    Some(attribute.value.into_owned())
}

fn is_plain(place: &Place) -> bool {
    let plain = |id: &str| {
        !id.is_empty()
            && id
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "_.-".contains(character))
    };
    plain(&place.page) && place.target.as_deref().is_none_or(plain)
}

#[cfg(test)]
mod tests;
