//! Launcher query matching.
//!
//! A query may be typed in either script, with or without Serbian diacritics,
//! and small typos are accepted. Transliteration and folding happen on the
//! query, not by rewriting the application index, so a desktop file keeps its
//! real display name.

use strsim::levenshtein;

use crate::desktop::DesktopEntry;
use crate::translit;

/// Whether one desktop entry matches the raw launcher query.
pub fn matches(entry: &DesktopEntry, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }

    let alternate = translit::transliterate(&query);
    let folded = translit::fold(&query);
    let queries = [&query, &alternate, &folded];

    let name = entry.name.to_lowercase();
    let id = entry.id.to_lowercase();
    let executable = entry.executable.to_lowercase();
    let name_folded = translit::fold(&name);
    let id_folded = translit::fold(&id);
    let executable_folded = translit::fold(&executable);

    let direct = |needle: &str| {
        name.contains(needle)
            || id.contains(needle)
            || executable.contains(needle)
            || name_folded.contains(needle)
            || id_folded.contains(needle)
            || executable_folded.contains(needle)
    };

    if queries.iter().any(|needle| direct(needle)) {
        return true;
    }

    // Fuzzy matching is only useful once the query is long enough to have a
    // shape of its own; two-letter queries would otherwise pull in everything.
    let length = query.chars().count();
    if length < 4 {
        return false;
    }
    let max_distance = (length / 3).max(2);

    let haystacks = [
        name.as_str(),
        id.as_str(),
        executable.as_str(),
        name_folded.as_str(),
        id_folded.as_str(),
        executable_folded.as_str(),
    ];

    queries.iter().any(|needle| {
        haystacks
            .iter()
            .any(|haystack| levenshtein(needle, haystack) <= max_distance)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, id: &str, executable: &str) -> DesktopEntry {
        DesktopEntry {
            id: id.into(),
            name: name.into(),
            exec: executable.into(),
            executable: executable.into(),
            icon: String::new(),
            wm_class: None,
            actions: Vec::new(),
        }
    }

    #[test]
    fn latin_query_matches_a_cyrillic_name_and_back() {
        let cyrillic = entry("Ватрослав", "vatroslav", "vatroslav");
        let latin = entry("Vatroslav", "vatroslav", "vatroslav");

        assert!(matches(&cyrillic, "vatroslav"));
        assert!(matches(&latin, "Ватрослав"));
        assert!(matches(&cyrillic, "VATROSLAV"));
    }

    #[test]
    fn diacritics_can_be_omitted() {
        let entry = entry("Čuk", "cuk", "cuk");
        assert!(matches(&entry, "cuk"));
        assert!(matches(&entry, "Čuk"));
    }

    #[test]
    fn a_small_typo_still_finds_the_entry() {
        let entry = entry("Firefox", "firefox", "firefox");
        assert!(matches(&entry, "fierfox"));
        assert!(!matches(&entry, "zzzzzz"));
    }

    #[test]
    fn short_queries_do_not_use_fuzzy_matching() {
        let entry = entry("Files", "files", "files");
        assert!(matches(&entry, "fi"));
        assert!(!matches(&entry, "xy"));
    }
}
