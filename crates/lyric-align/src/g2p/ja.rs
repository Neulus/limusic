//! Japanese: IPADIC readings (lindera, the dictionary romanize.rs already embeds), kana to broad
//! IPA with the model's kana tables.

use lindera::{DictionaryKind, DictionaryLoader, Mode, Tokenizer};
use std::sync::LazyLock;

static TOKENIZER: LazyLock<Option<Tokenizer>> = LazyLock::new(|| {
    DictionaryLoader::load_dictionary_from_kind(DictionaryKind::IPADIC)
        .map(|d| Tokenizer::new(d, None, Mode::Normal))
        .inspect_err(|e| tracing::warn!(error = %e, "lyric-align: IPADIC failed to load"))
        .ok()
});

/// One IPADIC morpheme: its text, part of speech and reading in hiragana.
pub struct Morph {
    pub surface: String,
    pub pos: String,
    pub sub: String,
    base: String,
    pub reading: String,
}

pub fn morphs(text: &str) -> Vec<Morph> {
    let Some(tok) = TOKENIZER.as_ref() else { return Vec::new() };
    let Ok(mut tokens) = tok.tokenize(text) else { return Vec::new() };
    tokens
        .iter_mut()
        .map(|t| {
            let surface = t.text.to_string();
            let d = t.get_details().unwrap_or_default();
            let field = |i: usize| d.get(i).filter(|s| **s != "*").map(|s| s.to_string());
            let pos = field(0).unwrap_or_default();
            let mut reading = field(7).unwrap_or_else(|| surface.clone());
            if pos == "助詞" {
                match surface.as_str() {
                    "は" => reading = "ワ".into(),
                    "へ" => reading = "エ".into(),
                    "を" => reading = "オ".into(),
                    _ => {}
                }
            }
            Morph {
                pos,
                sub: field(1).unwrap_or_default(),
                base: field(6).unwrap_or_default(),
                reading: to_hiragana(&reading),
                surface,
            }
        })
        .collect()
}

/// Word units of a Japanese line for timing: IPADIC morphemes, with inflections, auxiliaries and
/// suffixes kept on the word before them (as romanize.rs writes its readings), symbols dropped.
pub fn split_words(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for chunk in text.split_whitespace() {
        let mut first = true;
        for m in morphs(chunk) {
            if m.pos == "記号" {
                first = false;
                continue;
            }
            let glue = !first
                && !words.is_empty()
                && (m.pos == "助動詞"
                    || m.sub == "接尾"
                    || (m.sub == "接続助詞" && matches!(m.surface.as_str(), "て" | "で"))
                    || (m.sub == "非自立"
                        && matches!(
                            m.base.as_str(),
                            "てる" | "でる" | "とく" | "ちゃう" | "じゃう"
                        )));
            if glue {
                words.last_mut().unwrap().push_str(&m.surface);
            } else {
                words.push(m.surface);
            }
            first = false;
        }
    }
    words
}

/// Broad IPA of a Japanese word (kana and kanji; anything else is ignored).
pub fn to_ipa(word: &str) -> String {
    morphs(word).iter().map(|m| hira_to_ipa(&m.reading)).collect::<Vec<_>>().join("")
}

fn to_hiragana(s: &str) -> String {
    s.chars()
        .map(|c| match c as u32 {
            o @ 0x30A1..=0x30F6 => char::from_u32(o - 0x60).unwrap_or(c),
            _ => c,
        })
        .collect()
}

fn digraph(s: &str) -> Option<&'static str> {
    Some(match s {
        "きゃ" => "kja",
        "きゅ" => "kjɯ",
        "きょ" => "kjo",
        "しゃ" => "ɕa",
        "しゅ" => "ɕɯ",
        "しょ" => "ɕo",
        "ちゃ" => "tɕa",
        "ちゅ" => "tɕɯ",
        "ちょ" => "tɕo",
        "にゃ" => "ɲa",
        "にゅ" => "ɲɯ",
        "にょ" => "ɲo",
        "ひゃ" => "ça",
        "ひゅ" => "çɯ",
        "ひょ" => "ço",
        "みゃ" => "mja",
        "みゅ" => "mjɯ",
        "みょ" => "mjo",
        "りゃ" => "ɾja",
        "りゅ" => "ɾjɯ",
        "りょ" => "ɾjo",
        "ぎゃ" => "ɡja",
        "ぎゅ" => "ɡjɯ",
        "ぎょ" => "ɡjo",
        "じゃ" | "ぢゃ" => "dʑa",
        "じゅ" | "ぢゅ" => "dʑɯ",
        "じょ" | "ぢょ" => "dʑo",
        "びゃ" => "bja",
        "びゅ" => "bjɯ",
        "びょ" => "bjo",
        "ぴゃ" => "pja",
        "ぴゅ" => "pjɯ",
        "ぴょ" => "pjo",
        "ふぁ" => "ɸa",
        "ふぃ" => "ɸi",
        "ふぇ" => "ɸe",
        "ふぉ" => "ɸo",
        "てぃ" => "ti",
        "でぃ" => "di",
        "とぅ" => "tɯ",
        "どぅ" => "dɯ",
        "うぃ" => "wi",
        "うぇ" => "we",
        "うぉ" => "wo",
        "ゔぁ" => "ba",
        "ゔぃ" => "bi",
        "ゔぇ" => "be",
        "ゔぉ" => "bo",
        "ちぇ" => "tɕe",
        "しぇ" => "ɕe",
        "じぇ" => "dʑe",
        "つぁ" => "tsa",
        "つぃ" => "tsi",
        "つぇ" => "tse",
        "つぉ" => "tso",
        _ => return None,
    })
}

fn single(c: char) -> Option<&'static str> {
    Some(match c {
        'あ' | 'ぁ' => "a",
        'い' | 'ぃ' | 'ゐ' => "i",
        'う' | 'ぅ' => "ɯ",
        'え' | 'ぇ' | 'ゑ' => "e",
        'お' | 'ぉ' | 'を' => "o",
        'か' => "ka",
        'き' => "ki",
        'く' => "kɯ",
        'け' => "ke",
        'こ' => "ko",
        'さ' => "sa",
        'し' => "ɕi",
        'す' => "sɯ",
        'せ' => "se",
        'そ' => "so",
        'た' => "ta",
        'ち' => "tɕi",
        'つ' => "tsɯ",
        'て' => "te",
        'と' => "to",
        'な' => "na",
        'に' => "ɲi",
        'ぬ' => "nɯ",
        'ね' => "ne",
        'の' => "no",
        'は' => "ha",
        'ひ' => "çi",
        'ふ' => "ɸɯ",
        'へ' => "he",
        'ほ' => "ho",
        'ま' => "ma",
        'み' => "mi",
        'む' => "mɯ",
        'め' => "me",
        'も' => "mo",
        'や' | 'ゃ' => "ja",
        'ゆ' | 'ゅ' => "jɯ",
        'よ' | 'ょ' => "jo",
        'ら' => "ɾa",
        'り' => "ɾi",
        'る' => "ɾɯ",
        'れ' => "ɾe",
        'ろ' => "ɾo",
        'わ' | 'ゎ' => "wa",
        'ん' => "ɴ",
        'が' => "ɡa",
        'ぎ' => "ɡi",
        'ぐ' => "ɡɯ",
        'げ' => "ɡe",
        'ご' => "ɡo",
        'ざ' => "za",
        'じ' | 'ぢ' => "dʑi",
        'ず' | 'づ' => "zɯ",
        'ぜ' => "ze",
        'ぞ' => "zo",
        'だ' => "da",
        'で' => "de",
        'ど' => "do",
        'ば' => "ba",
        'び' => "bi",
        'ぶ' => "bɯ",
        'べ' => "be",
        'ぼ' => "bo",
        'ぱ' => "pa",
        'ぴ' => "pi",
        'ぷ' => "pɯ",
        'ぺ' => "pe",
        'ぽ' => "po",
        'ゔ' => "bɯ",
        'ー' | 'っ' => "",
        _ => return None,
    })
}

pub fn hira_to_ipa(hira: &str) -> String {
    let chars: Vec<char> = hira.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut pair = String::new();
    while i < chars.len() {
        if i + 1 < chars.len() {
            pair.clear();
            pair.push(chars[i]);
            pair.push(chars[i + 1]);
            if let Some(p) = digraph(&pair) {
                out.push_str(p);
                i += 2;
                continue;
            }
        }
        if let Some(p) = single(chars[i]) {
            out.push_str(p);
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kana_tables() {
        assert_eq!(hira_to_ipa("きょうと"), "kjoɯto");
        assert_eq!(hira_to_ipa(&to_hiragana("ティーカップ")), "tikapɯ");
    }

    #[test]
    fn particles_read_as_said_and_kanji_read() {
        assert_eq!(to_ipa("私は"), "wataɕiwa");
        assert!(!to_ipa("東京").is_empty());
    }

    #[test]
    fn auxiliaries_stay_on_their_word() {
        assert_eq!(split_words("愛してる、君を"), ["愛してる", "君", "を"]);
    }
}
