use crate::settings::hotkey_for_parser;
use std::fmt;

// The names of a hotkey and of X11, for the keys whose two names differ in more than case.
const KEYS: &[(&str, &str)] = &[
    ("Enter", "Return"),
    ("NumpadEnter", "KP_Enter"),
    ("Escape", "Escape"),
    ("Backspace", "BackSpace"),
    ("PageUp", "Page_Up"),
    ("PageDown", "Page_Down"),
    ("PrintScreen", "Print"),
    ("ScrollLock", "Scroll_Lock"),
    ("Semicolon", "semicolon"),
    ("Backquote", "grave"),
    ("BracketLeft", "bracketleft"),
    ("BracketRight", "bracketright"),
    ("Quote", "apostrophe"),
    ("NumpadMultiply", "KP_Multiply"),
    ("NumpadAdd", "KP_Add"),
    ("NumpadSubtract", "KP_Subtract"),
    ("NumpadDecimal", "KP_Decimal"),
    ("NumpadDivide", "KP_Divide"),
];

const SAME_NAME: &[&str] = &[
    "space",
    "Tab",
    "Delete",
    "Insert",
    "Home",
    "End",
    "Left",
    "Up",
    "Right",
    "Down",
    "Pause",
    "equal",
    "comma",
    "minus",
    "period",
    "slash",
    "backslash",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Modifiers {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
}

// A combination as GTK writes it: `<Super><Alt>space`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accelerator {
    modifiers: Modifiers,
    key: String,
}

impl Accelerator {
    pub fn from_hotkey(hotkey: &str) -> Result<Self, String> {
        let written = hotkey_for_parser(hotkey);
        let mut modifiers = Modifiers::default();
        let mut key = None;
        for part in written.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers.ctrl = true,
                "alt" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                "super" | "meta" => modifiers.win = true,
                _ if key.is_some() => return Err(format!("{hotkey} has more than one key")),
                _ => key = Some(x11_name(part).ok_or(format!("{part} is not a key"))?),
            }
        }
        let key = key.ok_or(format!("{hotkey} has no key besides its modifiers"))?;
        Ok(Self { modifiers, key })
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut modifiers = Modifiers::default();
        let mut rest = text.trim();
        while let Some((modifier, after)) = rest
            .strip_prefix('<')
            .and_then(|modified| modified.split_once('>'))
        {
            match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "primary" => modifiers.ctrl = true,
                "alt" | "mod1" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                "super" | "mod4" => modifiers.win = true,
                _ => return None,
            }
            rest = after;
        }
        let key = match rest {
            "" | "disabled" => return None,
            "Above_Tab" => "grave",
            key => key,
        };
        Some(Self {
            modifiers,
            key: key.to_owned(),
        })
    }

    pub fn is(&self, accelerator: &str) -> bool {
        Self::parse(accelerator).is_some_and(|other| {
            other.modifiers == self.modifiers && other.key.eq_ignore_ascii_case(&self.key)
        })
    }

    pub fn hotkey(&self) -> String {
        self.held("Ctrl+", "Alt+", "Shift+", "Super+") + &shown_name(&self.key)
    }

    fn held(&self, ctrl: &str, alt: &str, shift: &str, win: &str) -> String {
        let Modifiers {
            ctrl: has_ctrl,
            alt: has_alt,
            shift: has_shift,
            win: has_win,
        } = self.modifiers;
        [
            (has_win, win),
            (has_ctrl, ctrl),
            (has_alt, alt),
            (has_shift, shift),
        ]
        .into_iter()
        .filter_map(|(held, name)| held.then_some(name))
        .collect()
    }
}

impl fmt::Display for Accelerator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let modifiers = self.held("<Control>", "<Alt>", "<Shift>", "<Super>");
        write!(formatter, "{modifiers}{}", self.key)
    }
}

fn x11_name(key: &str) -> Option<String> {
    if let Some((_, name)) = KEYS.iter().find(|(ours, _)| ours.eq_ignore_ascii_case(key)) {
        return Some((*name).to_owned());
    }
    if let Some(name) = SAME_NAME.iter().find(|name| name.eq_ignore_ascii_case(key)) {
        return Some((*name).to_owned());
    }
    let upper = key.to_ascii_uppercase();
    let single = upper
        .strip_prefix("KEY")
        .or_else(|| upper.strip_prefix("DIGIT"))
        .unwrap_or(&upper);
    if single.len() == 1 && single.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(single.to_ascii_lowercase());
    }
    if let Some(digit) = upper.strip_prefix("NUMPAD").filter(|rest| is_digit(rest)) {
        return Some(format!("KP_{digit}"));
    }
    let number: u8 = upper.strip_prefix('F')?.parse().ok()?;
    (1..=24).contains(&number).then_some(upper)
}

fn is_digit(text: &str) -> bool {
    text.len() == 1 && text.as_bytes()[0].is_ascii_digit()
}

// A key that Compass has no name for keeps the desktop's.
fn shown_name(key: &str) -> String {
    if let Some((ours, _)) = KEYS.iter().find(|(_, name)| name.eq_ignore_ascii_case(key)) {
        return (*ours).to_owned();
    }
    if let Some(digit) = key.strip_prefix("KP_").filter(|rest| is_digit(rest)) {
        return format!("Numpad{digit}");
    }
    let mut letters = key.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests;
