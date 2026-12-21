//! Fork: on-device lyrics-to-audio alignment and lyric candidate scoring for limusic.
//!
//! The acoustic model (by default [`neulus/affogato`](https://huggingface.co/neulus/affogato)) is
//! the Whisper-small encoder with a linear phone head, exported to ONNX. It turns audio into 50 Hz
//! scores over 120 broad IPA phones ([`Engine`], the expensive part, run once per recording and
//! cacheable as [`Emissions`]). Everything after that is cheap CPU work in [`Decoder`]: lyrics to
//! phones, word timing by forced alignment, and how well a candidate lyric fits the recording.

pub mod audio;
pub mod decode;
pub mod engine;
pub mod g2p;
mod guide;
pub mod mel;
pub mod model;
pub mod pick;
pub mod score;

pub use decode::LineZones;
pub use engine::{Emissions, Engine, EngineOptions};
pub use g2p::SongLang;
pub use model::{ModelDir, ModelSource, Quant};

use g2p::ipa::Vocab;
use model::DecodeConfig;

/// A lyric as words per line, in performance order.
pub type Words = Vec<Vec<String>>;

/// A lyric turned into phone ids: `[line][word] → ids`.
pub struct Prepared {
    phones: Vec<Vec<Vec<u32>>>,
}

impl Prepared {
    /// Phone ids, `[line][word] → ids`.
    pub fn phones(&self) -> &[Vec<Vec<u32>>] {
        &self.phones
    }

    pub fn phone_count(&self) -> usize {
        self.phones.iter().flatten().map(Vec::len).sum()
    }

    pub fn flat(&self) -> Vec<u32> {
        self.phones.iter().flatten().flatten().copied().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WordTiming {
    pub start_sec: f64,
    pub end_sec: f64,
    /// Mean probability the model gave the word's phones over the frames it got, 0..1. `None` for
    /// a word with nothing to pronounce, which is placed where its neighbours leave room.
    pub confidence: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LineTiming {
    pub words: Vec<WordTiming>,
    /// Phone-weighted mean of the words' confidences; `None` when no word has phones.
    pub confidence: Option<f32>,
}

impl LineTiming {
    pub fn start_sec(&self) -> Option<f64> {
        self.words.iter().find(|w| w.confidence.is_some()).map(|w| w.start_sec)
    }

    pub fn end_sec(&self) -> Option<f64> {
        self.words.iter().rev().find(|w| w.confidence.is_some()).map(|w| w.end_sec)
    }
}

/// How well a candidate lyric fits a recording (both lower is better). See [`score`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub greedy_distance: f32,
    pub fit_cost: f32,
}

/// Lyrics → phones → timings and fit scores, on frame scores already computed.
pub struct Decoder {
    pub vocab: Vocab,
    vowels: Vec<bool>,
    decode: DecodeConfig,
}

impl Decoder {
    pub fn new(model: &ModelDir) -> Decoder {
        let c = &model.config;
        let vocab = Vocab::new(model.tokens.clone(), c.blank_id as u32, c.unk_id as u32);
        let vowels = model
            .tokens
            .iter()
            .map(|t| t.chars().count() == 1 && c.decode.word_onset_vowels.contains(t.as_str()))
            .collect();
        Decoder { vocab, vowels, decode: c.decode.clone() }
    }

    pub fn prepare(&self, words: &Words, lang: &SongLang) -> Prepared {
        Prepared { phones: g2p::phonemize(words, lang, &self.vocab) }
    }

    pub fn greedy(&self, em: &Emissions) -> Vec<u32> {
        score::greedy(em, self.vocab.blank, self.vocab.unk)
    }

    /// Word timings of the whole lyric, or `None` when it has more phones than the recording can
    /// hold even at double frame rate. Words without phones get a zero-length span at the end of
    /// the word before them (or the start of the next, for a leading one). With `line_zones`, the
    /// lyric is aligned again with each line nudged toward where most of it landed (see
    /// [`LineZones`]); its lines need to be the lyric's real lines.
    pub fn align(
        &self,
        em: &Emissions,
        lyric: &Prepared,
        line_zones: Option<&LineZones>,
    ) -> Option<Vec<LineTiming>> {
        let mut ids = Vec::new();
        let mut inter_word = vec![true];
        let mut line_of = Vec::new();
        for (line, words) in lyric.phones.iter().enumerate() {
            for w in words {
                for (k, &id) in w.iter().enumerate() {
                    ids.push(id);
                    inter_word.push(k + 1 == w.len());
                    line_of.push(line);
                }
            }
        }
        let pass = |zones: Option<&decode::Zones>| {
            decode::banded::forced_align(
                em,
                &ids,
                &inter_word,
                self.vocab.blank as usize,
                self.decode.blank_bias,
                self.decode.intra_word_blank_penalty,
                zones,
            )
        };
        let mut spans = pass(None)?;
        if let Some(cfg) = line_zones {
            for _ in 1..cfg.passes {
                let zones = decode::line_zones(&spans, &line_of, cfg, em.frame_sec);
                spans = pass(Some(&zones))?;
            }
        }
        decode::word_onsets(&mut spans, &ids, &inter_word[..ids.len()], self.vocab.unk, |id| {
            self.vowels[id as usize]
        });

        let fs = em.frame_sec;
        let mut i = 0;
        let mut lines: Vec<LineTiming> = Vec::with_capacity(lyric.phones.len());
        for words in &lyric.phones {
            let mut timed = Vec::with_capacity(words.len());
            let (mut conf_sum, mut conf_n) = (0f32, 0usize);
            for w in words {
                if w.is_empty() {
                    timed.push(WordTiming {
                        start_sec: f64::NAN,
                        end_sec: f64::NAN,
                        confidence: None,
                    });
                    continue;
                }
                let first = i;
                let mut score = 0f32;
                for &id in w {
                    let sf = spans.starts[i].min(em.frames.saturating_sub(1));
                    let ef = spans.ends[i].clamp(sf + 1, em.frames);
                    let mean: f32 = (sf..ef).map(|t| em.row(t)[id as usize].exp()).sum::<f32>()
                        / (ef - sf) as f32;
                    score += mean;
                    i += 1;
                }
                let last = i - 1;
                let start = spans.starts[first].min(em.frames.saturating_sub(1));
                let end = spans.ends[last].clamp(start + 1, em.frames);
                conf_sum += score;
                conf_n += w.len();
                timed.push(WordTiming {
                    start_sec: start as f64 * fs,
                    end_sec: end as f64 * fs,
                    confidence: Some(score / w.len() as f32),
                });
            }
            lines.push(LineTiming {
                words: timed,
                confidence: (conf_n > 0).then(|| conf_sum / conf_n as f32),
            });
        }
        fill_unvoiced(&mut lines);
        Some(lines)
    }
}

/// Zero-length spans for words without phones: at the previous timed word's end, else the next
/// one's start, else 0.
fn fill_unvoiced(lines: &mut [LineTiming]) {
    let mut prev_end: Option<f64> = None;
    let mut pending: Vec<(usize, usize)> = Vec::new();
    for li in 0..lines.len() {
        for wi in 0..lines[li].words.len() {
            let w = lines[li].words[wi];
            if w.confidence.is_some() {
                for (pl, pw) in pending.drain(..) {
                    let t = w.start_sec;
                    lines[pl].words[pw].start_sec = t;
                    lines[pl].words[pw].end_sec = t;
                }
                prev_end = Some(w.end_sec);
            } else if let Some(t) = prev_end {
                lines[li].words[wi].start_sec = t;
                lines[li].words[wi].end_sec = t;
            } else {
                pending.push((li, wi));
            }
        }
    }
    for (pl, pw) in pending {
        lines[pl].words[pw].start_sec = 0.0;
        lines[pl].words[pw].end_sec = 0.0;
    }
}
