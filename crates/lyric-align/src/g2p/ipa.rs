//! Broad IPA to the model's phone ids, normalized and segmented as the model's vocabulary was
//! built (stress, length, diacritics, tones and punctuation
//! dropped; affricates and aspirates kept as one phone; unknown symbols dropped).

use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

pub struct Vocab {
    pub tokens: Vec<String>,
    stoi: HashMap<String, u32>,
    /// Multi-character phones, longest first, as char vectors.
    multi: Vec<Vec<char>>,
    max_len: usize,
    pub blank: u32,
    pub unk: u32,
}

impl Vocab {
    pub fn new(tokens: Vec<String>, blank: u32, unk: u32) -> Vocab {
        let stoi = tokens.iter().enumerate().map(|(i, t)| (t.clone(), i as u32)).collect();
        let mut multi: Vec<Vec<char>> = tokens
            .iter()
            .filter(|t| !(t.starts_with('<') && t.ends_with('>')))
            .map(|t| t.chars().collect::<Vec<_>>())
            .filter(|c| c.len() > 1)
            .collect();
        multi.sort_by_key(|c| std::cmp::Reverse(c.len()));
        let max_len = multi.first().map_or(1, Vec::len);
        Vocab { tokens, stoi, multi, max_len, blank, unk }
    }

    pub fn id(&self, phone: &str) -> Option<u32> {
        self.stoi.get(phone).copied()
    }

    /// Phone ids of an IPA string; symbols outside the vocabulary are dropped.
    pub fn encode(&self, ipa: &str) -> Vec<u32> {
        let norm: Vec<char> = normalize(ipa).chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        let mut buf = String::new();
        while i < norm.len() {
            let mut matched = 0;
            for len in (2..=self.max_len.min(norm.len() - i)).rev() {
                let cand = &norm[i..i + len];
                if self.multi.iter().any(|m| m.as_slice() == cand) {
                    matched = len;
                    break;
                }
            }
            let len = matched.max(1);
            buf.clear();
            buf.extend(&norm[i..i + len]);
            if let Some(id) = self.id(&buf) {
                out.push(id);
            }
            i += len;
        }
        out
    }
}

fn map_char(c: char) -> Option<&'static str> {
    Some(match c {
        'g' => "ɡ",
        'ᵻ' => "ɪ",
        'ᵿ' => "ʊ",
        'ɺ' => "ɾ",
        'ʦ' => "ts",
        'ʣ' => "dz",
        'ʧ' => "tʃ",
        'ʤ' => "dʒ",
        'ʨ' => "tɕ",
        'ʥ' => "dʑ",
        '‖' | '|' => " ",
        'ᵝ' | '’' | '\'' | '\u{200d}' | '\u{200c}' | 'ː' | 'ˑ' | 'ˈ' | 'ˌ' | 'ʼ' | 'ʲ' | 'ʷ'
        | 'ˠ' | 'ˤ' | '˞' | '.' | '-' | '‿' => "",
        _ => return None,
    })
}

fn is_punct(c: char) -> bool {
    matches!(
        c,
        ',' | '.'
            | ';'
            | ':'
            | '!'
            | '?'
            | '"'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '/'
            | '\\'
            | '—'
            | '–'
            | '…'
            | '~'
            | '`'
            | '@'
            | '#'
            | '$'
            | '%'
            | '^'
            | '&'
            | '*'
            | '_'
            | '+'
            | '='
    )
}

fn is_stripped(c: char) -> bool {
    matches!(c as u32,
        0x30..=0x39 | 0x02E5..=0x02E9 | 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF
        | 0x2070..=0x2079 | 0x2190..=0x21FF)
}

/// Clean broad IPA without spaces.
pub fn normalize(text: &str) -> String {
    // NFD splits precomposed letters from their diacritics; IPA ç stays a consonant of its own.
    let nfd: String = text.nfd().collect::<String>().replace("c\u{327}", "ç");
    let mut out = String::with_capacity(nfd.len());
    for c in nfd.chars() {
        if is_punct(c) || c.is_whitespace() {
            continue;
        }
        match map_char(c) {
            Some(m) => out.push_str(m),
            None => out.push(c),
        }
    }
    out.retain(|c| !is_stripped(c) && !c.is_whitespace());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vocab() -> Vocab {
        let toks = ["<blk>", "<unk>", "t", "ʃ", "tʃ", "tʃʰ", "a", "ɡ", "ɹ", "i", "ç", "e"];
        Vocab::new(toks.iter().map(|s| s.to_string()).collect(), 0, 1)
    }

    #[test]
    fn longest_phone_wins_and_marks_drop() {
        let v = vocab();
        let ids = v.encode("ˈtʃʰaː tʃa ga");
        let toks: Vec<&str> = ids.iter().map(|&i| v.tokens[i as usize].as_str()).collect();
        assert_eq!(toks, ["tʃʰ", "a", "tʃ", "a", "ɡ", "a"]);
    }

    #[test]
    fn diacritics_go_but_cedilla_stays() {
        let v = vocab();
        let toks: Vec<String> =
            v.encode("ẽ̃ çi z").iter().map(|&i| v.tokens[i as usize].clone()).collect();
        // ẽ → e, ç kept, z unknown → dropped
        assert_eq!(toks, ["e", "ç", "i"]);
    }
}
