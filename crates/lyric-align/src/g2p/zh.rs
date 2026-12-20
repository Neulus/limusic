//! Mandarin: one pinyin syllable per character (the `pinyin` crate romanize.rs uses), pinyin to
//! broad IPA with the model's syllable tables.

use pinyin::ToPinyin;

const INITIALS: [(&str, &str); 23] = [
    ("zh", "ʈʂ"),
    ("ch", "ʈʂʰ"),
    ("sh", "ʂ"),
    ("b", "p"),
    ("p", "pʰ"),
    ("m", "m"),
    ("f", "f"),
    ("d", "t"),
    ("t", "tʰ"),
    ("n", "n"),
    ("l", "l"),
    ("g", "k"),
    ("k", "kʰ"),
    ("h", "x"),
    ("j", "tɕ"),
    ("q", "tɕʰ"),
    ("x", "ɕ"),
    ("r", "ɻ"),
    ("z", "ts"),
    ("c", "tsʰ"),
    ("s", "s"),
    ("y", "j"),
    ("w", "w"),
];

fn final_ipa(f: &str) -> Option<&'static str> {
    Some(match f {
        "a" => "a",
        "o" => "o",
        "e" => "ɤ",
        "i" => "i",
        "u" => "u",
        "v" | "ü" => "y",
        "ai" => "ai",
        "ei" => "ei",
        "ao" => "ɑu",
        "ou" => "ou",
        "an" => "an",
        "en" => "ən",
        "ang" => "ɑŋ",
        "eng" => "əŋ",
        "ong" => "uŋ",
        "er" => "ɚ",
        "ia" => "ja",
        "ie" => "je",
        "iao" => "jɑu",
        "iu" | "iou" => "jou",
        "ian" => "jɛn",
        "in" => "in",
        "iang" => "jɑŋ",
        "ing" => "iŋ",
        "iong" => "juŋ",
        "ua" => "wa",
        "uo" => "wo",
        "uai" => "wai",
        "ui" | "uei" => "wei",
        "uan" => "wan",
        "un" | "uen" => "wən",
        "uang" => "wɑŋ",
        "ueng" => "wəŋ",
        "ve" | "üe" => "ɥe",
        "van" | "üan" => "ɥɛn",
        "vn" | "ün" => "yn",
        _ => return None,
    })
}

fn final_or_raw(f: &str) -> String {
    final_ipa(f).map_or_else(|| f.to_owned(), str::to_owned)
}

pub fn syllable_to_ipa(syl: &str) -> String {
    let s = syl.trim().to_lowercase();
    if s.is_empty() || !s.chars().all(char::is_alphabetic) {
        return String::new();
    }
    match s.as_str() {
        "zhi" => return "ʈʂɨ".into(),
        "chi" => return "ʈʂʰɨ".into(),
        "shi" => return "ʂɨ".into(),
        "ri" => return "ɻɨ".into(),
        "zi" => return "tsɨ".into(),
        "ci" => return "tsʰɨ".into(),
        "si" => return "sɨ".into(),
        "yi" => return "i".into(),
        "wu" => return "u".into(),
        "yu" => return "y".into(),
        _ => {}
    }
    if let Some(rest) = s.strip_prefix("yu") {
        return final_ipa(&format!("ü{rest}")).map_or_else(|| format!("y{rest}"), str::to_owned);
    }
    if let Some(rest) = s.strip_prefix("yi") {
        return final_or_raw(&format!("i{rest}"));
    }
    if let Some(rest) = s.strip_prefix("wu") {
        return final_or_raw(&format!("u{rest}"));
    }
    let mut initial = "";
    let mut rest = s.as_str();
    for (p, ipa) in INITIALS {
        if let Some(r) = rest.strip_prefix(p) {
            initial = ipa;
            rest = r;
            break;
        }
    }
    // After j, q, x a written u is ü.
    let rest = if matches!(initial, "tɕ" | "tɕʰ" | "ɕ") && rest.starts_with('u') {
        format!("ü{}", &rest[1..])
    } else {
        rest.to_owned()
    };
    format!("{initial}{}", final_or_raw(&rest))
}

/// Broad IPA of the Han characters in `word`.
pub fn to_ipa(word: &str) -> String {
    word.to_pinyin().flatten().map(|p| syllable_to_ipa(p.plain())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syllables() {
        assert_eq!(syllable_to_ipa("zhong"), "ʈʂuŋ");
        assert_eq!(syllable_to_ipa("xue"), "ɕɥe");
        assert_eq!(syllable_to_ipa("shi"), "ʂɨ");
        assert_eq!(to_ipa("你好"), "nixɑu");
    }
}
