//! The config file: parsing `keys = "RAlt+Shift+-"` style chords and the three action kinds.

use serde::Deserialize;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// Written to %APPDATA%\glyphkey\config.toml on first run.
pub const DEFAULT_CONFIG: &str = r#"# glyphkey: your keyboard shortcuts.
# Save this file and the changes apply within a second (the tray icon tells you if something is wrong).
#
# Each [[bind]] has `keys` (what you press) and exactly ONE action:
#   text  = "…"                types this text: any Unicode, \n presses Enter
#   key   = "Esc"              acts as a different key (holding it works too)
#   combo = "Ctrl+Shift+Tab"   sends a shortcut
# With `text`, an optional `cursor = -1` moves the cursor afterwards (-N = left, N = right).
#
# Modifiers: Ctrl Alt Shift Win (either side), or LCtrl RCtrl LAlt RAlt LShift RShift LWin RWin.
# Keys: A-Z 0-9 F1-F24 - = [ ] \ ; ' , . / ` Esc Tab CapsLock Space Enter Backspace Insert Delete
#       Home End PgUp PgDn Up Down Left Right PrtSc ScrollLock Pause Menu NumLock Num0-Num9
#       Num+ Num- Num* Num/ Num. VolumeUp VolumeDown Mute PlayPause NextTrack PrevTrack, or 0x.. (virtual-key code)
# A shortcut fires only with exactly the modifiers it lists (RAlt+- does not fire for RAlt+Shift+-).
# `key` keeps whatever modifiers are held (RAlt+J → Down reaches apps as Alt+Down);
# use `combo` when you want exactly one shortcut.
# Keys are physical positions, so they work the same in every keyboard layout.

[[bind]]
keys = "RAlt+-"
text = "—"   # em-dash

[[bind]]
keys = "RAlt+Shift+-"
text = "–"   # en-dash

[[bind]]
keys = "RAlt+'"
text = "’"   # typographic apostrophe

[[bind]]
keys = "RAlt+Shift+'"
text = "«»"  # Ukrainian quotes, cursor lands between them
cursor = -1

# More examples: remove the # to enable.
#
# [[bind]]
# keys = "RAlt+."
# text = "…"
#
# [[bind]]
# keys = "F13"          # e.g. a key you set to F13 in HATOR Sync's Fn layer
# combo = "Win+Shift+S"  # screenshot tool
#
# [[bind]]
# keys = "CapsLock"
# key = "Esc"
"#;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Side {
    #[default]
    None,
    Any,
    Left,
    Right,
}

/// Required modifiers, by group: [Ctrl, Alt, Shift, Win].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Mods(pub [Side; 4]);

/// Physical modifier keys, in the order of the `held` array: left/right for each group.
pub const MOD_VKS: [u16; 8] = [
    VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT, VK_LWIN, VK_RWIN,
];

pub fn mod_index(vk: u16) -> Option<usize> {
    MOD_VKS.iter().position(|&m| m == vk)
}

impl Mods {
    pub fn is_empty(&self) -> bool {
        *self == Mods::default()
    }

    /// `held` is indexed like `MOD_VKS`.
    pub fn matches(&self, held: &[bool; 8]) -> bool {
        self.0.iter().enumerate().all(|(g, side)| {
            let (l, r) = (held[g * 2], held[g * 2 + 1]);
            match side {
                Side::None => !l && !r,
                Side::Any => l || r,
                Side::Left => l,
                Side::Right => r,
            }
        })
    }

    /// The keys to hold down to produce these modifiers ("Ctrl" means left Ctrl).
    pub fn vks(&self) -> Vec<u16> {
        self.0
            .iter()
            .enumerate()
            .filter_map(|(g, side)| match side {
                Side::None => None,
                Side::Any | Side::Left => Some(MOD_VKS[g * 2]),
                Side::Right => Some(MOD_VKS[g * 2 + 1]),
            })
            .collect()
    }
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Text { text: String, cursor: i32 },
    Key(u16),
    Combo(Mods, u16),
}

#[derive(Debug)]
pub struct Bind {
    pub mods: Mods,
    pub vk: u16,
    pub action: Action,
}

impl Bind {
    /// A plain remap (`keys = "CapsLock"`, `key = …`) applies whatever modifiers are held,
    /// so Shift+CapsLock becomes Shift+Esc. Everything else needs the exact modifiers.
    pub fn matches(&self, held: &[bool; 8]) -> bool {
        (matches!(self.action, Action::Key(_)) && self.mods.is_empty()) || self.mods.matches(held)
    }
}

fn parse_modifier(tok: &str) -> Option<(usize, Side)> {
    Some(match tok {
        "ctrl" | "control" => (0, Side::Any),
        "lctrl" => (0, Side::Left),
        "rctrl" => (0, Side::Right),
        "alt" => (1, Side::Any),
        "lalt" => (1, Side::Left),
        "ralt" | "altgr" => (1, Side::Right),
        "shift" => (2, Side::Any),
        "lshift" => (2, Side::Left),
        "rshift" => (2, Side::Right),
        "win" | "super" => (3, Side::Any),
        "lwin" => (3, Side::Left),
        "rwin" => (3, Side::Right),
        _ => return None,
    })
}

/// Key name → virtual-key code. Case-insensitive.
pub fn key_vk(name: &str) -> Option<u16> {
    let n = name.trim().to_ascii_lowercase();
    let b = n.as_bytes();
    if b.len() == 1 {
        let c = b[0];
        if c.is_ascii_alphanumeric() {
            return Some(c.to_ascii_uppercase() as u16);
        }
        return Some(match c {
            b'-' => VK_OEM_MINUS,
            b'=' => VK_OEM_PLUS,
            b'[' => VK_OEM_4,
            b']' => VK_OEM_6,
            b'\\' => VK_OEM_5,
            b';' => VK_OEM_1,
            b'\'' => VK_OEM_7,
            b',' => VK_OEM_COMMA,
            b'.' => VK_OEM_PERIOD,
            b'/' => VK_OEM_2,
            b'`' => VK_OEM_3,
            _ => return None,
        });
    }
    if let Some(Ok(f)) = n.strip_prefix('f').map(str::parse::<u16>) {
        return (1..=24).contains(&f).then(|| VK_F1 + f - 1);
    }
    if let Some(Ok(d)) = n.strip_prefix("num").map(str::parse::<u16>) {
        return (d <= 9).then(|| VK_NUMPAD0 + d);
    }
    if let Some(hex) = n.strip_prefix("0x") {
        return u16::from_str_radix(hex, 16).ok().filter(|v| (1..=0xFE).contains(v));
    }
    Some(match n.as_str() {
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "capslock" | "caps" => VK_CAPITAL,
        "space" => VK_SPACE,
        "enter" | "return" => VK_RETURN,
        "backspace" => VK_BACK,
        "insert" | "ins" => VK_INSERT,
        "delete" | "del" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pgup" | "pageup" => VK_PRIOR,
        "pgdn" | "pagedown" => VK_NEXT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "prtsc" | "printscreen" => VK_SNAPSHOT,
        "scrolllock" => VK_SCROLL,
        "pause" => VK_PAUSE,
        "menu" | "apps" => VK_APPS,
        "numlock" => VK_NUMLOCK,
        "num+" | "numplus" => VK_ADD,
        "num-" | "numminus" => VK_SUBTRACT,
        "num*" => VK_MULTIPLY,
        "num/" => VK_DIVIDE,
        "num." => VK_DECIMAL,
        "volumeup" => VK_VOLUME_UP,
        "volumedown" => VK_VOLUME_DOWN,
        "mute" => VK_VOLUME_MUTE,
        "playpause" => VK_MEDIA_PLAY_PAUSE,
        "nexttrack" => VK_MEDIA_NEXT_TRACK,
        "prevtrack" => VK_MEDIA_PREV_TRACK,
        // Modifiers as ordinary keys, for `key = "LCtrl"` remaps.
        "ctrl" | "lctrl" => VK_LCONTROL,
        "rctrl" => VK_RCONTROL,
        "alt" | "lalt" => VK_LMENU,
        "ralt" | "altgr" => VK_RMENU,
        "shift" | "lshift" => VK_LSHIFT,
        "rshift" => VK_RSHIFT,
        "win" | "lwin" => VK_LWIN,
        "rwin" => VK_RWIN,
        _ => return None,
    })
}

/// "RAlt+Shift+-" → (modifiers, key). The last part is the key, the rest are modifiers.
pub fn parse_chord(s: &str) -> Result<(Mods, u16), String> {
    let mut toks: Vec<String> = Vec::new();
    for t in s.split('+') {
        let t = t.trim();
        if !t.is_empty() {
            toks.push(t.to_ascii_lowercase());
        } else if let Some(prev) = toks.last_mut() {
            prev.push('+'); // "Num+" was split into "Num", ""
        } else {
            return Err(format!("can't read \"{s}\""));
        }
    }
    let (key, mod_toks) = toks.split_last().ok_or("empty keys")?;
    let mut mods = Mods::default();
    for t in mod_toks {
        let (group, side) = parse_modifier(t).ok_or_else(|| format!("\"{t}\" is not a modifier"))?;
        if mods.0[group] != Side::None {
            return Err(format!("\"{t}\" is listed twice"));
        }
        mods.0[group] = side;
    }
    let vk = key_vk(key).ok_or_else(|| format!("unknown key \"{key}\""))?;
    Ok((mods, vk))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    bind: Vec<RawBind>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBind {
    keys: String,
    text: Option<String>,
    key: Option<String>,
    combo: Option<String>,
    #[serde(default)]
    cursor: i32,
}

/// Each cursor step is a key press sent from inside the keyboard hook, so keep it bounded.
const MAX_CURSOR: u32 = 1000;

fn bind_from(raw: RawBind) -> Result<Bind, String> {
    let (mods, vk) = parse_chord(&raw.keys)?;
    if mod_index(vk).is_some() {
        return Err("the last key can't be a modifier".into());
    }
    let action = match (raw.text, raw.key, raw.combo) {
        (Some(text), None, None) => {
            if raw.cursor.unsigned_abs() > MAX_CURSOR {
                return Err(format!("cursor must be between -{MAX_CURSOR} and {MAX_CURSOR}"));
            }
            Action::Text { text, cursor: raw.cursor }
        }
        (None, Some(k), None) => Action::Key(key_vk(&k).ok_or_else(|| format!("unknown key \"{k}\""))?),
        (None, None, Some(c)) => {
            let (m, v) = parse_chord(&c)?;
            Action::Combo(m, v)
        }
        _ => return Err("needs exactly one of text, key or combo".into()),
    };
    Ok(Bind { mods, vk, action })
}

/// Parses the whole config. Errors are short, human-readable, one per message.
pub fn parse(src: &str) -> Result<Vec<Bind>, String> {
    let file: File = toml::from_str(src).map_err(|e| {
        // toml's message is multi-line with a code snippet; keep the location and the reason.
        let full = e.to_string();
        let lines: Vec<&str> = full.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        match (lines.first(), lines.last()) {
            (Some(a), Some(b)) if a != b => format!("{a}: {b}"),
            _ => e.to_string(),
        }
    })?;
    let mut binds: Vec<Bind> = Vec::new();
    for (i, raw) in file.bind.into_iter().enumerate() {
        let keys = raw.keys.clone();
        let bind = bind_from(raw).map_err(|e| format!("bind #{} (keys = \"{keys}\"): {e}", i + 1))?;
        if binds.iter().any(|b| b.vk == bind.vk && b.mods == bind.mods) {
            return Err(format!("bind #{}: \"{keys}\" is already used above", i + 1));
        }
        binds.push(bind);
    }
    Ok(binds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses() {
        let binds = parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(binds.len(), 4);
        assert_eq!(binds[0].vk, VK_OEM_MINUS);
        assert_eq!(binds[0].mods.0, [Side::None, Side::Right, Side::None, Side::None]);
        assert_eq!(binds[3].action, Action::Text { text: "«»".into(), cursor: -1 });
    }

    #[test]
    fn chords() {
        assert_eq!(parse_chord("RAlt+-").unwrap().1, VK_OEM_MINUS);
        assert_eq!(parse_chord("ctrl + Num+").unwrap(), (Mods([Side::Any, Side::None, Side::None, Side::None]), VK_ADD));
        assert_eq!(parse_chord("F13").unwrap().1, VK_F1 + 12);
        assert_eq!(parse_chord("Win+Shift+S").unwrap().0.vks(), vec![VK_LSHIFT, VK_LWIN]);
        assert!(parse_chord("Foo+A").is_err());
        assert!(parse_chord("Shift+Shift+A").is_err());
    }

    #[test]
    fn matching() {
        let (mods, _) = parse_chord("RAlt+-").unwrap();
        let mut held = [false; 8];
        assert!(!mods.matches(&held));
        held[3] = true; // RAlt
        assert!(mods.matches(&held));
        held[4] = true; // + LShift
        assert!(!mods.matches(&held));
    }

    #[test]
    fn errors() {
        assert!(parse("[[bind]]\nkeys = \"A\"\n").unwrap_err().contains("exactly one"));
        assert!(parse("[[bind]]\nkeys = \"RAlt\"\ntext = \"x\"\n").unwrap_err().contains("modifier"));
        assert!(parse("[[bind]]\nkeys = \"A\"\ntext = \"x\"\n[[bind]]\nkeys = \"a\"\ntext = \"y\"\n")
            .unwrap_err()
            .contains("already used"));
        assert!(parse("[[bind]]\nkeys = \"A\"\ntxt = \"x\"\n").is_err());
        assert!(parse("[[bind]]\nkeys = \"A\"\ntext = \"x\"\ncursor = -2000000000\n").unwrap_err().contains("cursor"));
    }
}
