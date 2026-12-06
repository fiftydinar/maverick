//! Latin ↔ Cyrillic transliteration for launcher queries and names.
//!
//! The mapping follows the Serbian Latin alphabet first, with the common
//! Russian/Ukrainian digraphs also accepted. Queries can be typed in either
//! script: a Latin query is converted to Cyrillic and a Cyrillic query to
//! Latin, so one search box reaches both app names and desktop ids.

/// True when `text` contains any Cyrillic letter.
pub fn has_cyrillic(text: &str) -> bool {
    text.chars().any(is_cyrillic)
}

fn is_cyrillic(ch: char) -> bool {
    matches!(ch, '\u{0400}'..='\u{04FF}' | '\u{0500}'..='\u{052F}')
}

/// Convert to the other script. Text that mixes scripts keeps the characters
/// that have no mapping.
pub fn transliterate(text: &str) -> String {
    if has_cyrillic(text) {
        to_latin(text)
    } else {
        to_cyrillic(text)
    }
}

/// Lowercase Latin form with Serbian diacritics removed. This is what lets a
/// `s` query match `š`/`ш`, or `c` match `č`/`ч`.
pub fn fold(text: &str) -> String {
    let latin = if has_cyrillic(text) {
        to_latin(text)
    } else {
        text.to_string()
    };

    latin
        .chars()
        .map(|ch| match ch {
            'č' | 'ć' => 'c',
            'š' => 's',
            'ž' => 'z',
            'đ' => 'd',
            'Č' | 'Ć' => 'C',
            'Š' => 'S',
            'Ž' => 'Z',
            'Đ' => 'D',
            other => other,
        })
        .collect::<String>()
        .to_lowercase()
}

pub(crate) fn to_cyrillic(text: &str) -> String {
    // Longest sequences first: `shch` must win over `sh`, `dž` over `d`.
    const DIGRAPHS: &[(&str, char)] = &[
        ("shch", 'щ'),
        ("Shch", 'Щ'),
        ("SHCH", 'Щ'),
        ("dž", 'џ'),
        ("Dž", 'Џ'),
        ("DŽ", 'Џ'),
        ("lj", 'љ'),
        ("Lj", 'Љ'),
        ("LJ", 'Љ'),
        ("nj", 'њ'),
        ("Nj", 'Њ'),
        ("NJ", 'Њ'),
        ("dj", 'ђ'),
        ("Dj", 'Ђ'),
        ("DJ", 'Ђ'),
        ("zh", 'ж'),
        ("Zh", 'Ж'),
        ("ZH", 'Ж'),
        ("kh", 'х'),
        ("Kh", 'Х'),
        ("KH", 'Х'),
        ("sh", 'ш'),
        ("Sh", 'Ш'),
        ("SH", 'Ш'),
        ("ch", 'ч'),
        ("Ch", 'Ч'),
        ("CH", 'Ч'),
        ("ts", 'ц'),
        ("Ts", 'Ц'),
        ("TS", 'Ц'),
        ("yo", 'ё'),
        ("Yo", 'Ё'),
        ("YO", 'Ё'),
        ("ye", 'є'),
        ("Ye", 'Є'),
        ("YE", 'Є'),
        ("yi", 'ї'),
        ("Yi", 'Ї'),
        ("YI", 'Ї'),
        ("yu", 'ю'),
        ("Yu", 'Ю'),
        ("YU", 'Ю'),
        ("ya", 'я'),
        ("Ya", 'Я'),
        ("YA", 'Я'),
        ("o'", 'ў'),
        ("O'", 'Ў'),
        ("g'", 'ғ'),
        ("G'", 'Ғ'),
    ];

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;

    while index < chars.len() {
        let matched = DIGRAPHS.iter().find(|(pattern, _)| {
            let mut sequence = pattern.chars();
            let mut cursor = index;
            loop {
                match sequence.next() {
                    Some(expected) => {
                        if chars.get(cursor).copied() != Some(expected) {
                            break false;
                        }
                        cursor += 1;
                    }
                    None => break true,
                }
            }
        });

        if let Some((pattern, replacement)) = matched {
            out.push(*replacement);
            index += pattern.chars().count();
            continue;
        }

        out.push(match chars[index] {
            'a' => 'а',
            'b' => 'б',
            'v' => 'в',
            'g' => 'г',
            'd' => 'д',
            'đ' => 'ђ',
            'e' => 'е',
            'ž' => 'ж',
            'z' => 'з',
            'i' => 'и',
            'j' => 'ј',
            'k' => 'к',
            'l' => 'л',
            'm' => 'м',
            'n' => 'н',
            'o' => 'о',
            'p' => 'п',
            'r' => 'р',
            's' => 'с',
            't' => 'т',
            'ć' => 'ћ',
            'u' => 'у',
            'f' => 'ф',
            'h' => 'х',
            'c' => 'ц',
            'č' => 'ч',
            'š' => 'ш',
            'y' => 'ы',
            'q' => 'қ',
            'x' => 'х',
            'A' => 'А',
            'B' => 'Б',
            'V' => 'В',
            'G' => 'Г',
            'D' => 'Д',
            'Đ' => 'Ђ',
            'E' => 'Е',
            'Ž' => 'Ж',
            'Z' => 'З',
            'I' => 'И',
            'J' => 'Ј',
            'K' => 'К',
            'L' => 'Л',
            'M' => 'М',
            'N' => 'Н',
            'O' => 'О',
            'P' => 'П',
            'R' => 'Р',
            'S' => 'С',
            'T' => 'Т',
            'Ć' => 'Ћ',
            'U' => 'У',
            'F' => 'Ф',
            'H' => 'Х',
            'C' => 'Ц',
            'Č' => 'Ч',
            'Š' => 'Ш',
            'Y' => 'Ы',
            'Q' => 'Қ',
            'X' => 'Х',
            other => other,
        });
        index += 1;
    }

    out
}

pub(crate) fn to_latin(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'А' => out.push('A'),
            'Б' => out.push('B'),
            'В' => out.push('V'),
            'Г' => out.push('G'),
            'Д' => out.push('D'),
            'Ђ' => out.push('Đ'),
            'Е' => out.push('E'),
            'Ж' => out.push('Ž'),
            'З' => out.push('Z'),
            'И' => out.push('I'),
            'Ј' => out.push('J'),
            'К' => out.push('K'),
            'Л' => out.push('L'),
            'Љ' => out.push_str("Lj"),
            'М' => out.push('M'),
            'Н' => out.push('N'),
            'Њ' => out.push_str("Nj"),
            'О' => out.push('O'),
            'П' => out.push('P'),
            'Р' => out.push('R'),
            'С' => out.push('S'),
            'Т' => out.push('T'),
            'Ћ' => out.push('Ć'),
            'У' => out.push('U'),
            'Ф' => out.push('F'),
            'Х' => out.push('H'),
            'Ц' => out.push('C'),
            'Ч' => out.push('Č'),
            'Џ' => out.push_str("Dž"),
            'Ш' => out.push('Š'),
            'а' => out.push('a'),
            'б' => out.push('b'),
            'в' => out.push('v'),
            'г' => out.push('g'),
            'д' => out.push('d'),
            'ђ' => out.push('đ'),
            'е' => out.push('e'),
            'ж' => out.push('ž'),
            'з' => out.push('z'),
            'и' => out.push('i'),
            'ј' => out.push('j'),
            'к' => out.push('k'),
            'л' => out.push('l'),
            'љ' => out.push_str("lj"),
            'м' => out.push('m'),
            'н' => out.push('n'),
            'њ' => out.push_str("nj"),
            'о' => out.push('o'),
            'п' => out.push('p'),
            'р' => out.push('r'),
            'с' => out.push('s'),
            'т' => out.push('t'),
            'ћ' => out.push('ć'),
            'у' => out.push('u'),
            'ф' => out.push('f'),
            'х' => out.push('h'),
            'ц' => out.push('c'),
            'ч' => out.push('č'),
            'џ' => out.push_str("dž"),
            'ш' => out.push('š'),
            'ё' => out.push_str("yo"),
            'Ё' => out.push_str("Yo"),
            'є' => out.push_str("ye"),
            'Є' => out.push_str("Ye"),
            'і' => out.push('i'),
            'І' => out.push('I'),
            'ї' => out.push_str("yi"),
            'Ї' => out.push_str("Yi"),
            'ґ' => out.push('g'),
            'Ґ' => out.push('G'),
            'ў' => out.push_str("o'"),
            'Ў' => out.push_str("O'"),
            'қ' => out.push('q'),
            'Қ' => out.push('Q'),
            'ғ' => out.push_str("g'"),
            'Ғ' => out.push_str("G'"),
            'ҳ' => out.push('h'),
            'Ҳ' => out.push('H'),
            'й' => out.push('j'),
            'Й' => out.push('J'),
            'ы' => out.push('y'),
            'Ы' => out.push('Y'),
            'ь' | 'Ь' | 'ъ' | 'Ъ' => {}
            'щ' => out.push_str("shch"),
            'Щ' => out.push_str("Shch"),
            'э' => out.push('e'),
            'Э' => out.push('E'),
            'я' => out.push_str("ya"),
            'Я' => out.push_str("Ya"),
            'ю' => out.push_str("yu"),
            'Ю' => out.push_str("Yu"),
            'ҷ' => out.push_str("ch"),
            'Ҷ' => out.push_str("Ch"),
            'ӣ' => out.push('i'),
            'Ӣ' => out.push('I'),
            'ӯ' => out.push('u'),
            'Ӯ' => out.push('U'),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_and_cyrillic_round_trip_common_names() {
        assert_eq!(transliterate("Filter"), "Филтер");
        assert_eq!(transliterate("Филтер"), "Filter");
        assert_eq!(transliterate("Njegoš"), "Његош");
        assert_eq!(transliterate("Његош"), "Njegoš");
        assert_eq!(transliterate("džem"), "џем");
        assert_eq!(transliterate("x"), "х");
    }

    #[test]
    fn folding_removes_serbian_diacritics() {
        assert_eq!(fold("Čuk"), "cuk");
        assert_eq!(fold("Шума"), "suma");
        assert_eq!(fold("Đorđe"), "dorde");
    }
}
