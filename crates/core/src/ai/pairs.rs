use serde::{Deserialize, Serialize, Serializer};

use crate::lyrics::{LyricLine, LyricWord};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "PairFields")]
pub struct WordPair {
    pub original: String,
    pub translated: String,
    pub place: Option<usize>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PairFields {
    Placed(String, String, usize),
    Unplaced(String, String),
}

impl From<PairFields> for WordPair {
    fn from(fields: PairFields) -> Self {
        match fields {
            PairFields::Placed(original, translated, place) => {
                Self { original, translated, place: Some(place) }
            }
            PairFields::Unplaced(original, translated) => (original, translated).into(),
        }
    }
}

impl From<(String, String)> for WordPair {
    fn from((original, translated): (String, String)) -> Self {
        Self { original, translated, place: None }
    }
}

impl Serialize for WordPair {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self { original, translated, place } = self;
        match place {
            Some(place) => (original, translated, place).serialize(serializer),
            None => (original, translated).serialize(serializer),
        }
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
    pub fn is_paired(&self) -> bool {
        self.lines.iter().flatten().any(|line| !line.pairs.is_empty())
    }

    pub fn without_pairs(mut self) -> Self {
        for line in self.lines.iter_mut().flatten() {
            line.pairs.clear();
        }
        self
    }

    pub fn without_places(mut self) -> Self {
        for pair in self.lines.iter_mut().flatten().flat_map(|line| &mut line.pairs) {
            pair.place = None;
        }
        self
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
    for (line, translated) in lines.iter_mut().zip(&translation.lines) {
        time_translation(line, translated.as_ref());
    }
}

pub fn time_translation(line: &mut LyricLine, translated: Option<&TranslatedLine>) {
    line.translation_words = translated.and_then(|t| time_pairs(line, &t.pairs));
}

struct TranslatedPhrase {
    text: String,
    sung_with: usize,
    place: Option<usize>,
}

fn time_pairs(line: &LyricLine, pairs: &[WordPair]) -> Option<Vec<LyricWord>> {
    let translation = line.translation.as_deref()?;
    let mut sung = sung_letters(line.words.as_deref()?).into_iter();
    let mut spans: Vec<(u64, u64)> = Vec::with_capacity(pairs.len());
    let mut phrases: Vec<TranslatedPhrase> = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let is_translated = letters(&pair.translated).next().is_some();
        let mut own: Option<(u64, u64)> = None;
        for letter in letters(&pair.original) {
            let at = sung.next().filter(|s| s.letter == letter)?;
            own = Some((own.map_or(at.start_ms, |(start, _)| start), at.end_ms));
        }
        if let Some((start_ms, end_ms)) = own {
            let is_latest_used = phrases.last().is_some_and(|p| p.sung_with + 1 == spans.len());
            match spans.last_mut() {
                Some(latest) if !is_translated || !is_latest_used => latest.1 = end_ms,
                Some(_) | None => spans.push((start_ms, end_ms)),
            }
        }
        if is_translated {
            let sung_with = spans.len().saturating_sub(1);
            let text = pair.translated.clone();
            phrases.push(TranslatedPhrase { text, sung_with, place: pair.place });
        }
    }
    if sung.next().is_some() {
        return None;
    }
    if phrases.iter().all(|phrase| phrase.place.is_some()) {
        phrases.sort_by_key(|phrase| phrase.place);
    } else {
        phrases = ordered_by_spelling(translation, phrases)?;
    }
    phrases.dedup_by(|phrase, previous| {
        let is_sung_together = phrase.sung_with == previous.sung_with;
        if is_sung_together {
            previous.text.push_str(&phrase.text);
        }
        is_sung_together
    });
    let mut words = Vec::with_capacity(phrases.len());
    let mut texts = Vec::with_capacity(phrases.len());
    for TranslatedPhrase { text, sung_with, .. } in phrases {
        let &(start_ms, end_ms) = spans.get(sung_with)?;
        words.push(LyricWord { text: String::new(), start_ms, end_ms, bg: false });
        texts.push(Some(text));
    }
    crate::romanize::time_reading(translation, &words, &texts)
}

fn ordered_by_spelling(
    translation: &str,
    phrases: Vec<TranslatedPhrase>,
) -> Option<Vec<TranslatedPhrase>> {
    let translation = spelling(translation);
    let mut rest = translation.as_slice();
    let mut ordered: Vec<TranslatedPhrase> = Vec::with_capacity(phrases.len());
    let mut unplaced: Vec<(Vec<SpelledLetter>, TranslatedPhrase)> =
        phrases.into_iter().map(|phrase| (spelling(&phrase.text), phrase)).collect();
    while !unplaced.is_empty() {
        let (at, _) = unplaced
            .iter()
            .enumerate()
            .filter_map(|(at, (spelled, _))| Some((at, closeness(spelled, rest)?)))
            .rev()
            .max_by_key(|&(_, closeness)| closeness)?;
        let (spelled, phrase) = unplaced.remove(at);
        rest = &rest[spelled.len()..];
        ordered.push(phrase);
    }
    rest.is_empty().then_some(ordered)
}

struct SpelledLetter {
    letter: char,
    starts_word: bool,
}

fn spelling(text: &str) -> Vec<SpelledLetter> {
    let mut starts_word = true;
    let mut spelled = Vec::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            for letter in c.to_lowercase() {
                spelled.push(SpelledLetter { letter, starts_word });
                starts_word = false;
            }
        } else {
            starts_word = true;
        }
    }
    spelled
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Closeness {
    keeps_word_breaks: bool,
    letters: usize,
}

fn closeness(phrase: &[SpelledLetter], rest: &[SpelledLetter]) -> Option<Closeness> {
    let (start, after) = rest.split_at_checked(phrase.len())?;
    let mut both = phrase.iter().zip(start);
    if !both.clone().all(|(a, b)| a.letter == b.letter) {
        return None;
    }
    let keeps_word_breaks = both.all(|(a, b)| a.starts_word == b.starts_word)
        && after.first().is_none_or(|next| next.starts_word);
    Some(Closeness { keeps_word_breaks, letters: phrase.len() })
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
    fn a_translated_word_is_lit_with_its_original_wherever_it_stands() {
        let words = [word("I ", 0, 100), word("love ", 100, 200), word("the rain", 200, 400)];
        let love = line(&words, "난 비를 사랑해");
        let crossing = [("I", "난"), ("love", "사랑해"), ("the rain", "비를")];
        assert_eq!(
            time_pairs(&love, &pairs(&crossing)),
            Some(vec![word("난 ", 0, 100), word("비를 ", 200, 400), word("사랑해", 100, 200)])
        );
    }

    #[test]
    fn one_original_lights_every_part_of_the_translation_that_says_it() {
        let words = [word("何かを", 0, 300), word("求めてしまう", 300, 900)];
        let split = [("何かを", "무언가를"), ("求めてしまう", "자꾸"), ("", "바라게 돼")];
        assert_eq!(
            time_pairs(&line(&words, "자꾸 무언가를 바라게 돼"), &pairs(&split)),
            Some(vec![
                word("자꾸 ", 300, 900),
                word("무언가를 ", 0, 300),
                word("바라게 돼", 300, 900)
            ])
        );
    }

    #[test]
    fn repeated_and_overlapping_words_are_told_apart() {
        let words = [word("Na! ", 0, 100), word("Na! ", 100, 200), word("now", 200, 300)];
        let repeated = [("Na!", "나!"), ("Na!", "나!"), ("now", "나중에")];
        assert_eq!(
            time_pairs(&line(&words, "나중에 나! 나!"), &pairs(&repeated)),
            Some(vec![word("나중에 ", 200, 300), word("나! ", 0, 100), word("나!", 100, 200)])
        );
    }

    #[test]
    fn a_phrase_is_placed_where_its_word_breaks_fit() {
        let words = [word("a ", 0, 100), word("b ", 100, 200), word("c", 200, 300)];
        let again = [("a", "다시"), ("b", "시작해"), ("c", "다")];
        assert_eq!(
            time_pairs(&line(&words, "다 시작해 다시"), &pairs(&again)),
            Some(vec![word("다 ", 200, 300), word("시작해 ", 100, 200), word("다시", 0, 100)])
        );
        let into = [("a", "into"), ("b", "in to"), ("c", "you")];
        assert_eq!(
            time_pairs(&line(&words, "in to you, into"), &pairs(&into)),
            Some(vec![word("in to ", 100, 200), word("you, ", 200, 300), word("into", 0, 100)])
        );
    }

    #[test]
    fn a_repeated_word_keeps_the_time_of_its_own_original() {
        let words = ["愛してるって", "君に", "君が", "知ってる"];
        let words: Vec<LyricWord> =
            words.iter().zip(0..).map(|(text, at)| word(text, at * 100, at * 100 + 100)).collect();
        let place = |original: &str, translated: &str, place| WordPair {
            original: original.into(),
            translated: translated.into(),
            place: Some(place),
        };
        let crossing = [
            place("愛してるって", "I love ", 2),
            place("君に", "you", 3),
            place("君が", "you ", 0),
            place("知ってる", "know ", 1),
        ];
        assert_eq!(
            time_pairs(&line(&words, "you know I love you"), &crossing),
            Some(vec![
                word("you ", 200, 300),
                word("know ", 300, 400),
                word("I love ", 0, 100),
                word("you", 100, 200)
            ])
        );
    }

    #[test]
    fn pairs_that_do_not_spell_both_lines_are_not_timed() {
        let words = [word("I ", 0, 100), word("love ", 100, 200), word("the rain", 200, 400)];
        let love = line(&words, "난 비를 사랑해");
        for broken in [
            &[("I", "난"), ("love", "비를"), ("the", "사랑해")][..],
            &[("I", "난"), ("love", "사랑해"), ("the rain", "비")],
            &[("I", "난"), ("love", "사랑해"), ("the rain", "비를 비를")],
            &[("", "난 비를 사랑해")],
            &[],
        ] {
            assert_eq!(time_pairs(&love, &pairs(broken)), None, "{broken:?}");
        }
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
    fn a_line_that_cannot_be_timed_leaves_the_others_lit() {
        let of = |of: &[(&str, &str)]| {
            Some(TranslatedLine { text: "비가 그치면".into(), pairs: pairs(of) })
        };
        let translation = Translation {
            lines: vec![
                of(&[("雨が", "비가"), ("止んだら", "그치면")]),
                of(&[("雨が", "비가"), ("止んだら", "그쳤다")]),
                of(&[]),
                None,
            ],
        };
        let mut lines = vec![rain(); translation.lines.len()];
        time_translations(&mut lines, &translation);
        let lit: Vec<bool> = lines.iter().map(|l| l.translation_words.is_some()).collect();
        assert_eq!(lit, [true, false, false, false]);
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

        let placed = r#"{"lines":["비가 그치면"],"pairs":[[["雨が","비가",0]]]}"#;
        let placed_line: Translation = serde_json::from_str(placed).unwrap();
        assert_eq!(placed_line.lines[0].as_ref().unwrap().pairs[0].place, Some(0));
        assert_eq!(serde_json::to_string(&placed_line).unwrap(), placed);
        assert!(!serde_json::to_string(&placed_line.without_places()).unwrap().contains(",0]"));
    }
}
