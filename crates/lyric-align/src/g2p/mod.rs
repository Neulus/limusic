//! Lyrics to the model's phone ids. Rough on purpose: the alignment tolerates a wrong vowel.
//!
//! - Latin script in English, German, French, Spanish, Italian or Portuguese, and Korean: tinyg2p.
//!   The Latin language is detected once per song (whatlang, restricted to those six).
//! - Japanese (any kana in the song): IPADIC readings. Chinese (Han without kana): pinyin.
//! - Anything else, and Latin words tinyg2p has no reading for: uroman to Latin letters, then a
//!   letter-to-phone table.

pub mod ipa;
pub mod ja;
pub mod zh;

use ipa::Vocab;
use std::sync::{LazyLock, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Latin,
    Hangul,
    Kana,
    Han,
    Other,
    None,
}

fn script(c: char) -> Script {
    match c as u32 {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x1E00..=0x1EFF => Script::Latin,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => Script::Hangul,
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => Script::Kana,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => Script::Han,
        _ if c.is_alphabetic() => Script::Other,
        _ => Script::None,
    }
}

/// The script most letters of `word` are in.
fn word_script(word: &str) -> Script {
    let mut counts = [0usize; 5];
    for c in word.chars() {
        match script(c) {
            Script::Latin => counts[0] += 1,
            Script::Hangul => counts[1] += 1,
            Script::Kana => counts[2] += 1,
            Script::Han => counts[3] += 1,
            Script::Other => counts[4] += 1,
            Script::None => {}
        }
    }
    let (i, &n) = counts.iter().enumerate().max_by_key(|(_, &n)| n).unwrap();
    if n == 0 {
        return Script::None;
    }
    [Script::Latin, Script::Hangul, Script::Kana, Script::Han, Script::Other][i]
}

/// What a song's lyrics are written in, decided once for the whole song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongLang {
    /// tinyg2p tag for Latin-script words.
    pub latin: &'static str,
    /// Han characters are read as Japanese (the song has kana) rather than Mandarin.
    pub japanese: bool,
}

const LATIN_TAGS: [(&str, whatlang::Lang, &str); 6] = [
    ("en", whatlang::Lang::Eng, "en-US"),
    ("de", whatlang::Lang::Deu, "de-DE"),
    ("fr", whatlang::Lang::Fra, "fr-FR"),
    ("es", whatlang::Lang::Spa, "es-ES"),
    ("it", whatlang::Lang::Ita, "it-IT"),
    ("pt", whatlang::Lang::Por, "pt-BR"),
];

impl SongLang {
    /// `hint`: an ISO 639-1 code to use for Latin-script words instead of detecting it.
    pub fn detect<S: AsRef<str>>(lines: &[S], hint: Option<&str>) -> SongLang {
        // Japanese when kana is a real part of the lyric: a Korean song with one Japanese word
        // (4 kana in 1,130 hangul) is still Korean, and its Han characters would be Chinese.
        let (mut kana, mut hangul) = (0usize, 0usize);
        for c in lines.iter().flat_map(|l| l.as_ref().chars()) {
            match script(c) {
                Script::Kana => kana += 1,
                Script::Hangul => hangul += 1,
                _ => {}
            }
        }
        let japanese = kana > 0 && kana * 4 >= hangul;
        let hinted = hint.and_then(|h| {
            let h = h.split(['-', '_']).next().unwrap_or(h).to_ascii_lowercase();
            LATIN_TAGS.iter().find(|(code, _, _)| *code == h).map(|t| t.2)
        });
        // The Latin words' language, when whatlang is fairly sure of it; otherwise English, by
        // far the most common Latin-script language in songs (a K-pop chorus' "baby oh my" once
        // read as Portuguese). whatlang's own `is_reliable` (> 0.9) rejects most one-line lyrics:
        // a plain line of French, German or Italian scores 0.68-1.0, filler like "oh my baby
        // yeah" 0.07-0.15.
        let latin = hinted.unwrap_or_else(|| {
            let text: String = lines
                .iter()
                .flat_map(|l| l.as_ref().split_whitespace())
                .filter(|w| word_script(w) == Script::Latin)
                .collect::<Vec<_>>()
                .join(" ");
            let detector =
                whatlang::Detector::with_allowlist(LATIN_TAGS.iter().map(|t| t.1).collect());
            detector
                .detect(&text)
                .filter(|i| i.confidence() >= 0.5)
                .and_then(|i| LATIN_TAGS.iter().find(|t| t.1 == i.lang()))
                .map_or("en-US", |t| t.2)
        });
        SongLang { latin, japanese }
    }
}

fn reader(tag: &'static str) -> Option<&'static tinyg2p::Reader> {
    static READERS: [OnceLock<Option<tinyg2p::Reader>>; 7] = [const { OnceLock::new() }; 7];
    let tags = ["en-US", "de-DE", "fr-FR", "es-ES", "it-IT", "pt-BR", "ko-KR"];
    let i = tags.iter().position(|t| *t == tag)?;
    READERS[i]
        .get_or_init(|| {
            tinyg2p::Reader::language(tag)
                .inspect_err(|e| tracing::warn!(%tag, error = %e, "lyric-align: tinyg2p model"))
                .ok()
        })
        .as_ref()
}

/// Word units of a line that has no word timing: whitespace words, Japanese morphemes (with
/// their endings), single Han characters in Chinese. Punctuation-only tokens are dropped.
pub fn split_words(line: &str, lang: &SongLang) -> Vec<String> {
    let mut out = Vec::new();
    for token in line.split_whitespace() {
        let has_cjk = token.chars().any(|c| matches!(script(c), Script::Kana | Script::Han));
        if !has_cjk {
            if token.chars().any(char::is_alphanumeric) {
                out.push(token.to_owned());
            }
            continue;
        }
        if lang.japanese {
            out.extend(ja::split_words(token));
            continue;
        }
        // Chinese: each Han character a word, runs of anything else kept together.
        let mut run = String::new();
        for c in token.chars() {
            if script(c) == Script::Han {
                if run.chars().any(char::is_alphanumeric) {
                    out.push(std::mem::take(&mut run));
                }
                run.clear();
                out.push(c.to_string());
            } else {
                run.push(c);
            }
        }
        if run.chars().any(char::is_alphanumeric) {
            out.push(run);
        }
    }
    out
}

/// Latin letters (uroman output) to rough broad IPA.
fn letters_to_ipa(latin: &str) -> String {
    let s: Vec<char> = latin.to_lowercase().chars().filter(|c| c.is_ascii_alphabetic()).collect();
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let two: String = s[i..(i + 2).min(s.len())].iter().collect();
        let di = match two.as_str() {
            "sh" => Some("ʃ"),
            "ch" => Some("tʃ"),
            "zh" => Some("ʒ"),
            "kh" => Some("x"),
            "gh" => Some("ɣ"),
            "th" => Some("θ"),
            "ph" => Some("f"),
            "ts" => Some("ts"),
            "ng" => Some("ŋ"),
            "ny" => Some("ɲ"),
            _ => None,
        };
        if let Some(p) = di {
            out.push_str(p);
            i += 2;
            continue;
        }
        let c = s[i];
        // Doubled letters are one sound.
        if i > 0 && s[i - 1] == c {
            i += 1;
            continue;
        }
        match c {
            'c' | 'k' | 'q' => out.push('k'),
            'g' => out.push('ɡ'),
            'j' => out.push_str("dʒ"),
            'x' => out.push_str("ks"),
            'y' => out.push('j'),
            other => out.push(other),
        }
        i += 1;
    }
    out
}

fn uroman_ipa(word: &str) -> String {
    static UROMAN: LazyLock<uroman::Uroman> = LazyLock::new(uroman::Uroman::new);
    let latin = UROMAN.romanize_string::<uroman::rom_format::Str>(word, None).to_string();
    letters_to_ipa(&latin)
}

/// Phone ids of every word of every line, `[line][word] → ids` (empty for a word with nothing to
/// pronounce, such as punctuation or a number tinyg2p cannot read).
pub fn phonemize(lines: &[Vec<String>], lang: &SongLang, vocab: &Vocab) -> Vec<Vec<Vec<u32>>> {
    let latin = reader(lang.latin);
    let korean = reader("ko-KR");
    lines
        .iter()
        .map(|words| {
            // Read the line in one piece so a word can depend on the next (French liaison), then
            // hand each tinyg2p word to the lyric word its first byte falls in.
            let mut text = String::new();
            let mut spans = Vec::with_capacity(words.len());
            for w in words {
                if !text.is_empty() {
                    text.push(' ');
                }
                spans.push((text.len(), text.len() + w.len()));
                text.push_str(w);
            }
            let mut ipa = vec![String::new(); words.len()];
            let scripts: Vec<Script> = words.iter().map(|w| word_script(w)).collect();
            let mut take = |r: Option<&tinyg2p::Reader>, want: Script| {
                let Some(r) = r else { return };
                if !scripts.contains(&want) {
                    return;
                }
                let Ok(read) = r.read(&text, 1) else { return };
                let mut i = 0;
                for w in read {
                    while i < spans.len() && spans[i].1 <= w.start {
                        i += 1;
                    }
                    if i < spans.len() && w.start >= spans[i].0 && scripts[i] == want {
                        ipa[i].push_str(w.reading.ipa());
                    }
                }
            };
            take(latin, Script::Latin);
            take(korean, Script::Hangul);
            words
                .iter()
                .zip(ipa)
                .zip(&scripts)
                .map(|((w, ipa), &s)| {
                    let ipa = match s {
                        _ if !ipa.is_empty() => ipa,
                        Script::Kana => ja::to_ipa(w),
                        Script::Han if lang.japanese => ja::to_ipa(w),
                        Script::Han => zh::to_ipa(w),
                        Script::None => String::new(),
                        Script::Latin | Script::Hangul | Script::Other => uroman_ipa(w),
                    };
                    vocab.encode(&ipa)
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_language_is_detected_per_song() {
        let es = SongLang::detect(
            &[
                "La noche es oscura y fría, pero tú estás conmigo",
                "y cuando la luna se esconde, yo sigo cantando por ti",
            ],
            None,
        );
        assert_eq!(es.latin, "es-ES");
        assert!(!es.japanese);
        assert_eq!(SongLang::detect(&["anything"], Some("de")).latin, "de-DE");
        assert!(SongLang::detect(&["君の名は"], None).japanese);
        // One Japanese word in a Korean song doesn't make it Japanese.
        let ko = ["건배 かんぱい 오늘 밤은 우리 모두 함께 노래해 너와 나 둘이서 춤을 춰"];
        assert!(!SongLang::detect(&ko, None).japanese);
        // A few English words in a Korean song: too little to detect, English.
        assert_eq!(SongLang::detect(&["oh my 사랑해 baby"], Some("ko")).latin, "en-US");
    }

    #[test]
    fn chinese_lines_split_per_character() {
        let zh = SongLang { latin: "en-US", japanese: false };
        assert_eq!(split_words("你好 world!", &zh), ["你", "好", "world!"]);
        assert_eq!(split_words("— ...", &zh), Vec::<String>::new());
    }

    #[test]
    fn letters_fallback() {
        assert_eq!(letters_to_ipa("shchastya"), "ʃtʃastja");
        assert_eq!(uroman_ipa("привет"), "privet");
    }

    fn vocab() -> Vocab {
        let phones = "p b t d k ɡ ʔ pʰ tʰ kʰ m n ɲ ŋ ɴ r ɾ ɸ f v θ ð s z ʃ ʒ ç x h ɕ ts dz tʃ dʒ tɕ dʑ ʈʂ ʈʂʰ tsʰ tɕʰ ɹ ɻ j l w ɥ i y ɨ u ɪ ʊ e o ə ɛ ɜ ʌ ɔ æ ɐ a ɑ ɯ ɚ ɤ";
        let mut t = vec!["<blk>".to_owned(), "<unk>".to_owned()];
        t.extend(phones.split(' ').map(str::to_owned));
        Vocab::new(t, 0, 1)
    }

    #[test]
    fn mixed_script_lines_give_every_word_phones() {
        let v = vocab();
        for (lines, japanese) in [
            (vec!["사랑해 baby I love you", "너의 모든 걸"], false),
            (vec!["君の名前を call my name", "東京の夜"], true),
            (vec!["你好 world 我爱你"], false),
            (vec!["Привет, мир", "Γειά σου"], false),
        ] {
            let lang = SongLang::detect(&lines, None);
            assert_eq!(lang.japanese, japanese, "{lines:?}");
            let words: Vec<Vec<String>> = lines.iter().map(|l| split_words(l, &lang)).collect();
            let phones = phonemize(&words, &lang, &v);
            for (ws, ps) in words.iter().zip(&phones) {
                for (w, p) in ws.iter().zip(ps) {
                    assert!(!p.is_empty(), "no phones for {w:?} in {lines:?}");
                }
            }
        }
    }
}
