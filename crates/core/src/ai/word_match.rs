use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use futures_util::{stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinHandle;

use super::config::WordMatcher;
use super::pairs::{Translation, WordPair};
use super::sidecar::Sidecar;
use crate::romanize::phrases;

const LINES_PER_REQUEST: usize = 10;
const REQUESTS_AT_ONCE: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
struct PhrasedLine {
    original: Vec<String>,
    translated: Vec<String>,
}

#[derive(Deserialize)]
struct WordMatches {
    matches: Vec<Vec<usize>>,
    usage: serde_json::Value,
}

impl PhrasedLine {
    fn is_divisible(&self) -> bool {
        self.original.len() > 1 && self.translated.len() > 1
    }

    fn undivided(&self) -> Vec<WordPair> {
        vec![(self.original.concat(), self.translated.concat()).into()]
    }

    fn accepts(&self, matches: &[usize]) -> bool {
        matches.len() == self.translated.len() && matches.iter().all(|&m| m < self.original.len())
    }

    fn pairs(&self, matches: &[usize]) -> Vec<WordPair> {
        let mut renderings = vec![Vec::<(usize, String)>::new(); self.original.len()];
        let mut previous = None;
        for (place, (translated, &original)) in self.translated.iter().zip(matches).enumerate() {
            match renderings[original].last_mut() {
                Some((_, run)) if previous == Some(original) => run.push_str(translated),
                Some(_) | None => renderings[original].push((place, translated.clone())),
            }
            previous = Some(original);
        }
        let mut pairs = Vec::with_capacity(matches.len());
        let mut original = String::new();
        for (phrase, runs) in self.original.iter().zip(renderings) {
            original.push_str(phrase);
            for (place, translated) in runs {
                let original = std::mem::take(&mut original);
                pairs.push(WordPair { original, translated, place: Some(place) });
            }
        }
        if !original.is_empty() {
            pairs.push((original, String::new()).into());
        }
        pairs
    }
}

enum LineMatch {
    Unanswered,
    Found(Vec<usize>),
}

#[derive(Default)]
struct Progress {
    matches: HashMap<PhrasedLine, LineMatch>,
    collected: Vec<(usize, PhrasedLine)>,
    requests: Vec<JoinHandle<()>>,
}

pub struct WordMatching {
    sidecar: Sidecar,
    matcher: WordMatcher,
    originals: Vec<Vec<String>>,
    progress: Mutex<Progress>,
}

pub struct Batch(Vec<PhrasedLine>);

impl WordMatching {
    pub fn new(sidecar: Sidecar, matcher: WordMatcher, source: &[String]) -> Self {
        let originals = source.iter().map(|line| phrases(line)).collect();
        Self { sidecar, matcher, originals, progress: Mutex::default() }
    }

    fn phrased(&self, index: usize, translated: &str) -> Option<PhrasedLine> {
        let original = self.originals.get(index)?.clone();
        Some(PhrasedLine { original, translated: phrases(translated) })
    }

    pub fn collect(&self, index: usize, translated: &str) -> Option<Batch> {
        let line = self.phrased(index, translated).filter(PhrasedLine::is_divisible)?;
        let mut progress = self.progress.lock().unwrap();
        if progress.matches.contains_key(&line) {
            return None;
        }
        progress.matches.insert(line.clone(), LineMatch::Unanswered);
        progress.collected.push((index, line));
        let is_full = progress.collected.len() == LINES_PER_REQUEST;
        is_full.then(|| Batch(progress.collected.drain(..).map(|(_, line)| line).collect()))
    }

    pub fn drop_collected_from(&self, offset: usize) {
        let mut progress = self.progress.lock().unwrap();
        let Progress { matches, collected, .. } = &mut *progress;
        collected.retain(|(index, line)| {
            let is_kept = *index < offset;
            if !is_kept {
                matches.remove(line);
            }
            is_kept
        });
    }

    pub fn track(&self, request: JoinHandle<()>) {
        self.progress.lock().unwrap().requests.push(request);
    }

    pub async fn request(&self, batch: Batch) -> Result<(), String> {
        let WordMatcher { provider, model } = &self.matcher;
        let params = json!({ "provider": provider, "model": model, "lines": batch.0 });
        let reply = self.sidecar.call("match_words", params).await?;
        let WordMatches { matches, usage } =
            serde_json::from_value(reply).map_err(|e| format!("bad_output: {e}"))?;
        tracing::debug!(%usage, lines = batch.0.len(), "ai: word matching usage");
        let answers_every_line = matches.len() == batch.0.len()
            && batch.0.iter().zip(&matches).all(|(line, matches)| line.accepts(matches));
        if !answers_every_line {
            return Err("bad_output: the word matches do not fit the lines".into());
        }
        let found = matches.into_iter().map(LineMatch::Found);
        self.progress.lock().unwrap().matches.extend(batch.0.into_iter().zip(found));
        Ok(())
    }

    pub fn pairs(&self, index: usize, translated: &str) -> Vec<WordPair> {
        let Some(line) = self.phrased(index, translated) else { return Vec::new() };
        if !line.is_divisible() {
            return line.undivided();
        }
        match self.progress.lock().unwrap().matches.get(&line) {
            Some(LineMatch::Found(matches)) => line.pairs(matches),
            Some(LineMatch::Unanswered) | None => Vec::new(),
        }
    }

    pub async fn finish(&self, translation: &mut Translation) -> Result<(), String> {
        let running = std::mem::take(&mut self.progress.lock().unwrap().requests);
        for request in running {
            if let Err(error) = request.await {
                tracing::warn!(%error, "ai: a word matching request stopped");
            }
        }
        let outcomes: Vec<Result<(), String>> = stream::iter(self.unmatched(translation))
            .map(|batch| self.request(batch))
            .buffer_unordered(REQUESTS_AT_ONCE)
            .collect()
            .await;
        for (index, line) in translation.lines.iter_mut().enumerate() {
            if let Some(line) = line {
                line.pairs = self.pairs(index, &line.text);
            }
        }
        outcomes.into_iter().collect()
    }

    fn unmatched(&self, translation: &Translation) -> Vec<Batch> {
        let progress = self.progress.lock().unwrap();
        let mut seen: HashSet<PhrasedLine> = HashSet::new();
        let lines: Vec<PhrasedLine> = translation
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| self.phrased(index, &line.as_ref()?.text))
            .filter(PhrasedLine::is_divisible)
            .filter(|line| !matches!(progress.matches.get(line), Some(LineMatch::Found(_))))
            .filter(|line| seen.insert(line.clone()))
            .collect();
        lines.chunks(LINES_PER_REQUEST).map(|batch| Batch(batch.to_vec())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phrased(original: &str, translated: &str) -> PhrasedLine {
        PhrasedLine { original: phrases(original), translated: phrases(translated) }
    }

    fn placed(of: &[(&str, &str, Option<usize>)]) -> Vec<WordPair> {
        let pair = |&(original, translated, place): &(&str, &str, Option<usize>)| WordPair {
            original: original.into(),
            translated: translated.into(),
            place,
        };
        of.iter().map(pair).collect()
    }

    #[test]
    fn every_phrase_is_paired_with_the_one_it_renders_in_the_sung_order() {
        let now = phrased("この音に今は乗ろうよ", "지금은 이 소리에 몸을 맡기자");
        assert_eq!(now.original, ["この", "音に", "今は", "乗ろうよ"]);
        let paired = [
            ("この", "이 ", Some(1)),
            ("音に", "소리에 ", Some(2)),
            ("今は", "지금은 ", Some(0)),
            ("乗ろうよ", "몸을 맡기자", Some(3)),
        ];
        assert_eq!(now.pairs(&[2, 0, 1, 3, 3]), placed(&paired));
    }

    #[test]
    fn phrases_that_stand_apart_share_their_original() {
        let want = phrased("何かを求めてしまう", "자꾸 무언가를 바라게 돼");
        assert_eq!(want.original, ["何かを", "求めてしまう"]);
        let paired = [
            ("何かを", "무언가를 ", Some(1)),
            ("求めてしまう", "자꾸 ", Some(0)),
            ("", "바라게 돼", Some(2)),
        ];
        assert_eq!(want.pairs(&[1, 0, 1, 1]), placed(&paired));
    }

    #[test]
    fn phrases_nobody_renders_go_with_the_next_one() {
        let rain = phrased("I love the rain now", "난 비를 사랑해");
        let paired = [
            ("I ", "난 ", Some(0)),
            ("love ", "사랑해", Some(2)),
            ("the rain ", "비를 ", Some(1)),
            ("now", "", None),
        ];
        assert_eq!(rain.pairs(&[0, 3, 1]), placed(&paired));
    }

    #[test]
    fn matches_that_do_not_fit_the_line_are_refused() {
        let rain = phrased("雨が止んだら", "비가 그치면");
        assert!(rain.accepts(&[1, 1]));
        assert!(!rain.accepts(&[0]));
        assert!(!rain.accepts(&[0, 2]));
    }
}
