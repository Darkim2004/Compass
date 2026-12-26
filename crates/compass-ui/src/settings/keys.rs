use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Key {
    pub text: String,
    pub virtual_key: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Key {
    pub fn same_chord(&self, other: &Key) -> bool {
        self.chord() == other.chord()
    }

    fn chord(&self) -> (u8, u32) {
        let held = [(self.ctrl, CTRL), (self.alt, ALT), (self.shift, SHIFT)]
            .into_iter()
            .filter(|(held, _)| *held)
            .fold(0, |flags, (_, flag)| flags | flag);
        (held, self.virtual_key)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Typing,
    Caret,
    Tab,
    Free,
}

const VK_TAB: u32 = 0x09;
const VK_PAUSE: u32 = 0x13;
const VK_SPACE: u32 = 0x20;
const VK_PRINT_SCREEN: u32 = 0x2C;
const VK_INSERT: u32 = 0x2D;
const VK_DELETE: u32 = 0x2E;
const VK_NUMPAD0: u32 = 0x60;
const VK_F1: u32 = 0x70;
const VK_F4: u32 = 0x73;
const VK_F12: u32 = 0x7B;
const VK_COMMA: u32 = 0xBC;

const NAMED: &[(&str, u32, Class)] = &[
    ("Space", VK_SPACE, Class::Typing),
    ("Enter", 0x0D, Class::Free),
    ("NumpadEnter", 0x0D, Class::Free),
    ("Tab", VK_TAB, Class::Tab),
    ("Backspace", 0x08, Class::Caret),
    ("Delete", VK_DELETE, Class::Caret),
    ("Insert", VK_INSERT, Class::Free),
    ("Home", 0x24, Class::Caret),
    ("End", 0x23, Class::Caret),
    ("PageUp", 0x21, Class::Caret),
    ("PageDown", 0x22, Class::Caret),
    ("Left", 0x25, Class::Caret),
    ("Up", 0x26, Class::Caret),
    ("Right", 0x27, Class::Caret),
    ("Down", 0x28, Class::Caret),
    ("Pause", 0x13, Class::Free),
    ("PrintScreen", VK_PRINT_SCREEN, Class::Free),
    ("Semicolon", 0xBA, Class::Typing),
    ("Equal", 0xBB, Class::Typing),
    ("Comma", VK_COMMA, Class::Typing),
    ("Minus", 0xBD, Class::Typing),
    ("Period", 0xBE, Class::Typing),
    ("Slash", 0xBF, Class::Typing),
    ("Backquote", 0xC0, Class::Typing),
    ("BracketLeft", 0xDB, Class::Typing),
    ("Backslash", 0xDC, Class::Typing),
    ("BracketRight", 0xDD, Class::Typing),
    ("Quote", 0xDE, Class::Typing),
    ("NumpadMultiply", 0x6A, Class::Typing),
    ("NumpadAdd", 0x6B, Class::Typing),
    ("NumpadSubtract", 0x6D, Class::Typing),
    ("NumpadDecimal", 0x6E, Class::Typing),
    ("NumpadDivide", 0x6F, Class::Typing),
];

const SYSTEM: &str = if cfg!(windows) {
    "Windows"
} else {
    "The desktop"
};
const WIN_KEY: &str = if cfg!(windows) {
    "the Win key, which Windows keeps"
} else {
    "the Super key, which the desktop keeps"
};

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;

const EDITING: [(u8, u32); 10] = [
    (CTRL, 0x41),
    (CTRL, 0x43),
    (CTRL, 0x56),
    (CTRL, 0x58),
    (CTRL, 0x59),
    (CTRL, 0x5A),
    (CTRL | SHIFT, 0x5A),
    (CTRL | SHIFT, 0x56),
    (CTRL, VK_INSERT),
    (SHIFT, VK_INSERT),
];

const WINDOWS_TAKES: [(u8, u32); 4] = [
    (ALT, VK_SPACE),
    (ALT | SHIFT, VK_SPACE),
    (ALT, VK_F4),
    (CTRL | ALT, VK_DELETE),
];

const SETTINGS: (u8, u32) = (CTRL, VK_COMMA);

pub fn window_key(text: &str) -> Result<Key, String> {
    let typed = text.trim();
    let (mut ctrl, mut alt, mut shift, mut win) = (false, false, false, false);
    let mut key = None;
    for part in typed.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "" => return Err(format!("\"{typed}\" is not a key combination")),
            "ctrl" | "control" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "win" | "windows" | "super" | "meta" => win = true,
            _ if key.is_some() => return Err(format!("{typed} has more than one key")),
            _ => key = Some(lookup(part).ok_or_else(|| format!("{part} is not a key"))?),
        }
    }
    let (name, virtual_key, class) =
        key.ok_or_else(|| format!("{typed} has no key besides its modifiers"))?;
    if win {
        return Err(format!("{typed} uses {WIN_KEY}"));
    }
    let text = [(ctrl, "Ctrl"), (alt, "Alt"), (shift, "Shift")]
        .into_iter()
        .filter_map(|(held, modifier)| held.then_some(modifier))
        .chain([name.as_str()])
        .collect::<Vec<_>>()
        .join("+");
    let key = Key {
        text,
        virtual_key,
        ctrl,
        alt,
        shift,
    };
    match refusal(&key, class) {
        Some(reason) => Err(reason),
        None => Ok(key),
    }
}

pub fn duplicate<T: Copy>(keys: &[(T, &Key)]) -> Option<(T, T, String)> {
    keys.iter().enumerate().find_map(|(at, (name, key))| {
        keys[at + 1..]
            .iter()
            .find(|(_, other)| key.same_chord(other))
            .map(|(other, _)| (*name, *other, key.text.clone()))
    })
}

fn lookup(part: &str) -> Option<(String, u32, Class)> {
    let upper = part.to_ascii_uppercase();
    if let [single] = upper.as_bytes() {
        return single
            .is_ascii_alphanumeric()
            .then(|| (upper.clone(), u32::from(*single), Class::Typing));
    }
    if let Some(number) = upper
        .strip_prefix('F')
        .and_then(|rest| rest.parse::<u32>().ok())
    {
        return (1..=24)
            .contains(&number)
            .then(|| (format!("F{number}"), VK_F1 + number - 1, Class::Free));
    }
    if let Some(digit) = upper.strip_prefix("NUMPAD").filter(|rest| rest.len() == 1) {
        let digit = digit.parse::<u32>().ok()?;
        return Some((format!("Numpad{digit}"), VK_NUMPAD0 + digit, Class::Typing));
    }
    let (_, virtual_key, class) = NAMED
        .iter()
        .find(|(name, _, _)| name.eq_ignore_ascii_case(part))?;
    let (canonical, _, _) = NAMED.iter().find(|(_, other, _)| other == virtual_key)?;
    Some(((*canonical).to_owned(), *virtual_key, *class))
}

fn refusal(key: &Key, class: Class) -> Option<String> {
    let text = &key.text;
    let chord = key.chord();
    if key.virtual_key == VK_PRINT_SCREEN
        || WINDOWS_TAKES.contains(&chord)
        || (key.virtual_key == VK_TAB && key.alt)
    {
        return Some(format!("{SYSTEM} takes {text} before the window does"));
    }
    if EDITING.contains(&chord) {
        return Some(format!("{text} edits text in the search box"));
    }
    if chord == SETTINGS {
        return Some(format!("{text} opens Settings"));
    }
    if key.virtual_key == VK_PAUSE && key.ctrl {
        return Some(format!("{SYSTEM} reads {text} as Break"));
    }
    if key.virtual_key == VK_F12 {
        return Some(format!("{text} is kept for debuggers"));
    }
    if key.alt && !key.ctrl && (VK_NUMPAD0..VK_NUMPAD0 + 10).contains(&key.virtual_key) {
        return Some(format!("{text} types a character by its code"));
    }
    match class {
        Class::Typing if !key.ctrl && !key.alt => {
            Some(format!("{text} types in the search box; add Ctrl or Alt"))
        }
        Class::Caret if !key.alt => Some(format!("{text} moves in the search box; add Alt")),
        Class::Tab if !key.ctrl => Some(format!("{text} accepts a suggestion; add Ctrl")),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
