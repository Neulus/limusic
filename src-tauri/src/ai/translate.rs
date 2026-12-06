//! Fork: AI lyric translations. `merge` lays a cached translation over the lyrics `get_lyrics`
//! returns and, when there is none, starts a background job: shared cache, else the sidecar's
//! model, then the local cache, the shared cache, and `lyrics-updated` so the views ask again.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use super::config::{self, AiConfig};
use super::sidecar::{RpcError, Sidecar};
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
}

/// One streamed translation line update (`ai-translation-stream`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTranslationStreamLine {
    pub index: usize,
    pub text: Option<String>,
}

/// Live partial translation update emitted to the UI while a model streams lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTranslationStreamEvent {
    pub video_id: String,
    pub prefer: bool,
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub updates: Vec<AiTranslationStreamLine>,
}

/// (lyrics hash, lang, provider/model as configured) — one translation in the making.
type Key = (String, String, String);

struct StreamMeta {
    video_id: String,
    prefer: bool,
}

#[derive(Default)]
struct Jobs {
    running: HashSet<Key>,
    failed: HashMap<Key, Instant>,
    states: HashMap<String, (Instant, AiTranslationState)>,
    streams: HashMap<String, StreamMeta>,
    last_video_id: Option<String>,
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

    /// Records a song's state; `emit` also tells the UI.
    fn set_state(&self, app: &AppHandle, st: AiTranslationState, emit: bool) {
        {
            let mut jobs = self.jobs.lock().unwrap();
            if jobs.states.len() >= STATES_KEPT && !jobs.states.contains_key(&st.video_id) {
                if let Some(oldest) =
                    jobs.states.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone())
                {
                    jobs.states.remove(&oldest);
                }
            }
            jobs.states.insert(st.video_id.clone(), (Instant::now(), st.clone()));
        }
        if emit {
            let _ = app.emit("ai-translation", &st);
        }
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
    pub fn refresh_current(&self, app: &AppHandle) {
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

    /// Forwards a `translate_progress` sidecar event to the UI as `ai-translation-stream`.
    pub fn on_stream_progress(&self, app: &AppHandle, data: serde_json::Value) {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SidecarProgress {
            stream_id: String,
            #[serde(default)]
            reset: bool,
            #[serde(default)]
            updates: Vec<AiTranslationStreamLine>,
        }
        let Ok(p) = serde_json::from_value::<SidecarProgress>(data) else { return };
        let meta = {
            let jobs = self.jobs.lock().unwrap();
            jobs.streams.get(&p.stream_id).map(|m| (m.video_id.clone(), m.prefer))
        };
        let Some((video_id, prefer)) = meta else { return };
        let ev = AiTranslationStreamEvent { video_id, prefer, reset: p.reset, updates: p.updates };
        let _ = app.emit("ai-translation-stream", &ev);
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
    let fits = |r: &&store::Row| r.lines.len() == len;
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

/// Lays `translated` over the lyric's lines: where the model has a translation that isn't just the
/// line again, and the line has none from its provider or `prefer` says the AI's wins. When
/// `prefer` is true, lines the model left untranslated (`None`, blank, or identical to the
/// original) also clear any provider translation so stale provider lines aren't mixed in. Returns
/// how many lines were set.
pub fn apply(lines: &mut [LyricLine], translated: &[Option<String>], prefer: bool) -> usize {
    if lines.len() != translated.len() {
        return 0;
    }
    let mut set = 0;
    for (line, t) in lines.iter_mut().zip(translated) {
        let original = hash::norm(&line.text);
        let clean = t.as_deref().map(str::trim).filter(|t| !t.is_empty()).filter(|t| {
            !original.is_empty() && hash::norm(t).to_lowercase() != original.to_lowercase()
        });
        match clean {
            Some(t) => {
                if prefer || line.translation.as_deref().map_or(true, |p| p.trim().is_empty()) {
                    line.translation = Some(t.to_owned());
                    set += 1;
                }
            }
            None if prefer => {
                line.translation = None;
            }
            None => {}
        }
    }
    set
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
pub fn valid_ai_translation(target: &str, lines: &[Option<String>]) -> bool {
    let kept: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.as_deref().map(str::trim))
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

    let Some(ai) = state.app.try_state::<Ai>() else { return };
    if schedule {
        ai.remember_video(&req.video_id);
    }
    if !cfg.enabled || !wants_translation(lyrics, true) {
        return;
    }
    let (normed, hash) = hash::lyrics_hash(lyrics.lines.iter().map(|l| l.text.as_str()));
    let rows: Vec<store::Row> = state
        .db
        .with_raw_conn(|c| store::rows(c, &hash, &target))
        .into_iter()
        .filter(|r| valid_ai_translation(&target, &r.lines))
        .collect();
    let model = ai.known_model(&cfg);
    let accept_other = cfg.shared_read && cfg.accept_other_models;
    let hit = pick(&rows, normed.len(), model.as_deref(), &cfg.provider, accept_other);
    if let Some(row) = hit {
        let prefer = prefer_row(&cfg, row);
        if wants_translation(lyrics, prefer) {
            apply(&mut lyrics.lines, &row.lines, prefer);
            let origin = if row.origin == "shared" { Origin::Shared } else { Origin::Local };
            let st = AiTranslationState {
                model: Some(row.model.clone()),
                origin: Some(origin),
                ..AiTranslationState::new(&req.video_id, Phase::Cached)
            };
            ai.set_state(&state.app, st, false);
            return;
        }
    }
    if !schedule || !cfg.auto || !wants_translation(lyrics, cfg.prefer_over_provider) {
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
        (self.hash.clone(), self.lang.clone(), format!("{}/{}", self.cfg.provider, self.cfg.model))
    }
}

/// Starts `job` in the background unless the same translation is already running or (in
/// [`Mode::Auto`]) failed in the last [`RETRY_AFTER`]. Lyrics already in the target language end
/// here unless `mode` is [`Mode::Force`].
pub fn start(ai: &Ai, app: &AppHandle, db: &Arc<Db>, job: Job, mode: Mode) {
    if mode != Mode::Force && lang::already_in(&job.lang, &job.lines) {
        ai.set_state(app, AiTranslationState::new(&job.video_id, Phase::SameLanguage), true);
        return;
    }
    let key = job.key();
    {
        let mut jobs = ai.jobs.lock().unwrap();
        if jobs.running.contains(&key) {
            if mode != Mode::Auto {
                let active = jobs
                    .states
                    .get(&job.video_id)
                    .map(|(_, s)| s.clone())
                    .filter(|s| matches!(s.state, Phase::Queued | Phase::Translating))
                    .unwrap_or_else(|| AiTranslationState::new(&job.video_id, Phase::Translating));
                drop(jobs);
                ai.set_state(app, active, true);
            }
            return;
        }
        let recent = jobs.failed.get(&key).is_some_and(|at| at.elapsed() < RETRY_AFTER);
        if recent && mode == Mode::Auto {
            return;
        }
        jobs.failed.remove(&key);
        jobs.running.insert(key.clone());
    }
    ai.set_state(app, AiTranslationState::new(&job.video_id, Phase::Queued), true);
    let (ai, app, db) = (ai.clone(), app.clone(), Arc::clone(db));
    tauri::async_runtime::spawn(async move {
        let video_id = job.video_id.clone();
        let result = run(&ai, &app, &db, job, mode).await;
        let mut jobs = ai.jobs.lock().unwrap();
        jobs.running.remove(&key);
        if let Err(e) = result {
            tracing::warn!(video_id = %video_id, error = %e, "ai: translation failed");
            jobs.failed.insert(key, Instant::now());
            drop(jobs);
            let st = AiTranslationState {
                error: Some(e),
                ..AiTranslationState::new(&video_id, Phase::Error)
            };
            ai.set_state(&app, st, true);
        }
    });
}

async fn run(ai: &Ai, app: &AppHandle, db: &Db, job: Job, mode: Mode) -> Result<(), String> {
    let cfg = &job.cfg;
    let base = cfg.shared_base();
    let known = ai.known_model(cfg);
    if mode != Mode::Force {
        if let (true, Some(base)) = (cfg.shared_read, base.as_deref()) {
            match shared::fetch(base, &job.hash, &job.lang).await {
                Ok(list) => {
                    let rows: Vec<store::Row> = list
                        .into_iter()
                        .filter(|t| {
                            config::is_key_part(&t.model)
                                && valid_ai_translation(&job.lang, &t.lines)
                        })
                        .map(|t| store::Row {
                            model: t.model,
                            lines: t.lines,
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
                        save(db, &job, &row.model, &row.lines, "shared")?;
                        landed(ai, app, &job.video_id, Phase::Cached, &row.model, Origin::Shared);
                        return Ok(());
                    }
                }
                Err(e) => tracing::debug!(error = %e, "ai: shared cache lookup failed"),
            }
        }
    }

    let model = ai.model(cfg).await?;
    // A manual run, or one started before the default model was known, may find it made already.
    if mode != Mode::Force {
        let local = db.with_raw_conn(|c| store::rows(c, &job.hash, &job.lang));
        if local.iter().any(|r| {
            r.model == model
                && r.lines.len() == job.lines.len()
                && valid_ai_translation(&job.lang, &r.lines)
        }) {
            landed(ai, app, &job.video_id, Phase::Cached, &model, Origin::Local);
            return Ok(());
        }
    }
    let st = AiTranslationState {
        model: Some(model.clone()),
        ..AiTranslationState::new(&job.video_id, Phase::Translating)
    };
    ai.set_state(app, st, true);
    let model_id = model.strip_prefix(&format!("{}/", cfg.provider)).unwrap_or(&model);
    let stream_id = format!("{:016x}", rand::random::<u64>());
    let prefer_stream = cfg.prefer_over_provider || mode == Mode::Force;
    {
        let mut jobs = ai.jobs.lock().unwrap();
        jobs.streams.insert(
            stream_id.clone(),
            StreamMeta { video_id: job.video_id.clone(), prefer: prefer_stream },
        );
    }
    let translate_res = translate(&ai.sidecar, &job, model_id, &stream_id).await;
    ai.jobs.lock().unwrap().streams.remove(&stream_id);
    let lines = match translate_res {
        Ok(lines) if valid_ai_translation(&job.lang, &lines) => lines,
        Ok(_) => {
            let reset = AiTranslationStreamEvent {
                video_id: job.video_id.clone(),
                prefer: prefer_stream,
                reset: true,
                updates: Vec::new(),
            };
            let _ = app.emit("ai-translation-stream", &reset);
            return Err(format!(
                "bad_output: model replied in the wrong language (expected {})",
                job.lang
            ));
        }
        Err(e) => {
            let reset = AiTranslationStreamEvent {
                video_id: job.video_id.clone(),
                prefer: prefer_stream,
                reset: true,
                updates: Vec::new(),
            };
            let _ = app.emit("ai-translation-stream", &reset);
            return Err(e);
        }
    };
    let origin = if mode == Mode::Force { "forced" } else { "fresh" };
    save(db, &job, &model, &lines, origin)?;
    landed(ai, app, &job.video_id, Phase::Done, &model, Origin::Fresh);

    if let (true, Some(base)) = (cfg.shared_write, base) {
        if config::is_key_part(&job.lang) && config::is_key_part(&model) {
            let token = cfg.shared_token.clone();
            let (hash, lang, source) = (job.hash, job.lang, job.lines);
            tauri::async_runtime::spawn(async move {
                match shared::publish(&base, &token, &hash, &lang, &model, &source, &lines).await {
                    Ok(stored) => tracing::debug!(stored, "ai: offered to the shared cache"),
                    Err(e) => tracing::debug!(error = %e, "ai: shared cache post failed"),
                }
            });
        }
    }
    Ok(())
}

fn save(
    db: &Db,
    job: &Job,
    model: &str,
    lines: &[Option<String>],
    origin: &str,
) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    db.with_raw_conn(|c| store::put(c, &job.hash, &job.lang, model, lines, origin, now))
        .map_err(|e| format!("saving the translation: {e}"))
}

/// The translation is in the local cache: tell the UI, and have the lyrics views ask again.
fn landed(ai: &Ai, app: &AppHandle, video_id: &str, phase: Phase, model: &str, origin: Origin) {
    let st = AiTranslationState {
        model: Some(model.to_owned()),
        origin: Some(origin),
        ..AiTranslationState::new(video_id, phase)
    };
    ai.set_state(app, st, true);
    let _ = app.emit("lyrics-updated", video_id);
}

#[derive(Deserialize)]
struct TranslateResult {
    lines: Vec<Option<String>>,
    #[serde(default)]
    usage: Option<serde_json::Value>,
}

/// The whole lyric through the sidecar's `translate`, in pieces when it is long.
async fn translate(
    sidecar: &Sidecar,
    job: &Job,
    model_id: &str,
    stream_id: &str,
) -> Result<Vec<Option<String>>, String> {
    let mut out = Vec::with_capacity(job.lines.len());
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
        if r.lines.len() != chunk.len() {
            return Err(format!("bad_output: {} lines for {}", r.lines.len(), chunk.len()));
        }
        if let Some(usage) = r.usage {
            tracing::debug!(%usage, "ai: translate usage");
        }
        out.extend(r.lines);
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
    use super::*;

    fn row(model: &str, n: usize) -> store::Row {
        store::Row {
            model: model.into(),
            lines: vec![Some("x".into()); n],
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
        let t = vec![
            Some("사랑해".to_owned()),
            Some("안녕".to_owned()),
            Some(" 사랑해 ".to_owned()), // the line itself: skipped
            Some("x".to_owned()),        // empty source line: skipped
            Some("OH".to_owned()),       // same, case-insensitive: skipped
        ];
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
        assert_eq!(apply(&mut short, &t[..2], true), 0);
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
        let ai_out = vec![Some("안녕".to_owned()), None];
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
        let chinese_drift = vec![Some("只记得你一人".into()), Some("云影流向远方".into())];
        assert!(!valid_ai_translation("ko", &chinese_drift));
        assert!(!valid_ai_translation("en", &chinese_drift));
        assert!(valid_ai_translation("zh-Hans", &chinese_drift));

        let korean = vec![Some("너만을 기억해".into()), None, Some("구름 그림자가 흘러가".into())];
        assert!(valid_ai_translation("ko", &korean));
        assert!(valid_ai_translation("ko", &[None, None]));
    }
}
