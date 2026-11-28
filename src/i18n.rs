//! UI text. Each language is one file in locales/, compiled into the exe.
//!
//! To add a language: copy locales/en.toml to locales/<code>.toml and translate it, add a line to
//! `SOURCES`, and add the language to docs/tutorial.html (the tests check both stay in sync).
//! Config error details stay in English: they quote config syntax.

use serde::Deserialize;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

/// One language's text. Every field is required, so a locale file missing a key fails the tests.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Strings {
    /// The language's own name, shown in the picker ("Українська", "Deutsch").
    pub name: String,
    pub pause: String,
    pub edit: String,
    pub folder: String,
    pub reload: String,
    pub guide: String,
    pub language: String,
    pub system_default: String,
    pub autostart: String,
    pub quit: String,
    /// Tray tooltip; `{n}` is the number of shortcuts.
    pub tip_count: String,
    pub tip_paused: String,
    pub reloaded_title: String,
    /// `{n}` is the number of shortcuts.
    pub reloaded_body: String,
    pub config_error_title: String,
    pub running_title: String,
    pub running_body: String,
    pub welcome_body: String,
    pub guide_missing_title: String,
    pub guide_missing_body: String,
    pub autostart_error: String,
}

pub struct Locale {
    /// Two-letter code; also what docs/tutorial.html takes as ?lang=.
    pub code: &'static str,
    /// Windows primary language id (low 10 bits of a LANGID), for "System default".
    primary_lang: u16,
    pub strings: Strings,
}

/// English first: it's the fallback when Windows uses a language we don't have.
const SOURCES: [(&str, u16, &str); 7] = [
    ("en", 0x09, include_str!("../locales/en.toml")),
    ("uk", 0x22, include_str!("../locales/uk.toml")),
    ("es", 0x0A, include_str!("../locales/es.toml")),
    ("pt", 0x16, include_str!("../locales/pt.toml")),
    ("fr", 0x0C, include_str!("../locales/fr.toml")),
    ("de", 0x07, include_str!("../locales/de.toml")),
    ("pl", 0x15, include_str!("../locales/pl.toml")),
];

pub fn locales() -> &'static [Locale] {
    static LOCALES: OnceLock<Vec<Locale>> = OnceLock::new();
    LOCALES.get_or_init(|| {
        SOURCES
            .iter()
            .map(|&(code, primary_lang, src)| Locale {
                code,
                primary_lang,
                strings: toml::from_str(src).unwrap_or_else(|e| panic!("locales/{code}.toml: {e}")),
            })
            .collect()
    })
}

const FOLLOW_SYSTEM: usize = usize::MAX;
/// The user's pick: an index into `locales()`, or FOLLOW_SYSTEM.
static PREFERENCE: AtomicUsize = AtomicUsize::new(FOLLOW_SYSTEM);

fn index_for_windows_language(primary: u16) -> usize {
    locales().iter().position(|l| l.primary_lang == primary).unwrap_or(0)
}

/// The language "System default" resolves to.
pub fn system_index() -> usize {
    index_for_windows_language(unsafe { GetUserDefaultUILanguage() } & 0x3FF)
}

/// The language picked in the menu, or None when following Windows.
pub fn preference() -> Option<usize> {
    Some(PREFERENCE.load(Relaxed)).filter(|&i| i != FOLLOW_SYSTEM)
}

/// Sets the language by code ("uk"), or follows Windows for None or an unknown code.
pub fn set_preference(code: Option<&str>) {
    let index = code.and_then(|c| locales().iter().position(|l| l.code == c));
    PREFERENCE.store(index.unwrap_or(FOLLOW_SYSTEM), Relaxed);
}

pub fn current() -> &'static Locale {
    &locales()[preference().unwrap_or_else(system_index)]
}

pub fn tr() -> &'static Strings {
    &current().strings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_locale_parses_with_every_key() {
        // Parsing is what enforces "all keys present, no unknown keys".
        assert_eq!(locales().len(), SOURCES.len());
        for l in locales() {
            let s = &l.strings;
            assert!(s.tip_count.contains("{n}") && s.reloaded_body.contains("{n}"), "{}: missing {{n}}", l.code);
            assert!(s.tip_count.chars().count() < 64, "{}: tooltip too long for the tray", l.code);
        }
    }

    #[test]
    fn names_and_codes_are_unique() {
        for (i, a) in locales().iter().enumerate() {
            for b in &locales()[i + 1..] {
                assert_ne!(a.code, b.code);
                assert_ne!(a.strings.name, b.strings.name);
            }
        }
    }

    #[test]
    fn windows_language_mapping() {
        assert_eq!(locales()[index_for_windows_language(0x22)].code, "uk");
        assert_eq!(locales()[index_for_windows_language(0x16)].code, "pt");
        assert_eq!(locales()[index_for_windows_language(0x11)].code, "en"); // Japanese → fallback
    }

    #[test]
    fn preference() {
        set_preference(Some("de"));
        assert_eq!(current().code, "de");
        set_preference(Some("xx"));
        assert_eq!(super::preference(), None); // unknown → follow Windows
        set_preference(None);
        assert_eq!(super::preference(), None);
    }

    /// The guide tells people what to click, so it must use the menu's exact words.
    #[test]
    fn guide_uses_the_menu_names() {
        let guide = include_str!("../docs/tutorial.html");
        for l in locales() {
            assert!(guide.contains(&format!("\n  {}: {{", l.code)), "guide has no `{}` section", l.code);
            let s = &l.strings;
            for item in [&s.pause, &s.edit, &s.folder, &s.reload, &s.guide, &s.language, &s.autostart, &s.quit] {
                assert!(guide.contains(&format!("\"{item}\"")), "{}: guide doesn't mention \"{item}\"", l.code);
            }
        }
    }
}
