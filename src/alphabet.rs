//! Alphabetical application index for the launcher.
//!
//! The desktop index is ordered by the active locale, not by UTF-8 code point.
//! Latin and Cyrillic names are transliterated to the script used by the
//! system language, so "Ana", "Ана", "Vatroslav" and "Ватрослав" share one
//! alphabet instead of being two separate blocks.
//!
//! Other scripts keep their own characters. There is no hardcoded alphabet:
//! the section labels are the first letters that actually occur, in the order
//! the locale collates them. For scripts without a simple alphabet index (Han,
//! kana, Hangul, Devanagari, …) this gives a first-character index; a dedicated
//! pinyin/kana/varnamala index would be a separate table.

use std::ffi::CString;
use std::sync::Once;

use crate::desktop::DesktopEntry;
use crate::translit;

/// Languages whose normal writing system is Cyrillic for this purpose.
const CYRILLIC: &[&str] = &[
    "ab", "av", "ba", "be", "bg", "bua", "ce", "chm", "cv", "dar", "inh", "kbd", "kk", "koi",
    "kom", "kum", "kv", "ky", "lbe", "lez", "mdf", "mhr", "mk", "mn", "mrj", "myv", "nog", "os",
    "ru", "sah", "sel", "sr", "tab", "tg", "tly", "tt", "udm", "uk", "xal",
];

/// Languages whose normal writing system is not Latin or Cyrillic. They keep
/// their own first characters and are sorted by the locale collation.
const NATIVE: &[&str] = &[
    "am", "ar", "as", "awa", "bn", "bo", "brx", "doi", "dv", "dz", "el", "fa", "gu", "he", "hi",
    "hy", "ja", "ka", "km", "kn", "kok", "ko", "ks", "lo", "mai", "ml", "mni", "mr", "my", "ne",
    "or", "pa", "ps", "sa", "sat", "sd", "si", "ta", "te", "th", "ti", "ug", "ur", "yi", "zh",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Script {
    Latin,
    Cyrillic,
    Native,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Section {
    pub(crate) label: String,
    pub(crate) first: usize,
}

/// Order the entries for the launcher's unfiltered list and return the first
/// index of every section.
pub(crate) fn ordered_entries(entries: &[DesktopEntry]) -> (Vec<usize>, Vec<Section>) {
    ordered_entries_for(entries, locale_script())
}

fn ordered_entries_for(entries: &[DesktopEntry], script: Script) -> (Vec<usize>, Vec<Section>) {
    struct Row {
        hash: bool,
        label_key: Vec<u8>,
        name_key: Vec<u8>,
        index: usize,
        label: String,
    }

    let mut rows: Vec<Row> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let name = sort_name(&entry.name, script);
            let label = section_label(&name);
            Row {
                hash: label == "#",
                label_key: collation_key(&label),
                name_key: collation_key(&name),
                index,
                label,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        a.hash
            .cmp(&b.hash)
            .then_with(|| a.label_key.cmp(&b.label_key))
            .then_with(|| a.name_key.cmp(&b.name_key))
            .then_with(|| a.index.cmp(&b.index))
    });

    let mut filtered = Vec::with_capacity(rows.len());
    let mut sections: Vec<Section> = Vec::new();
    for row in rows {
        if sections
            .last()
            .is_none_or(|section| section.label != row.label)
        {
            sections.push(Section {
                label: row.label,
                first: filtered.len(),
            });
        }
        filtered.push(row.index);
    }

    (filtered, sections)
}

/// The side strip shows every initial that actually occurs in the desktop
/// entries, in collation order. It is independent of whether the list is long
/// enough to need a scrollbar.
pub(crate) fn index_labels(sections: &[Section]) -> Vec<String> {
    sections
        .iter()
        .map(|section| section.label.clone())
        .collect()
}

fn sort_name(name: &str, script: Script) -> String {
    let name = name.trim_start_matches(|ch: char| !ch.is_alphanumeric());
    let converted = match script {
        Script::Latin => translit::to_latin(name),
        Script::Cyrillic => translit::to_cyrillic(name),
        Script::Native => name.to_string(),
    };
    converted.to_lowercase()
}

fn section_label(name: &str) -> String {
    let Some(ch) = name.chars().find(|ch| ch.is_alphanumeric()) else {
        return "#".into();
    };
    if ch.is_alphabetic() {
        ch.to_uppercase().collect()
    } else {
        "#".into()
    }
}

fn locale_script() -> Script {
    for name in ["LC_ALL", "LC_COLLATE", "LANG"] {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty()
        {
            return script_for_locale(&value);
        }
    }
    Script::Latin
}

fn script_for_locale(locale: &str) -> Script {
    let locale = locale.to_ascii_lowercase();
    let (base, variant) = locale
        .split_once('@')
        .map_or((locale.as_str(), ""), |(base, variant)| (base, variant));
    let language = base.split(['_', '.']).next().unwrap_or("");

    if language == "sr" && variant == "latin" {
        return Script::Latin;
    }
    if CYRILLIC.contains(&language) {
        Script::Cyrillic
    } else if NATIVE.contains(&language) {
        Script::Native
    } else {
        Script::Latin
    }
}

fn collation_key(value: &str) -> Vec<u8> {
    init_locale();
    let Ok(value) = CString::new(value) else {
        return value.as_bytes().to_vec();
    };

    let mut size = 128;
    loop {
        let mut buffer = vec![0u8; size];
        // SAFETY: `buffer` is writable for `buffer.len()` bytes and `value` is
        // a valid NUL-terminated C string.
        let needed =
            unsafe { libc::strxfrm(buffer.as_mut_ptr().cast(), value.as_ptr(), buffer.len()) };
        if needed < buffer.len() {
            buffer.truncate(needed);
            return buffer;
        }
        size = needed.saturating_add(1);
    }
}

fn init_locale() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // SAFETY: an empty string asks libc to take the collation locale from
        // the environment; the pointer is valid for the call.
        unsafe {
            libc::setlocale(libc::LC_COLLATE, c"".as_ptr());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, id: &str) -> DesktopEntry {
        DesktopEntry {
            id: id.into(),
            name: name.into(),
            exec: id.into(),
            executable: id.into(),
            icon: String::new(),
            wm_class: None,
            actions: Vec::new(),
            appimage: None,
        }
    }

    fn labels(sections: &[Section]) -> Vec<&str> {
        sections
            .iter()
            .map(|section| section.label.as_str())
            .collect()
    }

    #[test]
    fn locale_scripts_follow_the_language() {
        assert_eq!(script_for_locale("en_US.UTF-8"), Script::Latin);
        assert_eq!(script_for_locale("sr_RS.UTF-8"), Script::Cyrillic);
        assert_eq!(script_for_locale("sr_RS.UTF-8@latin"), Script::Latin);
        assert_eq!(script_for_locale("ru_RU.UTF-8"), Script::Cyrillic);
        assert_eq!(script_for_locale("ar_EG.UTF-8"), Script::Native);
        assert_eq!(script_for_locale("zh_CN.UTF-8"), Script::Native);
    }

    #[test]
    fn latin_target_puts_cyrillic_and_latin_under_the_same_letter() {
        let entries = [
            entry("Ватрослав", "vatroslav"),
            entry("Ana", "ana"),
            entry("Vatroslav", "vatroslav"),
            entry("123", "numbers"),
        ];

        let (ordered, sections) = ordered_entries_for(&entries, Script::Latin);
        assert_eq!(labels(&sections), ["A", "V", "#"]);

        let v_start = ordered
            .iter()
            .position(|index| entries[*index].name == "Ватрослав")
            .unwrap();
        let v_end = ordered
            .iter()
            .position(|index| entries[*index].name == "Vatroslav")
            .unwrap();
        assert_eq!(v_start.abs_diff(v_end), 1);
    }

    #[test]
    fn cyrillic_target_puts_latin_and_cyrillic_under_the_same_letter() {
        let entries = [
            entry("Ana", "ana"),
            entry("Ватрослав", "vatroslav"),
            entry("Vatroslav", "vatroslav"),
        ];

        let (ordered, sections) = ordered_entries_for(&entries, Script::Cyrillic);
        assert_eq!(labels(&sections), ["А", "В"]);

        let v_start = ordered
            .iter()
            .position(|index| entries[*index].name == "Ватрослав")
            .unwrap();
        let v_end = ordered
            .iter()
            .position(|index| entries[*index].name == "Vatroslav")
            .unwrap();
        assert_eq!(v_start.abs_diff(v_end), 1);
    }

    #[test]
    fn native_scripts_keep_their_own_labels() {
        let entries = [entry("تطبيق", "app"), entry("برنامج", "program")];

        let (_, sections) = ordered_entries_for(&entries, Script::Native);
        assert_eq!(sections.len(), 2);
        assert!(sections.iter().all(|section| section.label != "#"));
        assert!(sections.iter().all(|section| !section.label.is_ascii()));
    }

    #[test]
    fn numbers_and_symbols_are_one_section_at_the_end() {
        let entries = [
            entry("123", "numbers"),
            entry("!!!", "symbols"),
            entry("Alpha", "alpha"),
        ];

        let (_, sections) = ordered_entries_for(&entries, Script::Latin);
        assert_eq!(labels(&sections), ["A", "#"]);
        assert_eq!(sections.last().unwrap().label, "#");
    }
}
