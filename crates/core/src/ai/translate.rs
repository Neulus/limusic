//! Fork: AI lyric translations. `merge` lays a cached translation over the lyrics `get_lyrics`
//! returns and, when there is none, starts a background job: shared cache, else the sidecar's
//! model, then the local cache, the shared cache, and `lyrics-updated` so the views ask again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::host::App;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::config::{self, AiConfig};
use super::pairs::{self, TranslatedLine, Translation};
use super::sidecar::{RpcError, Sidecar};
use super::word_match::{Batch, WordMatching};
use super::{hash, lang, shared, store};
use crate::db::Db;
use crate::lyrics::{LyricLine, Lyrics, LyricsRequest};
use crate::state::AppState;

/// How long a failed translation stays failed before `merge` tries the song again.
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// Lyrics longer than this go to the model in [`CHUNK`]-line pieces.
const CHUNK_OVER: usize = 150;
const CHUNK: usize = 100;
/// Songs whose state `ai_translation_state` remembers.
const STATES_KEPT: usize = 256;

/// A provider as the sidecar describes it (`providers`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiProvider {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub api_key: bool,
    #[serde(default)]
    pub oauth: bool,
    #[serde(default)]
    pub oauth_label: Option<String>,
    #[serde(default)]
    pub subscription: bool,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
}

/// A model as the sidecar describes it (`models`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiModel {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub thinking_levels: Vec<String>,
    #[serde(default)]
    pub context_window: Option<f64>,
    #[serde(default)]
    pub input: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AiClassifierProvider {
    #[serde(flatten)]
    pub provider: AiProvider,
    pub models: Vec<AiClassifierModel>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AiClassifierModel {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle,
    Queued,
    Translating,
    Done,
    Cached,
    SameLanguage,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Local,
    Shared,
    Fresh,
}

/// Where a song's translation stands (`ai_translation_state`, event `ai-translation`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTranslationState {
    pub video_id: String,
    pub state: Phase,
    pub model: Option<String>,
    pub error: Option<String>,
    pub origin: Option<Origin>,
}

impl AiTranslationState {
    pub fn idle(video_id: &str) -> Self {
        Self::new(video_id, Phase::Idle)
    }

    fn new(video_id: &str, state: Phase) -> Self {
        Self { video_id: video_id.to_owned(), state, model: None, error: None, origin: None }
    }

    fn failed(video_id: &str, error: &str) -> Self {
        Self { error: Some(error.to_owned()), ..Self::new(video_id, Phase::Error) }
    }
}

/// Emitted while a model streams lines: more of them arrived, or `reset` dropped some.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTranslationStreamEvent {
    pub video_id: String,
    pub reset: bool,
}

/// (lyrics hash, lang, provider/model as configured) — one translation in the making.
type Key = (String, String, String);

fn key(hash: &str, lang: &str, cfg: &AiConfig) -> Key {
    (hash.to_owned(), lang.to_owned(), format!("{}/{}", cfg.provider, cfg.model))
}

struct RunningJob {
    videos: Vec<String>,
    stream_id: String,
    model: Option<String>,
    prefer: bool,
    arrived: HashMap<usize, Option<TranslatedLine>>,
    word_matching: Option<Arc<WordMatching>>,
}

impl RunningJob {
    fn state(&self, video_id: &str) -> AiTranslationState {
        let phase = if self.model.is_some() { Phase::Translating } else { Phase::Queued };
        AiTranslationState { model: self.model.clone(), ..AiTranslationState::new(video_id, phase) }
    }

    fn tell_videos(&self, app: &App, reset: bool) {
        for video_id in self.videos.iter().cloned() {
            let _ = app.emit("ai-translation-stream", AiTranslationStreamEvent { video_id, reset });
        }
    }
}

#[derive(Default)]
struct Jobs {
    running: HashMap<Key, RunningJob>,
    failed: HashMap<Key, (Instant, String)>,
    states: HashMap<String, (Instant, AiTranslationState)>,
    last_video_id: Option<String>,
}

impl Jobs {
    fn announce(&mut self, app: &App, st: AiTranslationState) {
        let _ = app.emit("ai-translation", &st);
        if self.states.len() >= STATES_KEPT && !self.states.contains_key(&st.video_id) {
            let oldest = self.states.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.states.remove(&oldest);
            }
        }
        self.states.insert(st.video_id.clone(), (Instant::now(), st));
    }

    fn failure(&self, key: &Key, video_id: &str) -> Option<AiTranslationState> {
        let (_, error) = self.failed.get(key).filter(|(at, _)| at.elapsed() < RETRY_AFTER)?;
        Some(AiTranslationState::failed(video_id, error))
    }

    fn settle(&mut self, app: &App, key: &Key, settled: AiTranslationState) {
        if !self.follow(app, key, &settled.video_id) {
            let st = self.failure(key, &settled.video_id).unwrap_or(settled);
            self.announce(app, st);
        }
    }

    fn follow(&mut self, app: &App, key: &Key, video_id: &str) -> bool {
        for (_, running) in self.running.iter_mut().filter(|(other, _)| *other != key) {
            running.videos.retain(|v| v != video_id);
        }
        let Some(running) = self.running.get_mut(key) else { return false };
        if !running.videos.iter().any(|v| v == video_id) {
            running.videos.push(video_id.to_owned());
        }
        let st = running.state(video_id);
        self.announce(app, st);
        true
    }

    fn translating(&mut self, app: &App, key: &Key, model: &str) {
        let Some(running) = self.running.get_mut(key) else { return };
        running.model = Some(model.to_owned());
        let states: Vec<_> = running.videos.iter().map(|v| running.state(v)).collect();
        for st in states {
            self.announce(app, st);
        }
    }

    fn show_saved(&self, app: &App, key: &Key) {
        for video_id in self.running.get(key).into_iter().flat_map(|running| &running.videos) {
            let _ = app.emit("lyrics-updated", video_id);
        }
    }

    fn finish(&mut self, app: &App, key: Key, result: Result<Landed, String>) {
        let Some(running) = self.running.remove(&key) else { return };
        if let Err(error) = &result {
            tracing::warn!(videos = ?running.videos, %error, "ai: translation failed");
            self.failed.insert(key, (Instant::now(), error.clone()));
        }
        for video_id in running.videos {
            match &result {
                Ok(landed) => {
                    self.announce(app, landed.state(&video_id));
                    let _ = app.emit("lyrics-updated", &video_id);
                }
                Err(error) => {
                    self.announce(app, AiTranslationState::failed(&video_id, error));
                    if !running.arrived.is_empty() {
                        let ev = AiTranslationStreamEvent { video_id, reset: true };
                        let _ = app.emit("ai-translation-stream", &ev);
                    }
                }
            }
        }
    }
}

/// The module's managed state.
#[derive(Clone)]
pub struct Ai {
    pub sidecar: Sidecar,
    jobs: Arc<Mutex<Jobs>>,
    /// Provider id → its `defaultModel`, learnt from `providers`.
    defaults: Arc<Mutex<HashMap<String, String>>>,
}

impl Ai {
    pub fn new(sidecar: Sidecar) -> Self {
        Self { sidecar, jobs: Arc::default(), defaults: Arc::default() }
    }

    /// The sidecar's providers; remembers their default models.
    pub async fn providers(&self) -> Result<Vec<AiProvider>, String> {
        let v = self.sidecar.call("providers", json!({})).await?;
        let list: Vec<AiProvider> = serde_json::from_value(v).map_err(|e| e.to_string())?;
        let mut defaults = self.defaults.lock().unwrap();
        for p in &list {
            if let Some(m) = p.default_model.as_ref().filter(|m| !m.is_empty()) {
                defaults.insert(p.id.clone(), m.clone());
            }
        }
        Ok(list)
    }

    /// `provider/model` the config translates with, when known without asking the sidecar.
    fn known_model(&self, cfg: &AiConfig) -> Option<String> {
        cfg.named_model().or_else(|| {
            let d = self.defaults.lock().unwrap();
            d.get(&cfg.provider).map(|m| format!("{}/{m}", cfg.provider))
        })
    }

    /// `provider/model` the config translates with, asking the sidecar for the default.
    async fn model(&self, cfg: &AiConfig) -> Result<String, String> {
        if let Some(m) = self.known_model(cfg) {
            return Ok(m);
        }
        self.providers().await?;
        self.known_model(cfg).ok_or_else(|| {
            format!("unknown_model: {} has no default model; pick one in Settings", cfg.provider)
        })
    }

    pub fn state_of(&self, video_id: &str) -> AiTranslationState {
        let jobs = self.jobs.lock().unwrap();
        jobs.states
            .get(video_id)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| AiTranslationState::idle(video_id))
    }

    /// Forgets failures, so the next `merge` tries again (after a login or a config change).
    pub fn forget_failures(&self) {
        self.jobs.lock().unwrap().failed.clear();
    }

    /// Forgets everything about past songs (the local cache was cleared).
    pub fn forget_all(&self) {
        let mut jobs = self.jobs.lock().unwrap();
        jobs.failed.clear();
        jobs.states.clear();
    }

    fn remember_video(&self, video_id: &str) {
        self.jobs.lock().unwrap().last_video_id = Some(video_id.to_owned());
    }

    /// Re-runs `merge` on the open lyric after a language or AI-config change.
    pub fn refresh_current(&self, app: &App) {
        let vid = {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.failed.clear();
            jobs.states.clear();
            jobs.last_video_id.clone()
        };
        if let Some(id) = vid {
            let _ = app.emit("ai-translation", AiTranslationState::idle(&id));
            let _ = app.emit("lyrics-updated", &id);
        }
    }

    /// Keeps the lines of a `translate_progress` sidecar event and tells the UI they are here.
    pub fn on_stream_progress(&self, app: &App, data: serde_json::Value) {
        #[derive(Deserialize)]
        struct Update {
            index: usize,
            text: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        enum Progress {
            Updates(Vec<Update>),
            ResetFrom(usize),
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SidecarProgress {
            stream_id: String,
            #[serde(flatten)]
            progress: Progress,
        }
        let Ok(p) = serde_json::from_value::<SidecarProgress>(data) else { return };
        let mut jobs = self.jobs.lock().unwrap();
        let running = jobs.running.values_mut().find(|r| r.stream_id == p.stream_id);
        let Some(running) = running else { return };
        match p.progress {
            Progress::Updates(updates) => {
                for Update { index, text } in updates {
                    let Some(text) = text else {
                        running.arrived.insert(index, None);
                        continue;
                    };
                    let pairs = match &running.word_matching {
                        Some(matching) => {
                            if let Some(batch) = matching.collect(index, &text) {
                                self.match_while_translating(app, &p.stream_id, matching, batch);
                            }
                            matching.pairs(index, &text)
                        }
                        None => Vec::new(),
                    };
                    running.arrived.insert(index, Some(TranslatedLine { text, pairs }));
                }
                running.tell_videos(app, false);
            }
            Progress::ResetFrom(offset) => {
                running.arrived.retain(|index, _| *index < offset);
                if let Some(matching) = &running.word_matching {
                    matching.drop_collected_from(offset);
                }
                running.tell_videos(app, true);
            }
        }
    }

    fn match_while_translating(
        &self,
        app: &App,
        stream_id: &str,
        matching: &Arc<WordMatching>,
        batch: Batch,
    ) {
        let (ai, app, stream_id) = (self.clone(), app.clone(), stream_id.to_owned());
        let requesting = Arc::clone(matching);
        matching.track(crate::rt::spawn(async move {
            match requesting.request(batch).await {
                Ok(()) => ai.show_matched(&app, &stream_id),
                Err(error) => tracing::debug!(%error, "ai: a batch of words was not matched"),
            }
        }));
    }

    fn show_matched(&self, app: &App, stream_id: &str) {
        let mut jobs = self.jobs.lock().unwrap();
        let running = jobs.running.values_mut().find(|r| r.stream_id == stream_id);
        let Some(running) = running else { return };
        let Some(matching) = &running.word_matching else { return };
        for (&index, line) in &mut running.arrived {
            if let Some(line) = line.as_mut().filter(|line| line.pairs.is_empty()) {
                line.pairs = matching.pairs(index, &line.text);
            }
        }
        running.tell_videos(app, false);
    }

    fn lay_arrived(&self, key: &Key, lyrics: &mut Lyrics) {
        let jobs = self.jobs.lock().unwrap();
        let Some(running) = jobs.running.get(key) else { return };
        for (&index, arrived) in &running.arrived {
            if let Some(line) = lyrics.lines.get_mut(index) {
                lay(line, arrived.as_ref().map(|t| t.text.as_str()), running.prefer);
                pairs::time_translation(line, arrived.as_ref());
            }
        }
    }
}

/// The best cached translation for the config: the exact model; when the model is the
/// provider's unknown default, the newest by that provider; then, with `acceptOtherModels`, the
/// newest by any. Only rows the length of the lyric count.
pub fn pick<'a>(
    rows: &'a [store::Row],
    len: usize,
    model: Option<&str>,
    provider: &str,
    accept_other_models: bool,
) -> Option<&'a store::Row> {
    let fits = |r: &&store::Row| r.translation.lines.len() == len;
    let exact = match model {
        Some(m) => rows.iter().filter(fits).find(|r| r.model == m),
        None => {
            let prefix = format!("{provider}/");
            rows.iter().filter(fits).find(|r| r.model.starts_with(&prefix))
        }
    };
    exact.or_else(|| accept_other_models.then(|| rows.iter().find(fits)).flatten())
}

/// How a translation job was triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Automatic background job from `merge`: respects `already_in`, caches, and failure cooldown.
    Auto,
    /// Manual trigger on an untranslated or failed song: bypasses failure cooldown, still checks
    /// caches and `already_in`.
    Manual,
    /// Explicit force machine translate: bypasses `already_in`, local/shared caches, and failure
    /// cooldown; calls the configured AI model freshly and saves with origin `"forced"` so it
    /// overrides built-in provider translations.
    Force,
}

/// Lays `translation` over the lyric's lines. Returns how many lines were set.
pub fn apply(lines: &mut [LyricLine], translation: &Translation, prefer: bool) -> usize {
    if lines.len() != translation.lines.len() {
        return 0;
    }
    let mut set = 0;
    for (line, translated) in lines.iter_mut().zip(&translation.lines) {
        set += usize::from(lay(line, translated.as_ref().map(|t| t.text.as_str()), prefer));
    }
    set
}

/// Sets one line's translation where the model has one that isn't just the line again, and the line
/// has none from its provider or `prefer` says the AI's wins. When `prefer` is true, a line the
/// model left untranslated (`None`, blank, or identical to the original) also loses its provider
/// translation so stale provider lines aren't mixed in. Returns whether it was set.
fn lay(line: &mut LyricLine, translated: Option<&str>, prefer: bool) -> bool {
    let original = hash::norm(&line.text);
    let clean = translated.map(str::trim).filter(|t| !t.is_empty()).filter(|t| {
        !original.is_empty() && hash::norm(t).to_lowercase() != original.to_lowercase()
    });
    let untranslated = line.translation.as_deref().map_or(true, |p| p.trim().is_empty());
    if prefer || clean.is_some() && untranslated {
        line.translation = clean.map(str::to_owned);
        line.translation_words = None;
        return clean.is_some();
    }
    false
}

/// Whether the lyric has anything to translate: not instrumental, some line with text, and (when
/// the provider's translations win) some line the provider left untranslated.
fn wants_translation(lyrics: &Lyrics, prefer: bool) -> bool {
    !lyrics.instrumental
        && lyrics.lines.iter().any(|l| {
            !l.text.trim().is_empty()
                && (prefer || l.translation.as_deref().map_or(true, |t| t.trim().is_empty()))
        })
}

/// Drops built-in provider translations (such as Netease's Chinese `tlyric`) when they do not
/// match `target`, along with non-textual placeholders (`"//"`) and verbatim echoes of `line.text`.
pub fn strip_foreign_translations(lines: &mut [LyricLine], target: &str) {
    for line in lines.iter_mut() {
        let drop = match line.translation.as_deref().map(str::trim) {
            None | Some("") => true,
            Some(t) => {
                !lang::has_letters(t)
                    || hash::norm(t).to_lowercase() == hash::norm(&line.text).to_lowercase()
            }
        };
        if drop {
            line.translation = None;
        }
    }
    let kept: Vec<&str> = lines.iter().filter_map(|l| l.translation.as_deref()).collect();
    if kept.is_empty() {
        return;
    }
    if !lang::matches_target(target, kept) {
        for line in lines.iter_mut() {
            line.translation = None;
        }
        return;
    }
    for line in lines.iter_mut() {
        if line.translation.as_deref().is_some_and(|t| !lang::line_compatible(target, t)) {
            line.translation = None;
        }
    }
}

/// Whether a cached row should be preferred over a provider's built-in translation.
fn prefer_row(cfg: &AiConfig, row: &store::Row) -> bool {
    cfg.prefer_over_provider || row.origin == "forced"
}

/// Whether an AI translation's non-empty lines actually match `target` (rejects model drift such
/// as Simplified Chinese returned for `ko`). Empty / all-null results pass (e.g. all-vocable).
pub fn valid_ai_translation(target: &str, translation: &Translation) -> bool {
    let kept: Vec<&str> = translation
        .lines
        .iter()
        .flatten()
        .map(|line| line.text.trim())
        .filter(|t| !t.is_empty() && lang::has_letters(t))
        .collect();
    kept.is_empty() || lang::matches_target(target, kept)
}

/// The contract's merge hook (see `mod.rs` `Hook`): strips provider translations in the wrong
/// language, lays a cached translation over the lyrics, and starts a background translation when
/// there is none and `auto` is on. Sync and cheap: one settings read and one indexed query.
pub fn merge(state: &AppState, req: &LyricsRequest, lyrics: &mut Lyrics) {
    merge_with(state, req, lyrics, true);
}

/// [`merge`]; `schedule: false` only filters foreign translations and lays a cached translation
/// over (the source picker's preview).
pub fn merge_with(state: &AppState, req: &LyricsRequest, lyrics: &mut Lyrics, schedule: bool) {
    let cfg = AiConfig::load(&state.db);
    let target = cfg.resolve_lang(&state.db);
    strip_foreign_translations(&mut lyrics.lines, &target);

    let Some(ai) = super::get() else { return };
    if schedule {
        ai.remember_video(&req.video_id);
    }
    if !cfg.enabled || !wants_translation(lyrics, true) {
        return;
    }
    let (normed, hash) = hash::lyrics_hash(lyrics.lines.iter().map(|l| l.text.as_str()));
    let key = key(&hash, &target, &cfg);
    let running = schedule && ai.jobs.lock().unwrap().follow(&state.app, &key, &req.video_id);
    let rows: Vec<store::Row> = state
        .db
        .with_raw_conn(|c| store::rows(c, &hash, &target))
        .into_iter()
        .filter(|r| valid_ai_translation(&target, &r.translation))
        .collect();
    let model = ai.known_model(&cfg);
    let accept_other = cfg.shared_read && cfg.accept_other_models;
    let hit = pick(&rows, normed.len(), model.as_deref(), &cfg.provider, accept_other);
    if let Some(row) = hit {
        let prefer = prefer_row(&cfg, row);
        if wants_translation(lyrics, prefer) {
            apply(&mut lyrics.lines, &row.translation, prefer);
            if cfg.sync_translations {
                pairs::time_translations(&mut lyrics.lines, &row.translation);
            }
            if schedule {
                let origin = if row.origin == "shared" { Origin::Shared } else { Origin::Local };
                let cached = Landed { model: row.model.clone(), origin }.state(&req.video_id);
                ai.jobs.lock().unwrap().settle(&state.app, &key, cached);
            }
            return;
        }
    }
    if running || !schedule {
        return;
    }
    let wanted = wants_translation(lyrics, cfg.prefer_over_provider);
    if !wanted || !cfg.auto {
        let same = wanted && lang::already_in(&target, &normed);
        let phase = if same { Phase::SameLanguage } else { Phase::Idle };
        let st = AiTranslationState::new(&req.video_id, phase);
        ai.jobs.lock().unwrap().settle(&state.app, &key, st);
        return;
    }
    let job = Job {
        video_id: req.video_id.clone(),
        title: req.title.clone(),
        artists: req.artists.clone(),
        lines: normed,
        hash,
        lang: target,
        cfg,
    };
    start(&ai, &state.app, &state.db, job, Mode::Auto);
}

pub fn lay_arrived(state: &AppState, lyrics: &mut Lyrics) {
    let Some(ai) = super::get() else { return };
    if ai.jobs.lock().unwrap().running.is_empty() {
        return;
    }
    let cfg = AiConfig::load(&state.db);
    if !cfg.enabled {
        return;
    }
    let (_, hash) = hash::lyrics_hash(lyrics.lines.iter().map(|l| l.text.as_str()));
    ai.lay_arrived(&key(&hash, &cfg.resolve_lang(&state.db), &cfg), lyrics);
}

/// One lyric to translate.
pub struct Job {
    pub video_id: String,
    pub title: String,
    pub artists: String,
    /// The lyric's lines, `hash::norm`ed.
    pub lines: Vec<String>,
    pub hash: String,
    pub lang: String,
    pub cfg: AiConfig,
}

impl Job {
    /// Everything a job needs from the lyrics; `None` when there is nothing to translate.
    pub fn of(req: &LyricsRequest, lyrics: &Lyrics, cfg: AiConfig, lang: String) -> Option<Self> {
        if !wants_translation(lyrics, true) {
            return None;
        }
        let (lines, hash) = hash::lyrics_hash(lyrics.lines.iter().map(|l| l.text.as_str()));
        Some(Self {
            video_id: req.video_id.clone(),
            title: req.title.clone(),
            artists: req.artists.clone(),
            lines,
            hash,
            lang,
            cfg,
        })
    }

    fn key(&self) -> Key {
        key(&self.hash, &self.lang, &self.cfg)
    }
}

/// Starts `job` in the background unless the same translation is already running or (in
/// [`Mode::Auto`]) failed in the last [`RETRY_AFTER`]. Lyrics already in the target language end
/// here unless `mode` is [`Mode::Force`].
pub fn start(ai: &Ai, app: &App, db: &Arc<Db>, job: Job, mode: Mode) {
    if mode != Mode::Force && lang::already_in(&job.lang, &job.lines) {
        let same = AiTranslationState::new(&job.video_id, Phase::SameLanguage);
        ai.jobs.lock().unwrap().announce(app, same);
        return;
    }
    let key = job.key();
    let stream_id = {
        let mut jobs = ai.jobs.lock().unwrap();
        if jobs.follow(app, &key, &job.video_id) {
            return;
        }
        if let (Mode::Auto, Some(st)) = (mode, jobs.failure(&key, &job.video_id)) {
            jobs.announce(app, st);
            return;
        }
        jobs.failed.remove(&key);
        let stream_id = format!("{:016x}", rand::random::<u64>());
        jobs.running.insert(
            key.clone(),
            RunningJob {
                videos: Vec::new(),
                stream_id: stream_id.clone(),
                model: None,
                prefer: job.cfg.prefer_over_provider || mode == Mode::Force,
                arrived: HashMap::new(),
                word_matching: None,
            },
        );
        jobs.follow(app, &key, &job.video_id);
        stream_id
    };
    let (ai, app, db) = (ai.clone(), app.clone(), Arc::clone(db));
    crate::rt::spawn(async move {
        let word_matching =
            job.cfg.active_word_matcher().cloned().map(|matcher| {
                Arc::new(WordMatching::new(ai.sidecar.clone(), matcher, &job.lines))
            });
        if let Some(running) = ai.jobs.lock().unwrap().running.get_mut(&key) {
            running.word_matching = word_matching.clone();
        }
        let result = run(&ai, &app, &db, job, mode, &stream_id, word_matching.as_deref()).await;
        ai.jobs.lock().unwrap().finish(&app, key, result);
    });
}

/// The translation is in the local cache.
struct Landed {
    model: String,
    origin: Origin,
}

impl Landed {
    fn state(&self, video_id: &str) -> AiTranslationState {
        let phase = match self.origin {
            Origin::Fresh => Phase::Done,
            Origin::Local | Origin::Shared => Phase::Cached,
        };
        AiTranslationState {
            model: Some(self.model.clone()),
            origin: Some(self.origin),
            ..AiTranslationState::new(video_id, phase)
        }
    }
}

async fn run(
    ai: &Ai,
    app: &App,
    db: &Db,
    job: Job,
    mode: Mode,
    stream_id: &str,
    word_matching: Option<&WordMatching>,
) -> Result<Landed, String> {
    let cfg = &job.cfg;
    let base = cfg.shared_base();
    let known = ai.known_model(cfg);
    // A manual run, or one started before the default model was known, may find it made already.
    let made = |model: &str| {
        let rows = db.with_raw_conn(|c| store::rows(c, &job.hash, &job.lang));
        rows.iter().any(|r| {
            r.model == model
                && r.translation.lines.len() == job.lines.len()
                && valid_ai_translation(&job.lang, &r.translation)
        })
    };
    if mode != Mode::Force {
        if let Some(model) = known.as_deref().filter(|m| made(m)) {
            return Ok(Landed { model: model.to_owned(), origin: Origin::Local });
        }
        if let (true, Some(base)) = (cfg.shared_read, base.as_deref()) {
            match shared::fetch(base, &job.hash, &job.lang).await {
                Ok(list) => {
                    let rows: Vec<store::Row> = list
                        .into_iter()
                        .filter(|t| {
                            config::is_key_part(&t.model)
                                && valid_ai_translation(&job.lang, &t.translation)
                        })
                        .map(|t| store::Row {
                            model: t.model,
                            translation: t.translation,
                            origin: "shared".into(),
                            created_at: t.created_at,
                        })
                        .collect();
                    let hit = pick(
                        &rows,
                        job.lines.len(),
                        known.as_deref(),
                        &cfg.provider,
                        cfg.accept_other_models,
                    );
                    if let Some(row) = hit {
                        let translation = row.translation.clone();
                        save(db, &job, &row.model, &translation, "shared")?;
                        if let Some(matching) = word_matching.filter(|_| !translation.is_paired()) {
                            {
                                let mut jobs = ai.jobs.lock().unwrap();
                                jobs.translating(app, &job.key(), &row.model);
                                jobs.show_saved(app, &job.key());
                            }
                            pair_words(db, &job, &row.model, translation, "shared", matching).await;
                        }
                        return Ok(Landed { model: row.model.clone(), origin: Origin::Shared });
                    }
                }
                Err(e) => tracing::debug!(error = %e, "ai: shared cache lookup failed"),
            }
        }
    }

    let model = ai.model(cfg).await?;
    if mode != Mode::Force && known.is_none() && made(&model) {
        return Ok(Landed { model, origin: Origin::Local });
    }
    ai.jobs.lock().unwrap().translating(app, &job.key(), &model);
    let model_id = model.strip_prefix(&format!("{}/", cfg.provider)).unwrap_or(&model);
    let translation = translate(&ai.sidecar, &job, model_id, stream_id).await?;
    if !valid_ai_translation(&job.lang, &translation) {
        return Err(format!(
            "bad_output: model replied in the wrong language (expected {})",
            job.lang
        ));
    }
    let origin = if mode == Mode::Force { "forced" } else { "fresh" };
    save(db, &job, &model, &translation, origin)?;
    let translation = match word_matching {
        Some(matching) => pair_words(db, &job, &model, translation, origin, matching).await,
        None => translation,
    };

    if let (true, Some(base)) = (cfg.shared_write, base) {
        if config::is_key_part(&job.lang) && config::is_key_part(&model) {
            let token = cfg.shared_token.clone();
            let (hash, lang, source) = (job.hash, job.lang, job.lines);
            let model = model.clone();
            let translation = translation.without_places();
            crate::rt::spawn(async move {
                match shared::publish(&base, &token, &hash, &lang, &model, &source, &translation)
                    .await
                {
                    Ok(stored) => tracing::debug!(stored, "ai: offered to the shared cache"),
                    Err(e) => tracing::debug!(error = %e, "ai: shared cache post failed"),
                }
            });
        }
    }
    Ok(Landed { model, origin: Origin::Fresh })
}

async fn pair_words(
    db: &Db,
    job: &Job,
    model: &str,
    mut translation: Translation,
    origin: &str,
    matching: &WordMatching,
) -> Translation {
    let outcome = matching.finish(&mut translation).await;
    if let Err(error) = save(db, job, model, &translation, origin) {
        tracing::warn!(%error, "ai: the matched words were not saved");
    }
    match outcome {
        Ok(()) => translation,
        Err(error) => {
            tracing::warn!(%error, "ai: matching the words failed");
            translation.without_pairs()
        }
    }
}

fn save(
    db: &Db,
    job: &Job,
    model: &str,
    translation: &Translation,
    origin: &str,
) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    db.with_raw_conn(|c| store::put(c, &job.hash, &job.lang, model, translation, origin, now))
        .map_err(|e| format!("saving the translation: {e}"))
}

#[derive(Deserialize)]
struct TranslateResult {
    #[serde(flatten)]
    translation: Translation,
    #[serde(default)]
    usage: Option<serde_json::Value>,
}

/// The whole lyric through the sidecar's `translate`, in pieces when it is long.
async fn translate(
    sidecar: &Sidecar,
    job: &Job,
    model_id: &str,
    stream_id: &str,
) -> Result<Translation, String> {
    let mut out = Translation::default();
    let mut offset = 0usize;
    for chunk in chunks(&job.lines) {
        let params = json!({
            "provider": job.cfg.provider,
            "model": model_id,
            "targetCode": job.lang,
            "targetName": lang::english_name(&job.lang),
            "title": job.title,
            "artist": job.artists,
            "lines": chunk,
            "reasoningEffort": job.cfg.reasoning_effort,
            "streamId": stream_id,
            "offset": offset,
        });
        let v = sidecar.call("translate", params).await.map_err(|e: RpcError| e.to_string())?;
        let r: TranslateResult =
            serde_json::from_value(v).map_err(|e| format!("bad_output: {e}"))?;
        let lines = r.translation.lines;
        if lines.len() != chunk.len() {
            return Err(format!("bad_output: {} lines for {}", lines.len(), chunk.len()));
        }
        if let Some(usage) = r.usage {
            tracing::debug!(%usage, "ai: translate usage");
        }
        out.lines.extend(lines);
        offset += chunk.len();
    }
    Ok(out)
}

/// The lyric as one piece, or [`CHUNK`]-line pieces past [`CHUNK_OVER`] lines.
fn chunks(lines: &[String]) -> Vec<&[String]> {
    if lines.len() <= CHUNK_OVER {
        return vec![lines];
    }
    lines.chunks(CHUNK).collect()
}

#[cfg(test)]
mod tests {
    use super::super::pairs::plain;
    use super::*;

    fn row(model: &str, n: usize) -> store::Row {
        store::Row {
            model: model.into(),
            translation: plain(&vec![Some("x"); n]),
            origin: "fresh".into(),
            created_at: 0,
        }
    }

    #[test]
    fn pick_prefers_the_exact_model() {
        let rows = vec![
            row("anthropic/claude", 2),
            row("openai-codex/gpt-mini", 2),
            row("openai-codex/gpt", 2),
        ];
        let exact = pick(&rows, 2, Some("openai-codex/gpt"), "openai-codex", true).unwrap();
        assert_eq!(exact.model, "openai-codex/gpt");
        // Model unknown (provider default not learnt yet): the provider's newest.
        let by_provider = pick(&rows, 2, None, "openai-codex", false).unwrap();
        assert_eq!(by_provider.model, "openai-codex/gpt-mini");
        // Not there: any model, only when accepted.
        let other = pick(&rows, 2, Some("google/gemini"), "google", true).unwrap();
        assert_eq!(other.model, "anthropic/claude");
        assert!(pick(&rows, 2, Some("google/gemini"), "google", false).is_none());
        // A row of the wrong length never applies.
        assert!(pick(&rows, 3, Some("openai-codex/gpt"), "openai-codex", true).is_none());
    }

    fn line(text: &str, translation: Option<&str>) -> LyricLine {
        LyricLine {
            text: text.into(),
            translation: translation.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn apply_follows_the_merge_rules() {
        let base = vec![
            line("I love you", None),
            line("Hello", Some("안녕 (Netease)")),
            line("사랑해", None),
            line("", None),
            line("Oh", None),
        ];
        let t = plain(&[
            Some("사랑해"),
            Some("안녕"),
            Some(" 사랑해 "), // the line itself: skipped
            Some("x"),        // empty source line: skipped
            Some("OH"),       // same, case-insensitive: skipped
        ]);
        let mut prefer = base.clone();
        assert_eq!(apply(&mut prefer, &t, true), 2);
        assert_eq!(prefer[0].translation.as_deref(), Some("사랑해"));
        assert_eq!(prefer[1].translation.as_deref(), Some("안녕"));
        assert_eq!(prefer[2].translation, None);
        assert_eq!(prefer[3].translation, None);
        assert_eq!(prefer[4].translation, None);

        let mut keep = base.clone();
        assert_eq!(apply(&mut keep, &t, false), 1);
        assert_eq!(keep[1].translation.as_deref(), Some("안녕 (Netease)"));

        // A translation of another length is never laid over.
        let mut short = base.clone();
        assert_eq!(apply(&mut short, &plain(&[Some("사랑해"), Some("안녕")]), true), 0);
        assert_eq!(short, base);
    }

    #[test]
    fn wants_translation_skips_what_needs_none() {
        let mut l = Lyrics { lines: vec![line("Hello", Some("안녕"))], ..Default::default() };
        assert!(wants_translation(&l, true));
        assert!(!wants_translation(&l, false), "the provider translated every line");
        l.lines.push(line("  ", None));
        assert!(!wants_translation(&l, false));
        l.lines.push(line("World", None));
        assert!(wants_translation(&l, false));
        l.instrumental = true;
        assert!(!wants_translation(&l, true));
        assert!(!wants_translation(&Lyrics::default(), true));
    }

    #[test]
    fn long_lyrics_are_chunked() {
        let short: Vec<String> = (0..150).map(|i| i.to_string()).collect();
        assert_eq!(chunks(&short).len(), 1);
        let long: Vec<String> = (0..251).map(|i| i.to_string()).collect();
        let c = chunks(&long);
        assert_eq!(c.iter().map(|c| c.len()).collect::<Vec<_>>(), [100, 100, 51]);
        assert_eq!(c.concat(), long);
    }

    #[test]
    fn state_serializes_per_contract() {
        let st = AiTranslationState {
            model: Some("p/m".into()),
            origin: Some(Origin::Shared),
            ..AiTranslationState::new("vid", Phase::SameLanguage)
        };
        assert_eq!(
            serde_json::to_value(&st).unwrap(),
            json!({"videoId":"vid","state":"same_language","model":"p/m","error":null,"origin":"shared"})
        );
        let p: AiProvider = serde_json::from_value(json!({
            "id":"openai-codex","name":"ChatGPT","apiKey":false,"oauth":true,"oauthLabel":"ChatGPT Plus/Pro",
            "subscription":true,"configured":false,"source":null,"defaultModel":"gpt-5.1-codex-mini"
        }))
        .unwrap();
        assert_eq!(p.default_model.as_deref(), Some("gpt-5.1-codex-mini"));
        assert!(p.oauth && !p.api_key);
    }

    #[test]
    fn disregards_provider_translations_that_do_not_match_target() {
        let netease = vec![
            line("君の名前を呼んだ", Some("呼唤你的名字")),
            line("Oh yeah", Some("Oh yeah")), // verbatim echo
            line("", Some("//")),             // Netease placeholder
            line("夜空に咲く花火", Some("夜空中盛开的烟花")),
        ];

        let mut for_ko = netease.clone();
        strip_foreign_translations(&mut for_ko, "ko");
        assert!(for_ko.iter().all(|l| l.translation.is_none()));

        let mut for_en = netease.clone();
        strip_foreign_translations(&mut for_en, "en");
        assert!(for_en.iter().all(|l| l.translation.is_none()));

        let mut for_zh = netease;
        strip_foreign_translations(&mut for_zh, "zh-Hans");
        assert_eq!(for_zh[0].translation.as_deref(), Some("呼唤你的名字"));
        assert_eq!(for_zh[1].translation, None);
        assert_eq!(for_zh[2].translation, None);
        assert_eq!(for_zh[3].translation.as_deref(), Some("夜空中盛开的烟花"));

        // Matching English track with one stray Chinese credit line drops only the credit line.
        let mut mixed_credit = vec![
            line("♪", Some("作词 : 周杰伦")),
            line("너를 사랑해", Some("I love you through the night")),
            line("다시 돌아와", Some("Come back to my heart")),
        ];
        strip_foreign_translations(&mut mixed_credit, "en");
        assert_eq!(mixed_credit[0].translation, None);
        assert_eq!(mixed_credit[1].translation.as_deref(), Some("I love you through the night"));
        assert_eq!(mixed_credit[2].translation.as_deref(), Some("Come back to my heart"));
    }

    #[test]
    fn forced_rows_override_provider_and_clear_stale_lines() {
        let mut cfg = AiConfig::default();
        cfg.prefer_over_provider = false;
        let fresh = row("openai-codex/gpt", 2);
        let forced = store::Row { origin: "forced".into(), ..row("openai-codex/gpt", 2) };
        assert!(!prefer_row(&cfg, &fresh));
        assert!(prefer_row(&cfg, &forced));

        // When prefer is true (including forced rows), AI returning None clears stale provider text.
        let mut lines =
            vec![line("Hello", Some("Provider 1")), line("Oh yeah", Some("Stale provider line"))];
        let ai_out = plain(&[Some("안녕"), None]);
        assert_eq!(apply(&mut lines, &ai_out, true), 1);
        assert_eq!(lines[0].translation.as_deref(), Some("안녕"));
        assert_eq!(lines[1].translation, None);

        // When prefer is false, provider lines remain untouched.
        let mut keep = vec![line("Hello", Some("Provider 1")), line("Oh yeah", Some("Provider 2"))];
        assert_eq!(apply(&mut keep, &ai_out, false), 0);
        assert_eq!(keep[0].translation.as_deref(), Some("Provider 1"));
        assert_eq!(keep[1].translation.as_deref(), Some("Provider 2"));
    }

    #[test]
    fn rejects_wrong_language_ai_translations() {
        let chinese_drift = plain(&[Some("只记得你一人"), Some("云影流向远方")]);
        assert!(!valid_ai_translation("ko", &chinese_drift));
        assert!(!valid_ai_translation("en", &chinese_drift));
        assert!(valid_ai_translation("zh-Hans", &chinese_drift));

        let korean = plain(&[Some("너만을 기억해"), None, Some("구름 그림자가 흘러가")]);
        assert!(valid_ai_translation("ko", &korean));
        assert!(valid_ai_translation("ko", &plain(&[None, None])));
    }

    #[derive(Clone, Default)]
    struct Heard(Arc<Mutex<Vec<(String, String)>>>);

    impl crate::host::Frontend for Heard {
        fn emit_json(&self, event: &str, json: String) {
            let payload: serde_json::Value = serde_json::from_str(&json).unwrap();
            let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
            let heard = match event {
                "ai-translation" => (text(&payload["videoId"]), text(&payload["state"])),
                "ai-translation-stream" => {
                    let what = if payload["reset"] == true { "reset" } else { "lines" };
                    (text(&payload["videoId"]), what.to_owned())
                }
                _ => (text(&payload), event.to_owned()),
            };
            self.0.lock().unwrap().push(heard);
        }
    }

    impl Heard {
        fn by(&self, video_id: &str) -> Vec<String> {
            let heard = self.0.lock().unwrap();
            heard.iter().filter(|(id, _)| id == video_id).map(|(_, what)| what.clone()).collect()
        }
    }

    fn engine() -> (App, Ai, Heard) {
        let heard = Heard::default();
        let sidecar = Sidecar::new("".into(), None, Arc::new(|_: &str, _| {}));
        (App::new(heard.clone()), Ai::new(sidecar), heard)
    }

    fn key_of(hash: &str) -> Key {
        (hash.to_owned(), "ko".to_owned(), "p/m".to_owned())
    }

    fn running(prefer: bool) -> RunningJob {
        RunningJob {
            videos: Vec::new(),
            stream_id: "s".into(),
            model: None,
            prefer,
            arrived: HashMap::new(),
            word_matching: None,
        }
    }

    #[cfg(unix)]
    struct StreamedSong {
        app: App,
        ai: Ai,
        matching: Arc<WordMatching>,
        source: Vec<String>,
        dir: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Drop for StreamedSong {
        fn drop(&mut self) {
            crate::rt::block_on(self.ai.sidecar.stop());
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    #[cfg(unix)]
    fn numbered_lines(count: usize) -> (Vec<String>, Vec<(usize, String)>) {
        let source = (0..count).map(|i| format!("first{i} second{i}")).collect();
        (source, (0..count).map(|i| (i, format!("둘{i} 하나{i}"))).collect())
    }

    #[cfg(unix)]
    impl StreamedSong {
        fn new(name: &str, source: Vec<String>) -> Self {
            let id = std::process::id();
            let dir = std::env::temp_dir().join(format!("limusic-streamed-song-{name}-{id}"));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("fake.sh");
            std::fs::write(
                &script,
                r#"cd "$(dirname "$0")"
refuse() { printf '{"id":%s,"ok":false,"error":{"code":"rate_limited","message":"429"}}\n' "$id"; }
answer() {
  matches=$(printf '%s' "$line" | grep -o '"original"' | sed 's/.*/[1,0]/' | paste -sd, -)
  printf '%s\n' "$line" | grep -o '"original"' | wc -l | tr -d ' ' >> requests
  printf '{"id":%s,"ok":true,"result":{"matches":[%s],"usage":{}}}\n' "$id" "$matches"
}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -E 's/.*"id":([0-9]+).*/\1/')
  case "$line" in
    *'"hello"'*) printf '{"id":%s,"ok":true,"result":{"version":"0.0.0","piAi":"x"}}\n' "$id" ;;
    *broken*) refuse ;;
    *flaky*) if [ -e refused ]; then answer; else touch refused; refuse; fi ;;
    *) answer ;;
  esac
done
"#,
            )
            .unwrap();
            let args = vec![script.into_os_string()];
            let launch = super::super::sidecar::Launch { program: "sh".into(), args };
            let events = Arc::new(|_: &str, _: serde_json::Value| {});
            let sidecar = Sidecar::new(dir.join("data"), Some(launch), events);
            let matcher = config::WordMatcher { provider: "p".into(), model: None };
            let matching = Arc::new(WordMatching::new(sidecar.clone(), matcher, &source));
            let ai = Ai::new(sidecar);
            let job = RunningJob { word_matching: Some(matching.clone()), ..running(true) };
            ai.jobs.lock().unwrap().running.insert(key_of("h"), job);
            Self { app: App::new(Heard::default()), ai, matching, source, dir }
        }

        fn reset_from(&self, offset: usize) {
            let reset = json!({ "streamId": "s", "resetFrom": offset });
            self.ai.on_stream_progress(&self.app, reset);
        }

        fn stream(&self, translated: &[(usize, String)]) {
            for (index, text) in translated {
                let updates = json!([{ "index": index, "text": text }]);
                self.ai
                    .on_stream_progress(&self.app, json!({ "streamId": "s", "updates": updates }));
            }
        }

        fn lit(&self) -> Vec<usize> {
            let lines = self.source.iter().map(|text| {
                let (first, second) = text.split_once(' ').unwrap();
                let word = |text: &str, start_ms| crate::lyrics::LyricWord {
                    text: text.into(),
                    start_ms,
                    end_ms: start_ms + 100,
                    bg: false,
                };
                let words = vec![word(first, 0), word(second, 100)];
                LyricLine { words: Some(words), ..line(text, None) }
            });
            let mut lyrics = Lyrics { lines: lines.collect(), ..Default::default() };
            self.ai.lay_arrived(&key_of("h"), &mut lyrics);
            let lit = lyrics.lines.iter().enumerate();
            lit.filter(|(_, l)| l.translation_words.is_some()).map(|(index, _)| index).collect()
        }

        fn wait_until_lit(&self, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.lit().len() < count {
                assert!(Instant::now() < deadline, "only {:?} lit", self.lit());
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn finish(&self, translated: &[(usize, String)]) -> (Result<(), String>, Vec<usize>) {
            let lines: Vec<Option<&str>> =
                translated.iter().map(|(_, text)| Some(text.as_str())).collect();
            let mut translation = plain(&lines);
            let outcome = crate::rt::block_on(self.matching.finish(&mut translation));
            let paired = translation.lines.iter().flatten().enumerate();
            (outcome, paired.filter(|(_, l)| !l.pairs.is_empty()).map(|(at, _)| at).collect())
        }

        fn requested(&self) -> Vec<usize> {
            let requests = std::fs::read_to_string(self.dir.join("requests")).unwrap();
            let mut requests: Vec<usize> =
                requests.lines().map(|count| count.parse().unwrap()).collect();
            requests.sort();
            requests
        }
    }

    #[cfg(unix)]
    #[test]
    fn words_light_ten_lines_at_a_time_and_a_retry_asks_only_for_what_changed() {
        let (mut source, mut translated) = numbered_lines(22);
        source.push(source[0].clone());
        translated.push((22, translated[0].1.clone()));
        let song = StreamedSong::new("retry", source);

        song.stream(&translated[..9]);
        assert!(song.lit().is_empty());
        song.stream(&translated[9..12]);
        song.wait_until_lit(10);
        assert_eq!(song.lit(), (0..10).collect::<Vec<_>>());

        song.reset_from(0);
        assert!(song.lit().is_empty());
        translated[3].1 = "바뀐 번역".into();
        song.stream(&translated[..5]);
        assert_eq!(song.lit(), [0, 1, 2, 4], "kept lines light at once, the new one waits");
        song.stream(&translated[5..]);
        song.wait_until_lit(20);
        assert!(song.lit().contains(&22), "a repeated line is not asked for again");

        let (outcome, paired) = song.finish(&translated);
        assert_eq!(outcome, Ok(()));
        assert_eq!(paired, (0..23).collect::<Vec<_>>());
        assert_eq!(song.requested(), [3, 10, 10]);
    }

    #[cfg(unix)]
    #[test]
    fn a_retry_of_a_later_part_keeps_the_lines_waiting_from_an_earlier_one() {
        let (source, translated) = numbered_lines(10);
        let song = StreamedSong::new("parts", source);
        song.stream(&translated[..9]);
        song.reset_from(5);
        song.stream(&translated[5..]);
        song.wait_until_lit(10);
        assert_eq!(song.requested(), [10]);
    }

    #[cfg(unix)]
    #[test]
    fn a_batch_refused_while_streaming_is_asked_for_again_at_the_end() {
        let (source, mut translated) = numbered_lines(11);
        translated[4].1 = "flaky 번역".into();
        let song = StreamedSong::new("refused", source);
        song.stream(&translated);
        let (outcome, paired) = song.finish(&translated);
        assert_eq!(outcome, Ok(()));
        assert_eq!(paired, (0..11).collect::<Vec<_>>());
        assert_eq!(song.requested(), [1, 10]);
    }

    #[cfg(unix)]
    #[test]
    fn one_refused_batch_costs_its_own_lines_only_and_is_not_offered_to_others() {
        let (source, mut translated) = numbered_lines(25);
        translated[12].1 = "broken 번역".into();
        let song = StreamedSong::new("partial", source);
        let (outcome, paired) = song.finish(&translated);
        assert_eq!(outcome, Err("rate_limited: 429".into()));
        assert_eq!(paired, (0..10).chain(20..25).collect::<Vec<_>>());

        let db = Db::open(&song.dir.join("test.sqlite")).unwrap();
        db.with_raw_conn(store::create).unwrap();
        let job = Job {
            video_id: "song".into(),
            title: String::new(),
            artists: String::new(),
            lines: song.source.clone(),
            hash: "h".into(),
            lang: "ko".into(),
            cfg: AiConfig::default(),
        };
        let lines: Vec<Option<&str>> = translated.iter().map(|(_, t)| Some(t.as_str())).collect();
        let matching = &song.matching;
        let offered = pair_words(&db, &job, "p/m", plain(&lines), "fresh", matching);
        assert!(!crate::rt::block_on(offered).is_paired());
        let stored = db.with_raw_conn(|c| store::rows(c, "h", "ko"));
        assert!(stored[0].translation.is_paired());
    }

    #[test]
    fn a_refetched_lyric_keeps_the_lines_that_already_streamed_in() {
        let (app, ai, _) = engine();
        let begin = |prefer| {
            ai.jobs.lock().unwrap().running.insert(key_of("h"), running(prefer));
        };
        let laid = |hash: &str| {
            let lines =
                vec![line("Hello", None), line("Oh yeah", Some("제공자")), line("World", None)];
            let mut fetched = Lyrics { lines, ..Default::default() };
            ai.lay_arrived(&key_of(hash), &mut fetched);
            fetched.lines.into_iter().map(|l| l.translation.unwrap_or_default()).collect::<Vec<_>>()
        };
        let arrives = |id: &str, index: usize, text: Option<&str>| {
            let updates = json!([{ "index": index, "text": text }]);
            ai.on_stream_progress(&app, json!({ "streamId": id, "updates": updates }));
        };

        begin(false);
        arrives("s", 0, Some("안녕"));
        arrives("s", 1, None);
        arrives("s", 9, Some("범위 밖"));
        arrives("another stream", 2, Some("남의 것"));
        assert_eq!(laid("h"), ["안녕", "제공자", ""]);
        assert_eq!(laid("another lyric"), ["", "제공자", ""]);

        arrives("s", 2, Some("세상"));
        assert_eq!(laid("h"), ["안녕", "제공자", "세상"]);
        ai.on_stream_progress(&app, json!({ "streamId": "s", "resetFrom": 1 }));
        assert_eq!(laid("h"), ["안녕", "제공자", ""]);

        begin(true);
        arrives("s", 1, None);
        assert_eq!(laid("h"), ["", "", ""]);
    }

    #[test]
    fn every_video_of_a_lyric_hears_its_translation_to_the_end() {
        let landed = Landed { model: "p/m".into(), origin: Origin::Fresh };
        let ends =
            [(Ok(landed), ["done", "lyrics-updated"]), (Err("offline".into()), ["error", "reset"])];
        for (result, end) in ends {
            let (app, ai, heard) = engine();
            let jobs = || ai.jobs.lock().unwrap();
            jobs().running.insert(key_of("h"), running(false));
            assert!(jobs().follow(&app, &key_of("h"), "song"));
            jobs().translating(&app, &key_of("h"), "p/m");
            assert!(jobs().follow(&app, &key_of("h"), "video"));
            let updates = json!([{ "index": 0, "text": "안녕" }]);
            ai.on_stream_progress(&app, json!({ "streamId": "s", "updates": updates }));
            jobs().finish(&app, key_of("h"), result);

            assert_eq!(heard.by("song"), [&["queued", "translating", "lines"][..], &end].concat());
            assert_eq!(heard.by("video"), [&["translating", "lines"][..], &end].concat());
            assert!(!jobs().follow(&app, &key_of("h"), "song"));
        }
    }

    #[test]
    fn a_video_that_moved_on_from_a_translation_hears_no_more_of_it() {
        let (app, ai, heard) = engine();
        let mut jobs = ai.jobs.lock().unwrap();
        jobs.running.insert(key_of("old lyric"), running(false));
        jobs.running.insert(key_of("new lyric"), running(false));
        assert!(jobs.follow(&app, &key_of("old lyric"), "song"));
        assert!(jobs.follow(&app, &key_of("new lyric"), "song"));
        jobs.finish(&app, key_of("old lyric"), Err("offline".into()));
        assert_eq!(heard.by("song"), ["queued", "queued"]);
    }

    #[test]
    fn a_failure_belongs_to_the_lyric_that_failed() {
        let (app, ai, heard) = engine();
        let cached = || Landed { model: "p/m".into(), origin: Origin::Local }.state("song");
        let idle = || AiTranslationState::idle("song");
        let mut jobs = ai.jobs.lock().unwrap();
        jobs.running.insert(key_of("h"), running(true));
        jobs.settle(&app, &key_of("h"), cached());
        jobs.finish(&app, key_of("h"), Err("offline".into()));
        jobs.settle(&app, &key_of("h"), cached());
        jobs.settle(&app, &key_of("translated lyric"), cached());
        jobs.settle(&app, &key_of("h"), idle());
        jobs.settle(&app, &key_of("untranslated lyric"), idle());
        assert_eq!(heard.by("song"), ["queued", "error", "error", "cached", "error", "idle"]);
    }
}
