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
    Bengali,
    Tamil,
    Telugu,
    Malayalam,
    Other,
}

const SCRIPT_COUNT: usize = Script::Other as usize + 1;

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
        0x0980..=0x09FF => Script::Bengali,
        0x0B80..=0x0BFF => Script::Tamil,
        0x0C00..=0x0C7F => Script::Telugu,
        0x0D00..=0x0D7F => Script::Malayalam,
        0x0E00..=0x0E7F => Script::Thai,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF => Script::Hangul,
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D => Script::Kana,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => Script::Han,
        _ => Script::Other,
    };
    Some(s)
}

/// Whether `s` contains at least one alphabetic character (rules out `"//"`, `"♪"`, etc.).
pub fn has_letters(s: &str) -> bool {
    s.chars().any(|c| script_of(c).is_some())
}

fn script_counts(s: &str) -> ([usize; SCRIPT_COUNT], usize) {
    let mut counts = [0usize; SCRIPT_COUNT];
    let mut letters = 0usize;
    for c in s.chars() {
        if let Some(sc) = script_of(c) {
            counts[sc as usize] += 1;
            letters += 1;
        }
    }
    (counts, letters)
}

/// Whether one line reads as the target language by its script alone. `None` when the target is
/// written in a script this check can't tell apart from other languages (Latin), or the line has
/// no letters.
fn line_in_target(target: &str, line: &str) -> Option<bool> {
    let lang = target.split('-').next().unwrap_or(target);
    let (counts, letters) = script_counts(line);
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
        "bn" => most(Script::Bengali),
        "ta" => most(Script::Tamil),
        "te" => most(Script::Telugu),
        "ml" => most(Script::Malayalam),
        _ => return None,
    };
    Some(yes)
}

/// Whether a single translated line is script-compatible with `target` once the track as a whole
/// matched `target`. Allows Latin loanwords (`"OK 좋아"`) and kanji-only Japanese lines (`"約束"`),
/// while dropping stray foreign-script lines such as Netease's `"作词 : …"` credits.
pub fn line_compatible(target: &str, line: &str) -> bool {
    let lang = target.split('-').next().unwrap_or(target);
    let (counts, letters) = script_counts(line);
    if letters == 0 {
        return false;
    }
    let n = |s: Script| counts[s as usize];
    let allowed = |primary: usize| (primary + n(Script::Latin)) * 2 > letters;
    match lang {
        "ko" => n(Script::Hangul) > 0 && allowed(n(Script::Hangul)),
        "ja" => {
            (n(Script::Kana) + n(Script::Han)) > 0
                && allowed(n(Script::Kana) + n(Script::Han))
                && n(Script::Hangul) == 0
        }
        "zh" => {
            n(Script::Han) > 0
                && allowed(n(Script::Han))
                && n(Script::Kana) == 0
                && n(Script::Hangul) == 0
        }
        "ru" | "uk" | "bg" | "sr" | "mk" | "be" | "kk" => {
            n(Script::Cyrillic) > 0 && allowed(n(Script::Cyrillic))
        }
        "el" => n(Script::Greek) > 0 && allowed(n(Script::Greek)),
        "ar" | "fa" | "ur" => n(Script::Arabic) > 0 && allowed(n(Script::Arabic)),
        "he" | "iw" | "yi" => n(Script::Hebrew) > 0 && allowed(n(Script::Hebrew)),
        "th" => n(Script::Thai) > 0 && allowed(n(Script::Thai)),
        "hi" | "mr" | "ne" => n(Script::Devanagari) > 0 && allowed(n(Script::Devanagari)),
        "bn" => n(Script::Bengali) > 0 && allowed(n(Script::Bengali)),
        "ta" => n(Script::Tamil) > 0 && allowed(n(Script::Tamil)),
        "te" => n(Script::Telugu) > 0 && allowed(n(Script::Telugu)),
        "ml" => n(Script::Malayalam) > 0 && allowed(n(Script::Malayalam)),
        _ => n(Script::Latin) * 2 > letters,
    }
}

const SIMP_HAN: &str = "爱们这里没着来时会过说对开见让还进远连风梦发觉听语欢难愿";
const TRAD_HAN: &str = "愛們這裡沒著來時會過說對開見讓還進遠連風夢發覺聽語歡難願";

const LATIN_SETS: &[(&str, &[&str])] = &[
    (
        "en",
        &[
            "the", "you", "your", "and", "with", "that", "this", "for", "from", "have", "what",
            "when", "where", "don't", "can't", "won't", "i'm", "you're", "it's", "just", "never",
            "always", "heart", "love", "away", "into", "through",
        ],
    ),
    (
        "es",
        &[
            "el", "los", "las", "del", "una", "por", "para", "con", "pero", "como", "más",
            "cuando", "todo", "esta", "este", "quiero", "corazón", "amor", "noche", "siempre",
            "sin",
        ],
    ),
    (
        "fr",
        &[
            "les", "des", "une", "dans", "pour", "pas", "plus", "avec", "tout", "mais", "comme",
            "sans", "suis", "sont", "c'est", "j'ai", "quand", "coeur", "amour", "jamais",
            "toujours",
        ],
    ),
    (
        "de",
        &[
            "ich", "und", "die", "der", "das", "den", "dem", "nicht", "mit", "mich", "dich", "mir",
            "dir", "auf", "für", "ein", "eine", "auch", "noch", "wenn", "aber", "herz", "liebe",
        ],
    ),
    (
        "pt",
        &[
            "os",
            "as",
            "dos",
            "das",
            "uma",
            "não",
            "para",
            "com",
            "meu",
            "minha",
            "você",
            "mais",
            "mas",
            "como",
            "quando",
            "tudo",
            "está",
            "coração",
            "amor",
            "sempre",
            "sem",
        ],
    ),
    (
        "it",
        &[
            "gli", "del", "della", "nel", "nella", "una", "non", "con", "sono", "più", "come",
            "quando", "tutto", "mio", "mia", "tuo", "tua", "cuore", "amore", "sempre", "senza",
        ],
    ),
    (
        "id",
        &[
            "aku", "kamu", "yang", "dan", "tidak", "tak", "dengan", "untuk", "ini", "itu", "kau",
            "dalam", "ada", "bisa", "hati", "cinta", "lagi", "dari", "akan", "karena", "saat",
        ],
    ),
    (
        "tr",
        &[
            "bir", "ve", "bu", "için", "ile", "ben", "sen", "beni", "seni", "gibi", "daha", "ama",
            "çok", "var", "yok", "kalp", "aşk", "gece",
        ],
    ),
    (
        "pl",
        &[
            "nie", "się", "jest", "jak", "ale", "czy", "tylko", "mnie", "ciebie", "moje", "twoje",
            "serce", "kiedy", "zawsze", "nigdy",
        ],
    ),
    (
        "romaji",
        &[
            "kimi", "boku", "watashi", "anata", "kokoro", "namida", "yume", "kaze", "sora", "yoru",
            "kedo", "kara", "made", "datta", "nai", "shite", "iru", "sarang", "neoreul", "naneun",
            "nae", "uri", "geudae",
        ],
    ),
];

/// Whether a provider-supplied translation track as a whole is written in `target`.
/// Used to discard built-in translations (such as Netease's Chinese `tlyric` or community
/// translations in another language) when they don't match the user's language.
pub fn matches_target<'a>(target: &str, lines: impl IntoIterator<Item = &'a str>) -> bool {
    let mut counts = [0usize; SCRIPT_COUNT];
    let mut letters = 0usize;
    let mut non_ascii_latin = 0usize;
    let mut simp = 0usize;
    let mut trad = 0usize;
    let mut lower = String::new();

    for line in lines {
        if !lower.is_empty() {
            lower.push(' ');
        }
        for c in line.chars() {
            if let Some(sc) = script_of(c) {
                counts[sc as usize] += 1;
                letters += 1;
                if sc == Script::Latin && !c.is_ascii() {
                    non_ascii_latin += 1;
                } else if sc == Script::Han {
                    if SIMP_HAN.contains(c) {
                        simp += 1;
                    } else if TRAD_HAN.contains(c) {
                        trad += 1;
                    }
                }
            }
            for lc in c.to_lowercase() {
                lower.push(lc);
            }
        }
    }
    if letters == 0 {
        return false;
    }

    let lang = target.split('-').next().unwrap_or(target);
    let n = |s: Script| counts[s as usize];
    let most = |s: Script| n(s) * 2 > letters;
    let has = |set: &str| lower.chars().any(|c| set.contains(c));

    match lang {
        "ko" => most(Script::Hangul),
        "ja" => {
            n(Script::Kana) > 0
                && (n(Script::Kana) + n(Script::Han)) * 2 > letters
                && n(Script::Hangul) == 0
        }
        "zh" => {
            if !(most(Script::Han) && n(Script::Kana) == 0 && n(Script::Hangul) == 0) {
                return false;
            }
            if matches!(target, "zh-Hant" | "zh-TW" | "zh-HK" | "zh-MO")
                && simp >= 2
                && simp > trad * 2
            {
                return false;
            }
            if matches!(target, "zh-Hans" | "zh-CN" | "zh-SG") && trad >= 2 && trad > simp * 2 {
                return false;
            }
            true
        }
        "ru" => most(Script::Cyrillic) && !has("іїєґў"),
        "uk" => most(Script::Cyrillic) && !has("ыэъё"),
        "bg" => most(Script::Cyrillic) && !has("ыэёіїєґ"),
        "sr" | "mk" | "be" | "kk" => most(Script::Cyrillic),
        "el" => most(Script::Greek),
        "ar" | "fa" | "ur" => most(Script::Arabic),
        "he" | "iw" | "yi" => most(Script::Hebrew),
        "th" => most(Script::Thai),
        "hi" | "mr" | "ne" => most(Script::Devanagari),
        "bn" => most(Script::Bengali),
        "ta" => most(Script::Tamil),
        "te" => most(Script::Telugu),
        "ml" => most(Script::Malayalam),
        _ => {
            if !most(Script::Latin) {
                return false;
            }
            const VI_CHARS: &str = "ăâđêôơưảấầẩẫậắằẳẵặẹẻẽếềểễệỉịọỏốồổỗộớờởỡợụủứừửữựỳỵỷỹ";
            let vi_marks = lower.chars().filter(|c| VI_CHARS.contains(*c)).count();
            if lang == "vi" {
                return letters < 20 || vi_marks > 0;
            }
            if vi_marks >= 2 {
                return false;
            }
            if lang != "tr" && lower.chars().filter(|c| "ğış".contains(*c)).count() >= 2 {
                return false;
            }
            if lang != "pl" && lower.chars().filter(|c| "ąćęłńśźż".contains(*c)).count() >= 2
            {
                return false;
            }
            if lang != "de" && lower.contains('ß') {
                return false;
            }
            if lang != "es" && (lower.contains('¿') || lower.contains('¡')) {
                return false;
            }
            if lang == "en" && non_ascii_latin >= 2 && non_ascii_latin * 50 >= n(Script::Latin) {
                return false;
            }

            let words: Vec<&str> = lower
                .split(|c: char| !c.is_alphabetic() && c != '\'')
                .filter(|w| !w.is_empty())
                .collect();
            let group = if lang == "ms" { "id" } else { lang };
            let mut ours = 0usize;
            let mut has_group = false;
            let mut best_other = 0usize;
            for &(id, list) in LATIN_SETS {
                let hits = words.iter().filter(|w| list.contains(w)).count();
                if id == group {
                    has_group = true;
                    ours = hits;
                } else if hits > best_other {
                    best_other = hits;
                }
            }
            if best_other >= 2 && best_other > ours * 2 {
                return false;
            }
            if has_group && words.len() >= 12 && ours == 0 {
                return false;
            }
            true
        }
    }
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
                if has_letters(line) {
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

    #[test]
    fn matches_given_translations_against_target_language() {
        let netease_zh = ["我们的爱情", "在夜空中最亮的星"];
        assert!(matches_target("zh-Hans", netease_zh));
        assert!(!matches_target("zh-Hant", netease_zh), "Simplified vs Traditional");
        assert!(!matches_target("ko", netease_zh));
        assert!(!matches_target("en", netease_zh));
        assert!(!matches_target("ja", netease_zh));

        let ko = ["너를 사랑해", "오늘 밤 별빛 아래"];
        assert!(matches_target("ko", ko));
        assert!(!matches_target("en", ko));
        assert!(!matches_target("zh-Hans", ko));

        let en = ["I love you through the night", "You're always in my heart"];
        assert!(matches_target("en", en));
        assert!(!matches_target("ko", en));
        assert!(!matches_target("es", en));
        assert!(!matches_target("id", en));

        let id = ["Aku cinta kamu di malam ini", "Hatiku selalu untuk kamu"];
        assert!(matches_target("id", id));
        assert!(!matches_target("en", id));

        let es = ["Te quiero en la noche", "Mi corazón siempre es para ti"];
        assert!(matches_target("es", es));
        assert!(!matches_target("en", es));

        let romaji = ["Kimi no shiranai monogatari", "Boku wa koko ni iru"];
        assert!(!matches_target("en", romaji));
        assert!(!matches_target("ja", romaji));
    }
}
