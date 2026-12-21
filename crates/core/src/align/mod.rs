//! Fork: on-device lyrics alignment (`crates/lyric-align`).
//!
//! - `merge` (the lyrics hook): lays a stored alignment onto a lyric the settings say to align, and
//!   queues a job for the playing song when there is none yet, or when "pick lyrics by listening"
//!   hasn't run for it.
//! - `worker`: one background thread. Per job: ONNX Runtime (karaoke's, downloaded alone when
//!   missing), the model (a folder, or a Hugging Face repo downloaded once), the song's audio
//!   (local file, downloaded copy, or the stream through mpv), frame scores (cached on disk), then
//!   the pick and the word timing, stored in `align_cache` and announced with `lyrics-updated`.
//! - `store`, `config`, `runtime`, `commands`.

pub mod config;
mod runtime;
mod store;
pub mod worker;

use std::path::Path;
use std::sync::{Arc, OnceLock};

use crate::karaoke_model::ModelManager;

use crate::lyrics::{LyricLine, LyricWord, Lyrics, LyricsRequest};
use crate::state::AppState;
use config::{AlignConfig, Kind};
use store::StoredLine;

pub use worker::Align;

/// Mean confidence across sung lines. Decide once: provider and model clocks can differ.
const MIN_SONG_CONFIDENCE: f32 = 0.2;

/// Advance model cues at display time so cached alignments stay in raw audio time.
const MODEL_LEAD_MS: u64 = 300;

static ALIGN: OnceLock<Arc<Align>> = OnceLock::new();
/// Karaoke's models, whose runtime folder the aligner shares (`runtime`).
static MODELS: OnceLock<Arc<ModelManager>> = OnceLock::new();

/// The module's state, once [`init`] has run.
pub fn get() -> Option<&'static Arc<Align>> {
    ALIGN.get()
}

fn models() -> Option<&'static Arc<ModelManager>> {
    MODELS.get()
}

pub fn init(data_dir: &Path, state: Arc<AppState>, models: Arc<ModelManager>) {
    if let Err(e) = state.db.with_raw_conn(store::create) {
        tracing::warn!(error = %e, "align: creating align tables failed");
    }
    let _ = MODELS.set(models);
    let _ = ALIGN.set(Arc::new(Align::new(data_dir.join("align"), state)));
}

pub fn shutdown() {
    if let Some(a) = get() {
        a.at_exit();
    }
}

/// Saves the settings and asks the lyrics views to fetch again, so the playing song is aligned
/// (or shown without alignment) under the new settings.
pub async fn set_config(state: &AppState, config: AlignConfig) -> Result<AlignConfig, String> {
    let config = config.validated()?;
    config.save(&state.db)?;
    if let Some(align) = get() {
        align.forget_failures();
        align.emit_status();
    }
    refetch_current(state).await;
    Ok(config)
}

/// Tries a song that failed again: its lyrics are fetched anew, which queues it.
pub fn retry(state: &AppState, video_id: &str) {
    if let Some(align) = get() {
        align.forget_failure(video_id);
    }
    let _ = state.app.emit("lyrics-updated", video_id);
}

/// Downloads ONNX Runtime and the model if needed and loads the model.
pub async fn prepare() -> Result<(), String> {
    let align = get().ok_or("the aligner is not set up")?.clone();
    crate::rt::spawn_blocking(move || align.prepare()).await.map_err(|e| e.to_string())?
}

/// Drops every stored alignment and score; the playing song's lyrics are fetched anew.
pub async fn clear_cache(state: &AppState) -> Result<u64, String> {
    let n = get().ok_or("the aligner is not set up")?.clear_cache()?;
    refetch_current(state).await;
    Ok(n)
}

async fn refetch_current(state: &AppState) {
    if let Some(item) = state.current_item().await {
        let _ = state.app.emit("lyrics-updated", &item.video_id);
    }
}

/// What `lyrics.rs` keeps of a lyrics request for [`Hook::merge`].
pub struct Hook {
    req: LyricsRequest,
    /// The source picker's preview: lay a stored alignment, queue nothing.
    preview: bool,
    candidates: Option<tokio::sync::mpsc::UnboundedReceiver<Lyrics>>,
}

pub fn copy_request(req: &LyricsRequest) -> LyricsRequest {
    LyricsRequest {
        video_id: req.video_id.clone(),
        title: req.title.clone(),
        artists: req.artists.clone(),
        album: req.album.clone(),
        duration: req.duration,
        searched: req.searched,
    }
}

impl Hook {
    pub fn new(req: &LyricsRequest, preview: bool) -> Self {
        Self { req: copy_request(req), preview, candidates: None }
    }

    pub fn collect_providers(
        &mut self,
        state: &AppState,
    ) -> Option<tokio::sync::mpsc::UnboundedSender<Lyrics>> {
        let cfg = AlignConfig::load(&state.db);
        if !cfg.pick_source
            || !cfg.active()
            || state.db.with_raw_conn(|c| store::picked(c, &self.req.video_id, &cfg.model))
        {
            return None;
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.candidates = Some(rx);
        Some(tx)
    }

    pub fn merge(self, state: &AppState, lyrics: &mut Lyrics) {
        let cfg = AlignConfig::load(&state.db);
        if !cfg.active()
            || lyrics.instrumental
            || lyrics.lines.iter().all(|l| l.text.trim().is_empty())
        {
            return;
        }
        let id = &self.req.video_id;
        let kind = kind(lyrics);
        let (timed, needs_alignment) = if cfg.mode.covers(kind) {
            let hash = lyric_hash(lyrics);
            match state.db.with_raw_conn(|c| store::get(c, id, &hash, &cfg.align_key())) {
                // A rejected alignment is still a cache hit.
                Some(lines) => (apply(lyrics, &lines, kind), false),
                None => (0, true),
            }
        } else {
            (0, false)
        };
        if self.preview {
            return;
        }
        let Some(a) = get() else { return };
        a.shown(id, timed, lyrics.lines.len());
        let pick = cfg.pick_source
            && !lyrics.pinned
            && !state.db.with_raw_conn(|c| store::picked(c, id, &cfg.model));
        if needs_alignment || pick {
            a.schedule(self.req, lyrics.clone(), self.candidates);
        }
    }
}

pub fn kind(l: &Lyrics) -> Kind {
    if !l.synced {
        Kind::Unsynced
    } else if l.lines.iter().any(|x| x.words.as_ref().is_some_and(|w| !w.is_empty())) {
        Kind::Word
    } else {
        Kind::Line
    }
}

/// The lyric's identity for `align_cache`: SHA-256 of its lines, whitespace-normalised, joined by
/// newlines (the same scheme as the AI translation cache).
pub fn lyric_hash(l: &Lyrics) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (i, line) in l.lines.iter().enumerate() {
        if i > 0 {
            h.update(b"\n");
        }
        h.update(line.text.split_whitespace().collect::<Vec<_>>().join(" ").as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Use a single timing source for the whole lyric. Without provider timing there's
/// nothing to fall back to. Return the number of lines with aligned vocals.
fn apply(l: &mut Lyrics, stored: &[StoredLine], kind: Kind) -> usize {
    if stored.len() != l.lines.len() {
        return 0;
    }
    let mut count = 0;
    let mut confidence = 0.0;
    for score in stored.iter().filter_map(|line| line.confidence) {
        count += 1;
        confidence += f64::from(score);
    }
    if count == 0
        || (kind != Kind::Unsynced && confidence < f64::from(MIN_SONG_CONFIDENCE) * count as f64)
    {
        return 0;
    }
    let mut prev_end = 0u64;
    for (line, s) in l.lines.iter_mut().zip(stored) {
        let mut timed = s.words.iter().filter(|w| w.confidence.is_some());
        if let Some(first) = timed.next() {
            let last = timed.next_back().unwrap_or(first);
            line.time_ms = Some(first.start_ms.saturating_sub(MODEL_LEAD_MS));
            prev_end = last.end_ms.saturating_sub(MODEL_LEAD_MS);
        } else {
            // Separators and unpronounceable lines must not reintroduce provider cues.
            line.time_ms = Some(prev_end);
        }
        line.end_time_ms = Some(prev_end);
        line.words = (!s.words.is_empty()).then(|| {
            s.words
                .iter()
                .map(|w| {
                    // Backing vocals are not part of the lead alignment.
                    let lead = if w.bg { 0 } else { MODEL_LEAD_MS };
                    LyricWord {
                        text: w.text.clone(),
                        start_ms: w.start_ms.saturating_sub(lead),
                        end_ms: w.end_ms.saturating_sub(lead),
                        bg: w.bg,
                    }
                })
                .collect()
        });
    }
    l.synced = true;
    l.offset_ms = 0;
    count
}

/// The words the aligner times for one line, and how each is shown. A line with words keeps them
/// (background vocals are left out of the alignment, sung over the lead); one without is split
/// with `lyric_align::g2p::split_words`, each piece shown with the text up to the next piece, so
/// the words still spell the whole line.
pub struct LineUnits {
    /// Display text of every word, background ones included.
    pub shown: Vec<String>,
    pub bg: Vec<bool>,
    /// Indices into `shown` the aligner times, and the text it reads for each.
    pub timed: Vec<(usize, String)>,
}

pub fn line_units(line: &LyricLine, lang: &lyric_align::SongLang) -> LineUnits {
    if let Some(words) = line.words.as_ref().filter(|w| !w.is_empty()) {
        return LineUnits {
            shown: words.iter().map(|w| w.text.clone()).collect(),
            bg: words.iter().map(|w| w.bg).collect(),
            timed: words
                .iter()
                .enumerate()
                .filter(|(_, w)| !w.bg && !w.text.trim().is_empty())
                .map(|(i, w)| (i, w.text.trim().to_owned()))
                .collect(),
        };
    }
    let text = line.text.as_str();
    let pieces = lyric_align::g2p::split_words(text, lang);
    let mut starts = Vec::with_capacity(pieces.len());
    let mut cursor = 0;
    for p in &pieces {
        let at = text[cursor..].find(p.as_str()).map(|i| cursor + i);
        starts.push(at);
        if let Some(a) = at {
            cursor = a + p.len();
        }
    }
    let mut shown = Vec::with_capacity(pieces.len());
    for (i, p) in pieces.iter().enumerate() {
        let start = if i == 0 { Some(0) } else { starts[i] };
        let end = starts.iter().skip(i + 1).flatten().next().copied().unwrap_or(text.len());
        shown.push(match start {
            Some(s) if s <= end && text.is_char_boundary(s) && text.is_char_boundary(end) => {
                text[s..end].to_owned()
            }
            _ => format!("{p} "),
        });
    }
    LineUnits {
        bg: vec![false; pieces.len()],
        timed: pieces.iter().cloned().enumerate().collect(),
        shown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lang() -> lyric_align::SongLang {
        lyric_align::SongLang::detect(&["hello"], Some("en"))
    }

    #[test]
    fn split_words_still_spell_the_line() {
        let line = LyricLine { text: "  Hello, world — again!".into(), ..Default::default() };
        let u = line_units(&line, &lang());
        assert_eq!(u.shown.concat(), line.text);
        assert_eq!(
            u.timed.iter().map(|t| t.1.as_str()).collect::<Vec<_>>(),
            ["Hello,", "world", "again!"]
        );
    }

    #[test]
    fn background_words_are_shown_but_not_timed() {
        let w = |t: &str, bg| LyricWord { text: t.into(), start_ms: 0, end_ms: 0, bg };
        let line = LyricLine {
            text: "a b".into(),
            words: Some(vec![w("a ", false), w("(b)", true)]),
            ..Default::default()
        };
        let u = line_units(&line, &lang());
        assert_eq!(u.timed, vec![(0, "a".to_owned())]);
        assert_eq!(u.bg, [false, true]);
    }

    fn stored(conf: Option<f32>) -> StoredLine {
        StoredLine {
            words: vec![store::StoredWord {
                text: "x".into(),
                start_ms: 1000,
                end_ms: 1500,
                confidence: conf,
                bg: false,
            }],
            confidence: conf,
        }
    }

    #[test]
    fn fast_lyrics_use_one_clock_even_across_a_weak_line() {
        let mut l = Lyrics {
            synced: true,
            offset_ms: 200,
            lines: vec![
                LyricLine { time_ms: Some(107104), ..Default::default() },
                LyricLine { time_ms: Some(107552), ..Default::default() },
            ],
            ..Default::default()
        };
        let mut weak = stored(Some(0.197));
        weak.words[0].start_ms = 106600;
        weak.words[0].end_ms = 107080;
        let mut strong = stored(Some(0.267));
        strong.words[0].start_ms = 107080;
        strong.words[0].end_ms = 107780;
        assert_eq!(apply(&mut l, &[weak, strong], Kind::Line), 2);
        assert_eq!(l.lines[0].time_ms, Some(106300));
        assert_eq!(l.lines[0].end_time_ms, Some(106780));
        assert_eq!(l.lines[1].time_ms, Some(106780));
        let word = &l.lines[0].words.as_ref().unwrap()[0];
        assert_eq!((word.start_ms, word.end_ms), (106300, 106780));
        assert_eq!(l.offset_ms, 0);
    }

    #[test]
    fn weak_song_keeps_all_provider_words_and_offset_even_on_strong_lines() {
        let word = LyricWord { text: "x".into(), start_ms: 900, end_ms: 1300, bg: false };
        let mut l = Lyrics {
            synced: true,
            offset_ms: 200,
            lines: vec![
                LyricLine { time_ms: Some(900), words: Some(vec![word]), ..Default::default() },
                LyricLine { time_ms: Some(2000), ..Default::default() },
            ],
            ..Default::default()
        };
        assert_eq!(apply(&mut l, &[stored(Some(0.32)), stored(Some(0.04))], Kind::Word), 0);
        assert_eq!(l.offset_ms, 200, "the view still applies the offset, once");
        assert_eq!(l.lines[0].time_ms, Some(900));
        let word = &l.lines[0].words.as_ref().unwrap()[0];
        assert_eq!((word.start_ms, word.end_ms), (900, 1300));
        assert_eq!(l.lines[1].time_ms, Some(2000));
        assert!(l.lines[1].words.is_none());
    }

    #[test]
    fn separators_do_not_lower_confidence_or_keep_provider_cues() {
        let mut l = Lyrics {
            synced: true,
            lines: vec![
                LyricLine::default(),
                LyricLine { time_ms: Some(3000), end_time_ms: Some(4000), ..Default::default() },
            ],
            ..Default::default()
        };
        let gap = StoredLine { words: vec![], confidence: None };
        assert_eq!(apply(&mut l, &[stored(Some(0.2)), gap], Kind::Line), 1);
        assert_eq!(l.lines[1].time_ms, Some(1200));
        assert_eq!(l.lines[1].end_time_ms, Some(1200));
    }

    #[test]
    fn unsynced_lyrics_take_every_line_and_become_synced() {
        let mut l = Lyrics {
            lines: vec![
                LyricLine { text: "x".into(), ..Default::default() },
                LyricLine { text: "".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        let empty = StoredLine { words: vec![], confidence: None };
        assert_eq!(apply(&mut l, &[stored(Some(0.01)), empty], Kind::Unsynced), 1);
        assert!(l.synced);
        assert_eq!(l.lines[1].time_ms, Some(1200));
    }

    #[test]
    fn early_model_cues_stop_at_zero() {
        let mut l = Lyrics { lines: vec![LyricLine::default()], ..Default::default() };
        let mut line = stored(Some(0.9));
        line.words[0].start_ms = 100;
        line.words[0].end_ms = 250;
        apply(&mut l, &[line], Kind::Unsynced);
        assert_eq!((l.lines[0].time_ms, l.lines[0].end_time_ms), (Some(0), Some(0)));
        let word = &l.lines[0].words.as_ref().unwrap()[0];
        assert_eq!((word.start_ms, word.end_ms), (0, 0));
    }
}
