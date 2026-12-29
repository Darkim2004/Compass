use ciborium::Value;
use gtk::glib;
use object::elf::FileHeader64;
use object::read::elf::{FileHeader, ProgramHeader};
use object::{Endianness, ReadCache};
use std::env::consts::ARCH;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::{Path, PathBuf};

const KINDS: [&str; 3] = ["systemsettings", "systemsettings_qwidgets", "kinfocenter"];
const WORDS: &str = "X-KDE-Keywords";

// How Qt marks a plugin's metadata: a note with a header of its own, then a map in CBOR.
const NOTE_NAME: &[u8] = b"qt-project!";
const NOTE_TYPE: u32 = 0x7451_0001;
const HEADER_LENGTH: usize = 4;
// In that map, what the plugin says of itself.
const OF_THE_PLUGIN: i32 = 4;

// The words that KDE's own search finds a page by, from what a command gives its settings program.
pub fn words(arguments: &[OsString]) -> Option<String> {
    let languages: Vec<String> = glib::language_names().into_iter().map(Into::into).collect();
    words_in(&folders(), arguments, &languages)
}

// Of Fedora and openSUSE, of Debian and Ubuntu, and of Arch.
fn folders() -> Vec<PathBuf> {
    let libraries = [
        "/usr/lib64".to_owned(),
        format!("/usr/lib/{ARCH}-linux-gnu"),
        "/usr/lib".to_owned(),
    ];
    libraries
        .iter()
        .map(|library| Path::new(library).join("qt6/plugins/plasma/kcms"))
        .collect()
}

fn words_in(folders: &[PathBuf], arguments: &[OsString], languages: &[String]) -> Option<String> {
    let module = arguments.iter().find_map(|page| module(folders, page))?;
    let plugin = metadata(&module)?;
    let own = value_of(&plugin, &Value::from(OF_THE_PLUGIN))?;
    let translated = languages
        .iter()
        .map(|language| format!("{WORDS}[{language}]"));
    let found = translated
        .chain([WORDS.to_owned()])
        .find_map(|key| value_of(own, &Value::from(key)))?;
    found.as_text().map(str::to_owned)
}

fn module(folders: &[PathBuf], page: &OsStr) -> Option<PathBuf> {
    // The name comes from a desktop entry, which may lead anywhere.
    if Path::new(page).file_name() != Some(page) {
        return None;
    }
    let mut file = page.to_owned();
    file.push(".so");
    folders
        .iter()
        .flat_map(|folder| KINDS.map(|kind| folder.join(kind).join(&file)))
        .find(|path| path.is_file())
}

fn metadata(library: &Path) -> Option<Value> {
    // It reads what is asked for, not the whole library.
    let data = ReadCache::new(File::open(library).ok()?);
    let header = FileHeader64::<Endianness>::parse(&data).ok()?;
    let endian = header.endian().ok()?;
    for segment in header.program_headers(endian, &data).ok()? {
        let Some(mut notes) = segment.notes(endian, &data).ok()? else {
            continue;
        };
        while let Some(note) = notes.next().ok()? {
            if note.name() == NOTE_NAME && note.n_type(endian) == NOTE_TYPE {
                return ciborium::from_reader(note.desc().get(HEADER_LENGTH..)?).ok();
            }
        }
    }
    None
}

fn value_of<'a>(map: &'a Value, key: &Value) -> Option<&'a Value> {
    let (_, value) = map.as_map()?.iter().find(|(own, _)| own == key)?;
    Some(value)
}

#[cfg(test)]
mod tests;
