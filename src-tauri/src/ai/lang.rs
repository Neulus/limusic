//! Fork: target languages for AI translation. Codes are the app's BCP-47-ish ids (`ko`,
//! `zh-Hans`, `pt-BR`, the same ids the UI stores in the `locale` setting), and the cache key
//! (contract §2) uses them as they come out of [`normalize`].

/// `zh_hans` / `ZH-hans` / `pt_br` → `zh-Hans` / `pt-BR`: language lowercase, a 4-letter subtag
/// (script) title-cased, a 2-letter or 3-digit subtag (region) uppercased, anything else lowercase.
/// `None` for an empty or malformed tag.
pub fn normalize(tag: &str) -> Option<String> {
    let tag = tag.trim();
    if tag.is_empty() || tag.len() > 35 {
        return None;
    }
    let mut out = String::with_capacity(tag.len());
    for (i, part) in tag.split(['-', '_']).enumerate() {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        if i == 0 {
            if !(2..=3).contains(&part.len()) || !part.chars().all(|c| c.is_ascii_alphabetic()) {
                return None;
            }
            out.push_str(&part.to_ascii_lowercase());
            continue;
        }
        out.push('-');
        let alpha = part.chars().all(|c| c.is_ascii_alphabetic());
        let digits = part.chars().all(|c| c.is_ascii_digit());
        if part.len() == 4 && alpha {
            out.push_str(&part[..1].to_ascii_uppercase());
            out.push_str(&part[1..].to_ascii_lowercase());
        } else if (part.len() == 2 && alpha) || (part.len() == 3 && digits) {
            out.push_str(&part.to_ascii_uppercase());
        } else {
            out.push_str(&part.to_ascii_lowercase());
        }
    }
    Some(out)
}

/// The language's English name for the prompt: the UI's languages and the common others.
/// Unknown codes are named by the code itself, which models read fine.
pub fn english_name(code: &str) -> String {
    let name = match code {
        "zh-Hans" | "zh-CN" | "zh-SG" => "Chinese (Simplified)",
        "zh-Hant" | "zh-TW" | "zh-HK" | "zh-MO" => "Chinese (Traditional)",
        "pt-BR" => "Portuguese (Brazil)",
        "pt-PT" => "Portuguese (Portugal)",
        "en-US" => "English (US)",
        "en-GB" => "English (UK)",
        "es-419" | "es-MX" => "Spanish (Latin America)",
        "es-ES" => "Spanish (Spain)",
        "fr-CA" => "French (Canada)",
        _ => match code.split('-').next().unwrap_or(code) {
            "ar" => "Arabic",
            "bg" => "Bulgarian",
            "bn" => "Bengali",
            "ca" => "Catalan",
            "cs" => "Czech",
            "da" => "Danish",
            "de" => "German",
            "el" => "Greek",
            "en" => "English",
            "es" => "Spanish",
            "et" => "Estonian",
            "fa" => "Persian",
            "fi" => "Finnish",
            "fil" | "tl" => "Filipino",
            "fr" => "French",
            "he" | "iw" => "Hebrew",
            "hi" => "Hindi",
            "hr" => "Croatian",
            "hu" => "Hungarian",
            "id" => "Indonesian",
            "it" => "Italian",
            "ja" => "Japanese",
            "ko" => "Korean",
            "lt" => "Lithuanian",
            "lv" => "Latvian",
            "ml" => "Malayalam",
            "ms" => "Malay",
            "nb" | "no" => "Norwegian",
            "nl" => "Dutch",
            "pl" => "Polish",
            "pt" => "Portuguese",
            "ro" => "Romanian",
            "ru" => "Russian",
            "sk" => "Slovak",
            "sl" => "Slovenian",
            "sq" => "Albanian",
            "sr" => "Serbian",
            "sv" => "Swedish",
            "ta" => "Tamil",
            "te" => "Telugu",
            "th" => "Thai",
            "tr" => "Turkish",
            "uk" => "Ukrainian",
            "ur" => "Urdu",
            "vi" => "Vietnamese",
            "zh" => "Chinese",
            _ => return code.to_owned(),
        },
    };
    name.to_owned()
}

/// Writing systems the quick same-language check tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Latin,
    Hangul,
    Kana,
    Han,
    Cyrillic,
    Greek,
    Arabic,
    Hebrew,
    Thai,
    Devanagari,
    Tamil,
    Malayalam,
    Other,
}

pub fn script_of(c: char) -> Option<Script> {
    if !c.is_alphabetic() {
        return None;
    }
    let s = match c as u32 {
        0x0041..=0x024F | 0x1E00..=0x1EFF => Script::Latin,
        0x0370..=0x03FF | 0x1F00..=0x1FFF => Script::Greek,
        0x0400..=0x052F => Script::Cyrillic,
        0x0590..=0x05FF => Script::Hebrew,
        0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => Script::Arabic,
        0x0900..=0x097F => Script::Devanagari,
        0x0B80..=0x0BFF => Script::Tamil,
        0x0D00..=0x0D7F => Script::Malayalam,
        0x0E00..=0x0E7F => Script::Thai,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF => Script::Hangul,
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D => Script::Kana,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => Script::Han,
        _ => Script::Other,
    };
    Some(s)
}

/// Whether one line reads as the target language by its script alone. `None` when the target is
/// written in a script this check can't tell apart from other languages (Latin), or the line has
/// no letters.
fn line_in_target(target: &str, line: &str) -> Option<bool> {
    let lang = target.split('-').next().unwrap_or(target);
    let mut counts = [0usize; 13];
    let mut letters = 0usize;
    for c in line.chars() {
        if let Some(s) = script_of(c) {
            counts[s as usize] += 1;
            letters += 1;
        }
    }
    if letters == 0 {
        return None;
    }
    let n = |s: Script| counts[s as usize];
    let most = |s: Script| n(s) * 2 > letters;
    let has = |set: &str| line.chars().any(|c| set.contains(c.to_lowercase().next().unwrap_or(c)));
    let yes = match lang {
        "ko" => most(Script::Hangul),
        // Japanese mixes kanji and kana; Chinese has no kana.
        "ja" => n(Script::Kana) > 0 && (n(Script::Kana) + n(Script::Han)) * 2 > letters,
        "zh" => most(Script::Han) && n(Script::Kana) == 0 && n(Script::Hangul) == 0,
        "ru" => most(Script::Cyrillic) && !has("іїєґў"),
        "uk" => most(Script::Cyrillic) && !has("ыэъё"),
        "bg" => most(Script::Cyrillic) && !has("ыэёіїєґ"),
        "sr" | "mk" | "be" | "kk" => most(Script::Cyrillic),
        "el" => most(Script::Greek),
        "ar" | "fa" | "ur" => most(Script::Arabic),
        "he" | "iw" | "yi" => most(Script::Hebrew),
        "th" => most(Script::Thai),
        "hi" | "mr" | "ne" => most(Script::Devanagari),
        "ta" => most(Script::Tamil),
        "ml" => most(Script::Malayalam),
        _ => return None,
    };
    Some(yes)
}

/// The quick check before asking a model: the lyrics are already in `target` when at least 90% of
/// their lines with letters are written in the target's script. Only for languages with a script
/// of their own; a Latin-script target always goes to the model (which leaves lines already in
/// the target language untranslated). A mixed lyric (a K-pop song's English hook) still goes too,
/// so its other-language lines get translated.
pub fn already_in(target: &str, lines: &[String]) -> bool {
    let (mut lettered, mut same) = (0usize, 0usize);
    for line in lines {
        match line_in_target(target, line) {
            Some(true) => {
                lettered += 1;
                same += 1;
            }
            Some(false) => lettered += 1,
            None => {
                if line.chars().any(|c| script_of(c).is_some()) {
                    return false;
                }
            }
        }
    }
    lettered > 0 && same * 10 >= lettered * 9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_tags() {
        assert_eq!(normalize("ko").as_deref(), Some("ko"));
        assert_eq!(normalize("KO").as_deref(), Some("ko"));
        assert_eq!(normalize("zh_Hans").as_deref(), Some("zh-Hans"));
        assert_eq!(normalize("zh-hans").as_deref(), Some("zh-Hans"));
        assert_eq!(normalize("pt_BR").as_deref(), Some("pt-BR"));
        assert_eq!(normalize("pt-br").as_deref(), Some("pt-BR"));
        assert_eq!(normalize("es-419").as_deref(), Some("es-419"));
        assert_eq!(normalize(" en ").as_deref(), Some("en"));
        assert_eq!(normalize(""), None);
        assert_eq!(normalize("k"), None);
        assert_eq!(normalize("ko--KR"), None);
        assert_eq!(normalize("ko KR"), None);
        assert_eq!(normalize("12"), None);
    }

    #[test]
    fn names_languages() {
        assert_eq!(english_name("ko"), "Korean");
        assert_eq!(english_name("zh-Hans"), "Chinese (Simplified)");
        assert_eq!(english_name("pt-BR"), "Portuguese (Brazil)");
        assert_eq!(english_name("de-AT"), "German");
        assert_eq!(english_name("xx"), "xx");
    }

    fn v(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn detects_same_language_by_script() {
        let ko = v(&["너를 처음 만난 그날", "", "♪", "하늘이 참 맑았어", "Oh 사랑해"]);
        assert!(already_in("ko", &ko));
        assert!(!already_in("ja", &ko));
        assert!(!already_in("en", &ko), "Latin targets always go to the model");

        let ja = v(&["君の名前を呼んだ", "夜空に咲く花火"]);
        assert!(already_in("ja", &ja));
        assert!(!already_in("zh-Hans", &ja), "kana means Japanese, not Chinese");
        assert!(!already_in("ko", &ja));

        let zh = v(&["我们的爱情", "在夜空中最亮的星"]);
        assert!(already_in("zh-Hans", &zh));
        assert!(!already_in("ja", &zh));

        let ru = v(&["Я помню чудное мгновенье", "Передо мной явилась ты"]);
        assert!(already_in("ru", &ru));
        assert!(!already_in("uk", &ru), "ы/э/ъ/ё are not Ukrainian");
        let uk = v(&["Ще не вмерла України", "і слава, і воля"]);
        assert!(already_in("uk", &uk));
        assert!(!already_in("ru", &uk));

        assert!(already_in("th", &v(&["ฉันรักเธอ"])));
        assert!(already_in("el", &v(&["Σ' αγαπώ"])));
        assert!(already_in("ar", &v(&["حبيبي يا نور العين"])));
        assert!(already_in("he", &v(&["אני אוהב אותך"])));
    }

    #[test]
    fn mixed_lyrics_still_go_to_the_model() {
        // A K-pop song with an English hook: half its lines need a Korean translation.
        let mixed = v(&["너를 원해", "I want you back", "Baby don't go", "다시 돌아와"]);
        assert!(!already_in("ko", &mixed));
        assert!(!already_in("ko", &v(&["", "♪"])), "nothing to judge");
    }
}
