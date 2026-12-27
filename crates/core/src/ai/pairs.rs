use serde::{Deserialize, Serialize, Serializer};

use crate::lyrics::{LyricLine, LyricWord};

const SWEPT_SHARE_MIN: f32 = 0.7;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "(String, String)")]
pub struct WordPair {
    pub original: String,
    pub translated: String,
}

impl From<(String, String)> for WordPair {
    fn from((original, translated): (String, String)) -> Self {
        Self { original, translated }
    }
}

impl Serialize for WordPair {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (&self.original, &self.translated).serialize(serializer)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedLine {
    pub text: String,
    pub pairs: Vec<WordPair>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "TranslationFields<String, Vec<WordPair>>")]
pub struct Translation {
    pub lines: Vec<Option<TranslatedLine>>,
}

impl Translation {
    pub fn drop_unfinished_pairs(&mut self) {
        let last = self.lines.iter().rev().flatten().next();
        if last.is_some_and(|line| line.pairs.is_empty()) {
            for line in self.lines.iter_mut().flatten() {
                line.pairs.clear();
            }
        }
    }
}

impl Serialize for Translation {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        TranslationFields::from(self).serialize(serializer)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct TranslationFields<Text, Pairs> {
    pub lines: Vec<Option<Text>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<Pairs>,
}

impl From<TranslationFields<String, Vec<WordPair>>> for Translation {
    fn from(fields: TranslationFields<String, Vec<WordPair>>) -> Self {
        let pairs = fields.pairs.into_iter().chain(std::iter::repeat_with(Vec::new));
        let lines = fields.lines.into_iter().zip(pairs);
        Self {
            lines: lines.map(|(t, pairs)| t.map(|text| TranslatedLine { text, pairs })).collect(),
        }
    }
}

impl<'a> From<&'a Translation> for TranslationFields<&'a str, &'a [WordPair]> {
    fn from(translation: &'a Translation) -> Self {
        let (lines, mut pairs): (Vec<_>, Vec<&[WordPair]>) = translation
            .lines
            .iter()
            .map(|line| {
                line.as_ref().map_or((None, &[][..]), |l| (Some(l.text.as_str()), &l.pairs))
            })
            .unzip();
        if pairs.iter().all(|line| line.is_empty()) {
            pairs.clear();
        }
        Self { lines, pairs }
    }
}

pub fn time_translations(lines: &mut [LyricLine], translation: &Translation) {
    let timed: Vec<Option<Vec<LyricWord>>> = lines
        .iter()
        .zip(&translation.lines)
        .map(|(line, translated)| time_pairs(line, &translated.as_ref()?.pairs))
        .collect();
    let undivided = timed.iter().flatten().filter(|words| words.len() == 1).count();
    let in_order = timed.iter().flatten().count() - undivided;
    let divided = lines.iter().filter(|l| l.translation.is_some()).count() - undivided;
    if in_order == 0 || (in_order as f32) < divided as f32 * SWEPT_SHARE_MIN {
        return;
    }
    for (line, words) in lines.iter_mut().zip(timed) {
        line.translation_words = words;
    }
}

fn time_pairs(line: &LyricLine, pairs: &[WordPair]) -> Option<Vec<LyricWord>> {
    let translation = line.translation.as_deref()?;
    let mut sung = sung_letters(line.words.as_deref()?).into_iter();
    let mut words = Vec::with_capacity(pairs.len());
    let mut translated = Vec::with_capacity(pairs.len());
    for pair in join_silent(pairs) {
        let mut span: Option<(u64, u64)> = None;
        for letter in letters(&pair.original) {
            let at = sung.next().filter(|s| s.letter == letter)?;
            span = Some((span.map_or(at.start_ms, |(start, _)| start), at.end_ms));
        }
        let (start_ms, end_ms) = span?;
        words.push(LyricWord { text: pair.original, start_ms, end_ms, bg: false });
        translated.push(Some(pair.translated));
    }
    if sung.next().is_some() {
        return None;
    }
    crate::romanize::time_reading(translation, &words, &translated)
}

fn join_silent(pairs: &[WordPair]) -> Vec<WordPair> {
    let silent =
        |p: &WordPair| [&p.original, &p.translated].iter().any(|s| letters(s).next().is_none());
    let mut joined: Vec<WordPair> = Vec::with_capacity(pairs.len());
    for pair in pairs {
        match joined.last_mut() {
            Some(last) if silent(last) || silent(pair) => {
                last.original.push_str(&pair.original);
                last.translated.push_str(&pair.translated);
            }
            Some(_) | None => joined.push(pair.clone()),
        }
    }
    joined
}

fn letters(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase)
}

struct SungLetter {
    letter: char,
    start_ms: u64,
    end_ms: u64,
}

fn sung_letters(words: &[LyricWord]) -> Vec<SungLetter> {
    words
        .iter()
        .flat_map(|w| {
            let count = letters(&w.text).count() as u64;
            let length = w.end_ms.saturating_sub(w.start_ms);
            let at = move |i: u64| w.start_ms + length * i / count.max(1);
            letters(&w.text).zip(0..).map(move |(letter, i)| SungLetter {
                letter,
                start_ms: at(i),
                end_ms: at(i + 1),
            })
        })
        .collect()
}

#[cfg(test)]
pub(super) fn plain(lines: &[Option<&str>]) -> Translation {
    let lines = lines.iter().map(|t| t.map(str::to_owned)).collect();
    TranslationFields::<_, Vec<WordPair>> { lines, pairs: Vec::new() }.into()
}

#[cfg(test)]
pub(super) fn pairs(of: &[(&str, &str)]) -> Vec<WordPair> {
    of.iter().map(|(a, b)| (a.to_string(), b.to_string()).into()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, start_ms: u64, end_ms: u64) -> LyricWord {
        LyricWord { text: text.into(), start_ms, end_ms, bg: false }
    }

    fn line(words: &[LyricWord], translation: &str) -> LyricLine {
        LyricLine {
            text: words.iter().map(|w| w.text.as_str()).collect(),
            words: Some(words.to_vec()),
            translation: Some(translation.into()),
            ..Default::default()
        }
    }

    fn rain() -> LyricLine {
        let words = [word("雨", 0, 100), word("が止ん", 100, 400), word("だら", 400, 600)];
        line(&words, "비가 그치면")
    }

    #[test]
    fn a_translated_word_is_lit_while_its_original_is_sung() {
        let timed = time_pairs(&rain(), &pairs(&[("雨が", "비가"), ("止んだら", "그치면")]));
        assert_eq!(timed, Some(vec![word("비가 ", 0, 200), word("그치면", 200, 600)]));
    }

    #[test]
    fn only_pairs_in_the_order_they_are_sung_are_timed() {
        let words = [word("I ", 0, 100), word("love ", 100, 200), word("the rain", 200, 400)];
        let love = line(&words, "난 비를 사랑해");
        let scrambled = [("I", "난"), ("love", "사랑해"), ("the rain", "비를")];
        assert_eq!(time_pairs(&love, &pairs(&scrambled)), None);
        let incomplete = [("I", "난"), ("love", "비를"), ("the", "사랑해")];
        assert_eq!(time_pairs(&love, &pairs(&incomplete)), None);
    }

    #[test]
    fn case_punctuation_and_words_without_a_counterpart_do_not_matter() {
        let words = [word("Baby, ", 0, 100), word("to", 100, 200), word("night", 200, 300)];
        let trailing = pairs(&[("baby", "자기야"), ("to", ""), ("night", "오늘 밤")]);
        assert_eq!(
            time_pairs(&line(&words, "자기야, 오늘 밤!"), &trailing),
            Some(vec![word("자기야, ", 0, 200), word("오늘 밤!", 200, 300)])
        );
        let leading = pairs(&[("", "아,"), ("Baby", "자기야"), ("tonight", "오늘 밤")]);
        assert_eq!(
            time_pairs(&line(&words, "아, 자기야 오늘 밤"), &leading),
            Some(vec![word("아, 자기야 ", 0, 100), word("오늘 밤", 100, 300)])
        );
    }

    #[test]
    fn a_song_sweeps_once_enough_of_its_divided_lines_can() {
        let sweeps = |in_order: usize, undivided: usize, scrambled: usize| {
            let of = |n: usize, of: &[(&str, &str)]| {
                let text = "비가 그치면".to_owned();
                vec![Some(TranslatedLine { text, pairs: pairs(of) }); n]
            };
            let translation = Translation {
                lines: [
                    of(in_order, &[("雨が", "비가"), ("止んだら", "그치면")]),
                    of(undivided, &[("雨が止んだら", "비가 그치면")]),
                    of(scrambled, &[("雨が", "그치면"), ("止んだら", "비가")]),
                ]
                .concat(),
            };
            let mut lines = vec![rain(); translation.lines.len()];
            time_translations(&mut lines, &translation);
            lines.iter().filter(|l| l.translation_words.is_some()).count()
        };
        assert_eq!(sweeps(7, 0, 3), 7);
        assert_eq!(sweeps(6, 0, 4), 0);
        assert_eq!(sweeps(7, 8, 3), 15);
        assert_eq!(sweeps(0, 3, 0), 0);
    }

    #[test]
    fn pairs_that_stop_before_the_last_line_are_not_offered_to_others() {
        let rain = || pairs(&[("雨が", "비가"), ("止んだら", "그치면")]);
        let offered = |paired: [bool; 3]| {
            let line = |paired| {
                let pairs = if paired { rain() } else { Vec::new() };
                Some(TranslatedLine { text: "비가 그치면".into(), pairs })
            };
            let mut translation = Translation { lines: paired.map(line).to_vec() };
            translation.lines.push(None);
            translation.drop_unfinished_pairs();
            translation.lines.iter().flatten().filter(|l| !l.pairs.is_empty()).count()
        };
        assert_eq!(offered([true, true, false]), 0);
        assert_eq!(offered([true, false, true]), 2);
    }

    #[test]
    fn pairs_travel_beside_the_lines_older_versions_read() {
        let json = r#"{"lines":["비가 그치면",null],"pairs":[[["雨が","비가"]],[]]}"#;
        let t: Translation = serde_json::from_str(json).unwrap();
        assert_eq!(t.lines[0].as_ref().unwrap().pairs, pairs(&[("雨が", "비가")]));
        assert_eq!(serde_json::to_string(&t).unwrap(), json);

        let old: Translation = serde_json::from_str(r#"{"lines":["안녕",null]}"#).unwrap();
        assert_eq!(old, plain(&[Some("안녕"), None]));
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"lines":["안녕",null]}"#);
    }
}
