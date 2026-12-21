//! Fork: the aligner's background thread and its live status.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use karaoke::mdx::Device;
use karaoke::runtime::RuntimeReady;
use lyric_align::pick::{Candidate, Verdict, WRONG_SONG};
use lyric_align::score;
use lyric_align::{
    Decoder, Emissions, Engine, EngineOptions, LineZones, ModelDir, ModelSource, Prepared, Quant,
    SongLang,
};
use serde::Serialize;
use tauri::Emitter;

use super::config::AlignConfig;
use super::store::{self, StoredLine, StoredWord};
use super::{copy_request, kind, line_units, lyric_hash};
use crate::lyrics::{Lyrics, LyricsRequest};
use crate::state::AppState;

/// Longest track decoded, like karaoke's limit.
const MAX_TRACK_SECS: f64 = karaoke::jobs::MAX_TRACK_SECS;
/// Frame-score files kept for re-aligning a changed lyric without running the model again.
const KEEP_EMISSIONS: usize = 40;
// Requests overlap inference. Allow a little extra time on a hot cache, never another
// full provider timeout. A clearly wrong lyric merits a longer search.
const PICK_GRACE: Duration = Duration::from_millis(900);
const WRONG_SONG_GRACE: Duration = Duration::from_secs(3);
type Answers = tokio::sync::mpsc::UnboundedReceiver<Lyrics>;
/// Songs whose shown lyric [`Align::shown`] remembers.
const SHOWN_KEPT: usize = 200;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    pub video_id: String,
    pub stage: &'static str,
    pub progress: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub runtime: &'static str,
    pub runtime_error: Option<String>,
    pub model: &'static str,
    pub model_error: Option<String>,
    pub job: Option<JobStatus>,
    pub gpu_supported: bool,
    pub auto_supported: bool,
    pub cached_songs: u64,
    pub quants: Vec<&'static str>,
}

/// Per-song sync status for the source picker (`align_song_state`, event `align-song`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SongState {
    pub video_id: String,
    /// Queued or being worked on; `Status::job` has the stage when it is the one running.
    pub busy: bool,
    /// Lines of the lyric last shown for the song that carry the aligner's timing, of how many.
    pub timed_lines: usize,
    pub lines: usize,
    /// What "pick lyrics by listening" decided, providers by name.
    pub pick: Option<PickState>,
    /// Why the last attempt failed; not retried until settings change or `align_retry`.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickState {
    pub shown: &'static str,
    pub chosen: Option<&'static str>,
    /// `best`, `same_lyric`, `close_enough`, `wrong_song` or `better`.
    pub verdict: String,
}

#[derive(Default)]
struct Live {
    runtime_downloading: bool,
    model_downloading: bool,
    runtime_error: Option<String>,
    model_error: Option<String>,
    job: Option<JobStatus>,
}

enum Task {
    Song { req: LyricsRequest, lyrics: Box<Lyrics>, answers: Option<Answers> },
    Prepare { reply: mpsc::Sender<Result<(), String>> },
}

pub struct Align {
    dir: PathBuf,
    state: Arc<AppState>,
    tx: Mutex<Option<mpsc::Sender<Task>>>,
    /// Videos queued or running.
    queued: Mutex<HashSet<String>>,
    /// Videos that failed this session, with why (not retried until a settings change).
    errors: Mutex<HashMap<String, String>>,
    /// Per video, the lines of the lyric last shown with the aligner's timing, and all its lines.
    shown: Mutex<HashMap<String, (usize, usize)>>,
    /// ONNX Runtime, once the aligner has loaded it.
    runtime: OnceLock<RuntimeReady>,
    live: Mutex<Live>,
    download_cancel: karaoke::download::Cancel,
    stop: Arc<AtomicBool>,
}

struct Loaded {
    config: AlignConfig,
    engine: Engine,
    decoder: Decoder,
}

impl Align {
    pub fn new(dir: PathBuf, state: Arc<AppState>) -> Self {
        Self {
            dir,
            state,
            tx: Mutex::new(None),
            queued: Mutex::default(),
            errors: Mutex::default(),
            shown: Mutex::default(),
            runtime: OnceLock::new(),
            live: Mutex::default(),
            download_cancel: karaoke::download::Cancel::new(),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.download_cancel.cancel();
    }

    /// The app is exiting: see [`lyric_align::engine::silence_runtime_logs`].
    pub fn at_exit(&self) {
        self.cancel();
        if let Some(&rt) = self.runtime.get() {
            lyric_align::engine::silence_runtime_logs(rt);
        }
    }

    /// Queues `lyrics` of `req`'s video unless it is queued, running or failed already.
    pub fn schedule(&self, req: LyricsRequest, lyrics: Lyrics, answers: Option<Answers>) {
        let id = req.video_id.clone();
        if self.errors.lock().unwrap().contains_key(&id)
            || !self.queued.lock().unwrap().insert(id.clone())
        {
            return;
        }
        if self.send(Task::Song { req, lyrics: Box::new(lyrics), answers }).is_err() {
            self.queued.lock().unwrap().remove(&id);
        }
        self.emit_song(&id);
    }

    /// Downloads and loads what is missing, now. Blocks until done.
    pub fn prepare(&self) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.send(Task::Prepare { reply }).map_err(|_| "the aligner is not running".to_string())?;
        rx.recv().map_err(|_| "the aligner stopped".to_string())?
    }

    /// Settings changed: failures may succeed now.
    pub fn forget_failures(&self) {
        self.errors.lock().unwrap().clear();
    }

    /// Lets one song's failed alignment run again.
    pub fn forget_failure(&self, video_id: &str) {
        self.errors.lock().unwrap().remove(video_id);
    }

    /// The lyric just shown for `video_id` has `timed` of its `lines` timed by the aligner.
    pub fn shown(&self, video_id: &str, timed: usize, lines: usize) {
        let mut shown = self.shown.lock().unwrap();
        if shown.len() >= SHOWN_KEPT && !shown.contains_key(video_id) {
            shown.clear();
        }
        shown.insert(video_id.to_owned(), (timed, lines));
    }

    fn send(&self, task: Task) -> Result<(), ()> {
        let mut tx = self.tx.lock().unwrap();
        if tx.is_none() {
            let (sender, rx) = mpsc::channel();
            let app = self.state.app.clone();
            std::thread::Builder::new()
                .name("lyric-align".into())
                .spawn(move || {
                    let mut loaded = None;
                    while let Ok(task) = rx.recv() {
                        use tauri::Manager;
                        let a = app.state::<Align>();
                        a.run(task, &mut loaded);
                    }
                })
                .map_err(|_| ())?;
            *tx = Some(sender);
        }
        tx.as_ref().unwrap().send(task).map_err(|_| ())
    }

    fn run(&self, task: Task, loaded: &mut Option<Loaded>) {
        match task {
            Task::Prepare { reply } => {
                let cfg = AlignConfig::load(&self.state.db);
                let _ = reply.send(self.load(&cfg, loaded).map(|_| ()));
                self.emit_status();
            }
            Task::Song { req, lyrics, answers } => {
                let id = req.video_id.clone();
                let result = self.song(&req, *lyrics, answers, loaded);
                self.set_job(None);
                self.queued.lock().unwrap().remove(&id);
                if let Err(e) = result {
                    let e = karaoke::sanitize_error(&e);
                    tracing::warn!(target: "app_lib::align", video_id = %id, error = %e, "alignment failed");
                    self.errors.lock().unwrap().insert(id.clone(), e);
                }
                self.emit_song(&id);
                self.emit_status();
            }
        }
    }

    // --- one song's state --------------------------------------------------------------------

    pub fn song_state(&self, video_id: &str) -> SongState {
        let cfg = AlignConfig::load(&self.state.db);
        let (timed_lines, lines) =
            self.shown.lock().unwrap().get(video_id).copied().unwrap_or_default();
        let pick =
            self.state.db.with_raw_conn(|c| store::get_pick(c, video_id, &cfg.model)).map(|p| {
                PickState {
                    shown: crate::lyrics::provider_name(&p.shown),
                    chosen: p.chosen.as_deref().map(crate::lyrics::provider_name),
                    verdict: p.verdict,
                }
            });
        SongState {
            video_id: video_id.to_owned(),
            busy: self.queued.lock().unwrap().contains(video_id),
            timed_lines,
            lines,
            pick,
            error: self.errors.lock().unwrap().get(video_id).cloned(),
        }
    }

    fn emit_song(&self, video_id: &str) {
        let _ = self.state.app.emit("align-song", self.song_state(video_id));
    }

    // --- status ------------------------------------------------------------------------------

    pub fn status(&self) -> Status {
        let cfg = AlignConfig::load(&self.state.db);
        let live = self.live.lock().unwrap();
        let runtime = if live.runtime_downloading {
            "downloading"
        } else if karaoke::runtime_pkg::current().is_none() {
            "unavailable"
        } else if super::runtime::present(&self.state.app) {
            "ready"
        } else {
            "missing"
        };
        let (model, model_error, quants) = if live.model_downloading {
            ("downloading", live.model_error.clone(), vec![])
        } else if cfg.model.is_empty() {
            ("unset", None, vec![])
        } else {
            match ModelSource::parse(&cfg.model) {
                Err(e) => ("invalid", Some(e.to_string()), vec![]),
                Ok(src) => match ModelDir::open(&src.local_dir(&self.models_dir())) {
                    Ok(m) => {
                        let present: Vec<&'static str> = m
                            .listed()
                            .into_iter()
                            .filter(|&q| {
                                m.onnx_path(q).is_ok() || matches!(src, ModelSource::Hub { .. })
                            })
                            .map(Quant::key)
                            .collect();
                        let ready = m.listed().into_iter().any(|q| m.onnx_path(q).is_ok());
                        (if ready { "ready" } else { "missing" }, live.model_error.clone(), present)
                    }
                    Err(e) => match src {
                        ModelSource::Hub { .. } => ("missing", live.model_error.clone(), vec![]),
                        ModelSource::Dir(_) => ("invalid", Some(e.to_string()), vec![]),
                    },
                },
            }
        };
        Status {
            runtime,
            runtime_error: live.runtime_error.clone(),
            model,
            model_error,
            job: live.job.clone(),
            gpu_supported: karaoke::device::DevicePref::gpu_supported(),
            auto_supported: karaoke::device::DevicePref::auto_supported(),
            cached_songs: self.state.db.with_raw_conn(store::count),
            quants,
        }
    }

    pub fn emit_status(&self) {
        let _ = self.state.app.emit("align-status", self.status());
    }

    fn set_job(&self, job: Option<JobStatus>) {
        self.live.lock().unwrap().job = job;
        self.emit_status();
    }

    fn stage(&self, id: &str, stage: &'static str, progress: f32) {
        self.set_job(Some(JobStatus { video_id: id.to_owned(), stage, progress }));
    }

    fn models_dir(&self) -> PathBuf {
        self.dir.join("models")
    }

    pub fn clear_cache(&self) -> Result<u64, String> {
        let n = self.state.db.with_raw_conn(store::clear).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(self.dir.join("emissions"));
        self.forget_failures();
        self.emit_status();
        Ok(n)
    }

    // --- loading -----------------------------------------------------------------------------

    fn progress_sink(&self, what: &'static str) -> impl Fn(u64, u64) + Send + Sync + '_ {
        let last = Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
        move |done, total| {
            let mut l = last.lock().unwrap();
            if l.elapsed().as_millis() >= 250 || done == total {
                *l = std::time::Instant::now();
                let _ = self.state.app.emit(
                    "align-progress",
                    serde_json::json!({ "what": what, "done": done, "total": total }),
                );
            }
        }
    }

    /// Runtime, model files and session for `cfg`, reusing the loaded session when nothing changed.
    fn load<'a>(
        &self,
        cfg: &AlignConfig,
        loaded: &'a mut Option<Loaded>,
    ) -> Result<&'a mut Loaded, String> {
        if let Some(l) = loaded.as_ref() {
            if l.config.model == cfg.model
                && l.config.quant == cfg.quant
                && l.config.device == cfg.device
            {
                return Ok(loaded.as_mut().unwrap());
            }
        }
        let source = ModelSource::parse(&cfg.model).map_err(|e| e.to_string())?;
        self.download_cancel.reset();
        let rt = {
            self.live.lock().unwrap().runtime_downloading =
                !super::runtime::present(&self.state.app);
            self.emit_status();
            let sink = self.progress_sink("runtime");
            let r = super::runtime::ensure(&self.state.app, &self.download_cancel, &mut |d, t| {
                sink(d, t)
            });
            let mut live = self.live.lock().unwrap();
            live.runtime_downloading = false;
            live.runtime_error = r.as_ref().err().cloned();
            drop(live);
            let rt = r?;
            let _ = self.runtime.set(rt);
            rt
        };
        let pref = cfg.device_pref();
        let adapters = if rt.directml() { karaoke::device::list_adapters() } else { Vec::new() };
        let opts = karaoke::mdx::LoadOptions::choose(
            pref,
            karaoke::device::DEFAULT_CPU_PERCENT,
            rt.directml(),
            rt.coreml(),
            &adapters,
        )
        .with_webgpu(pref, rt.webgpu());
        // Apple Silicon: `choose` gives CoreML for the graphics card. The WebGPU plugin (Dawn over
        // Metal) goes first because CoreML compiles the model on load; CoreML is the fallback.
        let mut devices = vec![(opts.device, None)];
        if matches!(opts.device, Device::CoreMl) {
            let sink = self.progress_sink("runtime");
            match super::runtime::webgpu_plugin(&self.dir, &self.download_cancel, &mut |d, t| {
                sink(d, t)
            }) {
                Ok(Some(plugin)) => devices.insert(0, (Device::WebGpu, Some(plugin))),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(target: "app_lib::align", error = %e, "WebGPU plugin unavailable; CoreML instead")
                }
            }
        }
        let gpu = !matches!(opts.device, Device::Cpu);
        let wanted: Vec<Quant> = match Quant::from_key(&cfg.quant) {
            Some(q) => vec![q],
            None if gpu => vec![Quant::Fp16, Quant::Fp32, Quant::Int8, Quant::Q4],
            None => vec![Quant::Int8, Quant::Q4, Quant::Fp32, Quant::Fp16],
        };
        let model = {
            self.live.lock().unwrap().model_downloading = matches!(source, ModelSource::Hub { .. });
            self.emit_status();
            let sink = self.progress_sink("model");
            let mut result = Err("this model lists none of the wanted precisions".to_string());
            for &q in &wanted {
                let r = tauri::async_runtime::block_on(lyric_align::model::ensure(
                    &source,
                    q,
                    &self.models_dir(),
                    crate::http::client(),
                    &sink,
                ));
                match r {
                    Ok(m) => {
                        result = Ok((m, q));
                        break;
                    }
                    Err(e) => result = Err(e.to_string()),
                }
            }
            let mut live = self.live.lock().unwrap();
            live.model_downloading = false;
            live.model_error = result.as_ref().err().cloned();
            drop(live);
            result?
        };
        let (model, quant) = model;
        *loaded = None;
        let decoder = Decoder::new(&model);
        let mut engine = Err("no device".to_string());
        for (device, plugin) in devices {
            let started = std::time::Instant::now();
            let options = EngineOptions {
                quant,
                device,
                intra_threads: opts.intra_threads.filter(|_| matches!(device, Device::Cpu)),
                coreml_cache_dir: Some(self.dir.join("coreml")),
                webgpu_plugin: plugin,
            };
            match Engine::load(rt, model.clone(), options) {
                Ok(e) => {
                    tracing::info!(
                        target: "app_lib::align",
                        quant = quant.key(),
                        device = ?device,
                        load_ms = started.elapsed().as_millis() as u64,
                        "aligner model loaded"
                    );
                    engine = Ok(e);
                    break;
                }
                Err(e) => {
                    tracing::warn!(target: "app_lib::align", device = ?device, error = %e, "aligner model did not load");
                    engine = Err(e.to_string());
                }
            }
        }
        let engine = engine?;
        *loaded = Some(Loaded { config: cfg.clone(), engine, decoder });
        Ok(loaded.as_mut().unwrap())
    }

    // --- one song ----------------------------------------------------------------------------

    /// Times the shown lyric and, with "pick lyrics by listening", compares it with every other
    /// provider's. The shown lyric is timed first and put on screen (`lyrics-updated`) before the
    /// comparison, which can switch the song's lyric to another provider's.
    fn song(
        &self,
        req: &LyricsRequest,
        lyric: Lyrics,
        answers: Option<Answers>,
        loaded: &mut Option<Loaded>,
    ) -> Result<(), String> {
        let cfg = AlignConfig::load(&self.state.db);
        if !cfg.active() {
            return Ok(());
        }
        let id = req.video_id.as_str();
        let db = &self.state.db;
        let pick = cfg.pick_source
            && !lyric.pinned
            && !db.with_raw_conn(|c| store::picked(c, id, &cfg.model));
        let align = cfg.mode.covers(kind(&lyric))
            && db
                .with_raw_conn(|c| store::get(c, id, &lyric_hash(&lyric), &cfg.align_key()))
                .is_none();
        if !pick && !align {
            return Ok(());
        }
        let started = Instant::now();
        let others =
            pick.then(|| answers.unwrap_or_else(|| self.fetch_others(req, &lyric.provider)));
        let cached;
        let (em, decoder) = if let Some((em, d)) = self.cached_emissions(id, &cfg) {
            cached = d;
            (em, &cached)
        } else {
            self.stage(id, "audio", 0.0);
            let l = self.load(&cfg, loaded)?;
            (self.emissions(req, l)?, &l.decoder)
        };
        tracing::info!(target: "app_lib::align", id, frames = em.frames,
            elapsed_ms = started.elapsed().as_millis() as u64, "CTC ready");
        let shown = prepare(decoder, &lyric);
        let mut result = Ok(());
        if align {
            result = self.align_and_store(id, &cfg, decoder, &em, &lyric, &shown);
        }
        if let Some(others) = others {
            self.stage(id, "pick", 0.0);
            if let Some((chosen, prepared)) =
                self.pick(id, &lyric, &shown, others, &em, decoder, &cfg.model)
            {
                result = if cfg.mode.covers(kind(&chosen)) {
                    self.align_and_store(id, &cfg, decoder, &em, &chosen, &prepared)
                } else {
                    let _ = self.state.app.emit("lyrics-updated", id);
                    Ok(())
                };
            }
        }
        result
    }

    fn align_and_store(
        &self,
        id: &str,
        cfg: &AlignConfig,
        decoder: &Decoder,
        em: &Emissions,
        lyric: &Lyrics,
        prepared: &Reading,
    ) -> Result<(), String> {
        self.stage(id, "align", 0.0);
        let started = Instant::now();
        let lines = align_lines(decoder, em, lyric, prepared, cfg.zones().as_ref())?;
        tracing::info!(target: "app_lib::align", id, phones = prepared.phones.phone_count(),
            align_ms = started.elapsed().as_millis() as u64, "word alignment");
        self.state
            .db
            .with_raw_conn(|c| {
                store::put(c, id, &lyric_hash(lyric), &cfg.align_key(), &lines, now())
            })
            .map_err(|e| e.to_string())?;
        let _ = self.state.app.emit("lyrics-updated", id);
        Ok(())
    }

    fn emission_path(&self, id: &str, model: &str, quant: Quant) -> PathBuf {
        use sha2::{Digest, Sha256};
        let name: String = Sha256::digest(format!("{id}\n{model}#{}", quant.key()).as_bytes())
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect();
        self.dir.join("emissions").join(format!("{name}.bin"))
    }

    // Decoding cached frame scores needs only the vocabulary and decoding parameters,
    // not an installed runtime, accelerator, or even the original ONNX weights.
    fn cached_emissions(&self, id: &str, cfg: &AlignConfig) -> Option<(Emissions, Decoder)> {
        let quant = Quant::from_key(&cfg.quant);
        for q in Quant::ALL {
            if quant.is_some_and(|wanted| q != wanted) {
                continue;
            }
            let Ok(bytes) = std::fs::read(self.emission_path(id, &cfg.model, q)) else { continue };
            let Ok(em) = Emissions::from_bytes(&bytes) else { continue };
            let source = ModelSource::parse(&cfg.model).ok()?;
            let model = ModelDir::open(&source.local_dir(&self.models_dir())).ok()?;
            if em.frames > 0
                && em.vocab == model.tokens.len()
                && em.frame_sec == model.config.model.frame_sec
            {
                tracing::debug!(target: "app_lib::align", id, quant = q.key(), "CTC cache hit");
                return Some((em, Decoder::new(&model)));
            }
        }
        None
    }

    fn emissions(&self, req: &LyricsRequest, l: &mut Loaded) -> Result<Emissions, String> {
        let id = &req.video_id;
        let path = self.emission_path(id, &l.config.model, l.engine.options.quant);
        let dir = path.parent().unwrap();
        let started = Instant::now();
        let pcm = self.audio(req)?;
        tracing::info!(target: "app_lib::align", id, audio_ms = started.elapsed().as_millis() as u64, "decoded audio");
        // Metadata and cache count do not change on every encoder chunk.
        let mut status = self.status();
        let em = l
            .engine
            .emissions(&pcm, &self.stop, |done, total| {
                let job = JobStatus {
                    video_id: id.clone(),
                    stage: "encode",
                    progress: done as f32 / total as f32,
                };
                self.live.lock().unwrap().job = Some(job.clone());
                status.job = Some(job);
                let _ = self.state.app.emit("align-status", &status);
            })
            .map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let _ = std::fs::write(&path, em.to_bytes());
        prune(dir, KEEP_EMISSIONS);
        Ok(em)
    }

    /// The song as 16 kHz mono: a local file or downloaded copy when there is one, else the stream.
    fn audio(&self, req: &LyricsRequest) -> Result<Vec<f32>, String> {
        let id = req.video_id.as_str();
        let file = if crate::local::is_local_song(id) {
            crate::local::song_path(id).map(str::to_owned)
        } else {
            self.state
                .db
                .with_raw_conn(|c| crate::downloads::store::completed_path(c, id))
                .filter(|p| Path::new(p).is_file())
        };
        let (input, headers) = match file {
            Some(p) => (p, HashMap::new()),
            None => {
                let state = self.state.clone();
                let item = tauri::async_runtime::block_on(state.current_item())
                    .filter(|i| i.video_id == id);
                let upload = item.as_ref().is_some_and(|i| i.is_upload);
                let secs = req.duration.unwrap_or(0.0) as i64;
                let data = tauri::async_runtime::block_on(state.resolve(id, upload, secs))
                    .map_err(|e| format!("resolving the stream: {e}"))?;
                (crate::state::mpv_stream_url(&data), data.headers)
            }
        };
        let tmp_dir = self.dir.join("tmp");
        std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
        let wav = tmp_dir.join(format!("{}.wav", std::process::id()));
        let decoded = player::decode_speech_wav(
            &input,
            &wav,
            &headers,
            &self.stop,
            Some(MAX_TRACK_SECS + 5.0),
        )
        .map_err(|e| e.to_string())
        .and_then(|()| lyric_align::audio::read_wav_16k(&wav).map_err(|e| e.to_string()));
        let _ = std::fs::remove_file(&wav);
        let pcm = decoded?;
        if pcm.len() as f64 / 16_000.0 > MAX_TRACK_SECS {
            return Err("track too long".into());
        }
        Ok(pcm)
    }

    /// Cache hit on the initial lyric: there is no first-round request to share.
    fn fetch_others(&self, req: &LyricsRequest, shown: &str) -> Answers {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for p in crate::lyrics::providers(&self.state).into_iter().filter(|p| p.on && p.id != shown)
        {
            let (state, req, tx) = (self.state.clone(), copy_request(req), tx.clone());
            tauri::async_runtime::spawn(async move {
                let started = Instant::now();
                tokio::select! {
                    _ = tx.closed() => {}
                    result = crate::lyrics::preview(&state, req, p.id) => {
                        tracing::debug!(target: "app_lib::align", provider = p.id,
                            ms = started.elapsed().as_millis() as u64, "provider response");
                        if let Ok(Some(l)) = result {
                            let _ = tx.send(l);
                        }
                    }
                }
            });
        }
        rx
    }

    fn pick(
        &self,
        id: &str,
        shown: &Lyrics,
        reading: &Reading,
        mut answers: Answers,
        em: &Emissions,
        decoder: &Decoder,
        model: &str,
    ) -> Option<(Lyrics, Reading)> {
        let started = Instant::now();
        let greedy = decoder.greedy(em);
        let shown_ids = reading.phones.flat();
        let fit = |ids: &[u32]| {
            let greedy_distance = score::greedy_distance(&greedy, ids);
            let fit_cost = if greedy_distance <= WRONG_SONG {
                score::fit_cost(em, ids, decoder.vocab.blank)
            } else {
                f32::INFINITY
            };
            lyric_align::Fit { greedy_distance, fit_cost }
        };
        let shown_fit = fit(&shown_ids);
        let deadline =
            started + if shown_fit.fit_cost.is_finite() { PICK_GRACE } else { WRONG_SONG_GRACE };
        let mut scores = serde_json::Map::new();
        scores.insert(
            shown.provider.clone(),
            serde_json::json!([shown_fit.greedy_distance, shown_fit.fit_cost, 0.0]),
        );
        let mut unique = HashMap::<Vec<u32>, Candidate>::new();
        let order = crate::lyrics::providers(&self.state);
        let mut others: Vec<(usize, Lyrics, Reading, Candidate)> = Vec::new();
        let mut waited = Duration::ZERO;
        loop {
            let wait = Instant::now();
            let Some(l) = next_answer(&mut answers, deadline) else {
                waited += wait.elapsed();
                break;
            };
            waited += wait.elapsed();
            if l.provider == shown.provider
                || l.instrumental
                || l.lines.iter().all(|x| x.text.trim().is_empty())
            {
                continue;
            }
            let Some(rank) = order.iter().position(|p| p.on && p.id == l.provider) else {
                continue;
            };
            // Identical provider copies need neither another G2P pass nor another fit.
            // The displayed copy already wins a tie. Keep provider priority for other ties.
            if same_input(&l, shown) {
                scores.insert(
                    l.provider,
                    serde_json::json!([shown_fit.greedy_distance, shown_fit.fit_cost, 0.0]),
                );
                continue;
            }
            if let Some((priority, copy, _, c)) = others.iter_mut().find(|x| same_input(&l, &x.1)) {
                scores.insert(
                    l.provider.clone(),
                    serde_json::json!([c.fit.greedy_distance, c.fit.fit_cost, c.distance]),
                );
                if rank < *priority {
                    *priority = rank;
                    *copy = l;
                }
                continue;
            }
            let prepared = prepare(decoder, &l);
            let ids = prepared.phones.flat();
            let c = if ids == shown_ids {
                Candidate { fit: shown_fit, distance: 0.0 }
            } else if let Some(c) = unique.get(&ids) {
                *c
            } else {
                let fit = fit(&ids);
                let distance = if fit.fit_cost.is_finite() {
                    score::levenshtein(&shown_ids, &ids) as f32
                        / shown_ids.len().max(ids.len()) as f32
                } else {
                    1.0
                };
                let c = Candidate { fit, distance };
                unique.insert(ids, c);
                c
            };
            scores.insert(
                l.provider.clone(),
                serde_json::json!([c.fit.greedy_distance, c.fit.fit_cost, c.distance]),
            );
            others.push((rank, l, prepared, c));
        }
        drop(answers);
        tracing::info!(target: "app_lib::align", id, wait_ms = waited.as_millis() as u64,
            score_ms = (started.elapsed() - waited).as_millis() as u64, "provider comparison");
        // Arrival order affects how early scoring can start, never the tie-break.
        others.sort_unstable_by_key(|x| x.0);
        let candidates: Vec<_> = others.iter().map(|x| x.3).collect();
        let verdict = lyric_align::pick::choose(shown_fit, &candidates);
        let chosen = verdict.replacement().map(|i| others[i].1.provider.as_str());
        let scores = serde_json::Value::Object(scores).to_string();
        tracing::info!(target: "app_lib::align", video_id = %id, verdict = verdict_key(verdict), chosen, %scores, "lyrics picked by listening");
        let record = store::Pick {
            shown: shown.provider.clone(),
            chosen: chosen.map(str::to_owned),
            verdict: verdict_key(verdict).to_owned(),
        };
        let _ =
            self.state.db.with_raw_conn(|c| store::put_pick(c, id, model, &record, &scores, now()));
        let (_, mut winner, reading, _) = others.swap_remove(verdict.replacement()?);
        crate::lyrics::keep_source(&self.state, id, &mut winner);
        Some((winner, reading))
    }
}

fn verdict_key(v: Verdict) -> &'static str {
    match v {
        Verdict::Best => "best",
        Verdict::SameLyric => "same_lyric",
        Verdict::CloseEnough => "close_enough",
        Verdict::WrongSong(_) => "wrong_song",
        Verdict::Better(_) => "better",
    }
}

// Word segmentation and backing vocals affect what the model reads, timings do not.
fn same_input(a: &Lyrics, b: &Lyrics) -> bool {
    a.lines.len() == b.lines.len()
        && a.lines.iter().zip(&b.lines).all(|(l, r)| {
            l.text == r.text
                && l.words.iter().flatten().map(|w| (&w.text, w.bg)).eq(r
                    .words
                    .iter()
                    .flatten()
                    .map(|w| (&w.text, w.bg)))
        })
}

fn next_answer(rx: &mut Answers, deadline: Instant) -> Option<Lyrics> {
    match rx.try_recv() {
        Ok(l) => Some(l),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => None,
        Err(_) if Instant::now() >= deadline => None,
        Err(_) => tauri::async_runtime::block_on(async {
            tokio::time::timeout_at(deadline.into(), rx.recv()).await.ok().flatten()
        }),
    }
}

struct Reading {
    units: Vec<super::LineUnits>,
    phones: Prepared,
}

fn prepare(decoder: &Decoder, lyric: &Lyrics) -> Reading {
    let started = Instant::now();
    let texts: Vec<&str> = lyric.lines.iter().map(|x| x.text.as_str()).collect();
    let lang = SongLang::detect(&texts, None);
    let units: Vec<_> = lyric.lines.iter().map(|x| line_units(x, &lang)).collect();
    let words: lyric_align::Words =
        units.iter().map(|u| u.timed.iter().map(|t| t.1.clone()).collect()).collect();
    let phones = decoder.prepare(&words, &lang);
    tracing::debug!(target: "app_lib::align", provider = lyric.provider,
        g2p_ms = started.elapsed().as_millis() as u64, "prepared phones");
    Reading { units, phones }
}

/// Word timings for every line of `lyric`, as stored. Background vocals keep the provider's
/// timing, with its offset folded in (stored times are raw audio time).
fn align_lines(
    decoder: &Decoder,
    em: &Emissions,
    lyric: &Lyrics,
    reading: &Reading,
    zones: Option<&LineZones>,
) -> Result<Vec<StoredLine>, String> {
    let units = &reading.units;
    let timing = decoder
        .align(em, &reading.phones, zones)
        .ok_or("the lyric has more sounds than the recording can hold")?;
    let shift = |t: u64| (t as i64 + lyric.offset_ms).max(0) as u64;
    let ms = |s: f64| (s * 1000.0).round().max(0.0) as u64;
    Ok(units
        .iter()
        .zip(&timing)
        .zip(&lyric.lines)
        .map(|((u, t), line)| {
            let mut indices = u.timed.iter().enumerate().peekable();
            let words = (0..u.shown.len())
                .map(|j| match indices.next_if(|(_, (i, _))| *i == j).map(|(k, _)| k) {
                    Some(k) => StoredWord {
                        text: u.shown[j].clone(),
                        start_ms: ms(t.words[k].start_sec),
                        end_ms: ms(t.words[k].end_sec),
                        confidence: t.words[k].confidence,
                        bg: u.bg[j],
                    },
                    None => {
                        let orig = line.words.as_ref().and_then(|w| w.get(j));
                        StoredWord {
                            text: u.shown[j].clone(),
                            start_ms: orig.map_or(0, |w| shift(w.start_ms)),
                            end_ms: orig.map_or(0, |w| shift(w.end_ms)),
                            confidence: None,
                            bg: u.bg[j],
                        }
                    }
                })
                .collect();
            StoredLine { words, confidence: t.confidence }
        })
        .collect())
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Keeps the `keep` newest files of `dir`.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (_, p) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::{LyricLine, LyricWord};

    const PHONES: &str = "p b t d ʈ ɖ c ɟ k ɡ q ɢ ʔ pʰ tʰ kʰ ʈʰ cʰ qʰ ɓ ɗ ʄ ɠ ʛ m ɱ n ɳ ɲ ŋ ɴ ʙ r ʀ ⱱ ɾ ɽ ɸ β f v θ ð s z ʃ ʒ ʂ ʐ ç ʝ x ɣ χ ʁ ħ ʕ h ɦ ɕ ʑ ɬ ɮ ts dz tʃ dʒ tɕ dʑ ʈʂ ɖʐ pf bv tsʰ tʃʰ tɕʰ ʈʂʰ ʋ ɹ ɻ j ɰ l ɭ ʎ ʟ w ɥ ʍ ɫ i y ɨ ʉ ɯ u ɪ ʏ ʊ e ø ɘ ɵ ɤ o ə ɛ œ ɜ ɞ ʌ ɔ æ ɐ a ɶ ɑ ɒ ɚ ɝ";

    /// The real phone inventory and decoder settings, without the ONNX files.
    fn decoder() -> Decoder {
        let mut tokens = vec!["<blk>".to_owned(), "<unk>".to_owned()];
        tokens.extend(PHONES.split(' ').map(str::to_owned));
        let config = serde_json::json!({
            "format": "lyric-align/1",
            "audio": { "sample_rate": 16000, "n_fft": 400, "hop_length": 160, "n_mels": 80,
                       "mel_filters": "mel_filters.f32", "chunk_samples": 480000 },
            "model": { "input": "mel", "mel_frames": 3000, "output": "logits", "frames": 1500,
                       "frame_sec": 0.02, "vocab_size": tokens.len() },
            "decode": { "chunk_sec": 30.0, "overlap_sec": 4.0, "intra_word_blank_penalty": 0.5,
                        "blank_bias": 0.0, "word_onset_vowels": "iyɨʉɯuɪʏʊeøɘɵɤoəɛœɜɞʌɔæɐaɶɑɒɚɝ" },
            "vocab": "vocab.json", "blank_id": 0, "unk_id": 1, "variants": {}
        });
        Decoder::new(&ModelDir {
            dir: PathBuf::new(),
            config: serde_json::from_value(config).unwrap(),
            tokens,
            mel_filters: vec![],
        })
    }

    /// Frame scores of a recording that sings exactly `phones`: 1 s of silence, then each word's
    /// phones 4 frames apiece with 6 blank frames between words, then 1 s of silence.
    fn sung(phones: &[Vec<Vec<u32>>], vocab: usize) -> (Emissions, Vec<f64>) {
        let mut frames: Vec<u32> = vec![0; 50];
        let mut word_starts = Vec::new();
        for w in phones.iter().flatten().filter(|w| !w.is_empty()) {
            word_starts.push(frames.len() as f64 * 0.02);
            for &p in w {
                frames.extend([p; 4]);
            }
            frames.extend([0; 6]);
        }
        frames.extend([0; 50]);
        let mut lp = vec![-12f32; frames.len() * vocab];
        for (t, &p) in frames.iter().enumerate() {
            lp[t * vocab + p as usize] = -0.01;
        }
        (Emissions { frames: frames.len(), vocab, frame_sec: 0.02, log_probs: lp }, word_starts)
    }

    fn word(text: &str, start_ms: u64, bg: bool) -> LyricWord {
        LyricWord { text: text.into(), start_ms, end_ms: start_ms + 300, bg }
    }

    #[test]
    fn stored_lines_keep_every_shown_word_and_time_the_sung_ones() {
        let d = decoder();
        let lyric = Lyrics {
            synced: true,
            offset_ms: 500,
            lines: vec![
                LyricLine {
                    text: "Hello there, my friend!".into(),
                    time_ms: Some(0),
                    ..Default::default()
                },
                LyricLine {
                    text: "we sing (oh yeah)".into(),
                    time_ms: Some(9000),
                    words: Some(vec![
                        word("we ", 9000, false),
                        word("sing ", 9400, false),
                        word("(oh yeah)", 9100, true),
                    ]),
                    ..Default::default()
                },
                LyricLine { text: "♪".into(), time_ms: Some(12000), ..Default::default() },
            ],
            ..Default::default()
        };
        // The same words the alignment reads, to build a recording that sings them.
        let texts: Vec<&str> = lyric.lines.iter().map(|l| l.text.as_str()).collect();
        let lang = SongLang::detect(&texts, None);
        let words: lyric_align::Words = lyric
            .lines
            .iter()
            .map(|l| line_units(l, &lang).timed.into_iter().map(|t| t.1).collect())
            .collect();
        let prepared = d.prepare(&words, &lang);
        let (em, starts) = sung(prepared.phones(), d.vocab.tokens.len());

        let mut different = lyric.clone();
        different.lines[1].words.as_mut().unwrap()[2].start_ms += 100;
        assert!(same_input(&lyric, &different));
        different.lines[1].words.as_mut().unwrap()[2].bg = false;
        assert!(!same_input(&lyric, &different));
        let zones = LineZones::default();
        let stored = align_lines(&d, &em, &lyric, &prepare(&d, &lyric), Some(&zones)).unwrap();
        assert_eq!(stored.len(), 3);
        // Line 1: split words spell the line; every word timed near where it was sung.
        let l0: String = stored[0].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(l0, "Hello there, my friend!");
        // Line 2: the provider's words, background vocal untimed but kept with its offset.
        let l1 = &stored[1].words;
        assert_eq!(
            l1.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            ["we ", "sing ", "(oh yeah)"]
        );
        assert!(l1[2].bg && l1[2].confidence.is_none() && l1[2].start_ms == 9600);
        // Line 3: nothing to sing.
        assert!(
            stored[2].words.is_empty() || stored[2].words.iter().all(|w| w.confidence.is_none())
        );

        let timed: Vec<&StoredWord> =
            stored.iter().flat_map(|l| &l.words).filter(|w| w.confidence.is_some()).collect();
        assert_eq!(timed.len(), starts.len());
        for (w, &truth) in timed.iter().zip(&starts) {
            let err = (w.start_ms as f64 / 1000.0 - truth).abs();
            assert!(err <= 0.06, "{:?} starts at {} ms, sung at {truth} s", w.text, w.start_ms);
            assert!(w.confidence.unwrap() > 0.9);
        }
        assert!(stored[0].confidence.unwrap() > 0.9);

        // Laid back onto the lyric: line times follow the words, the offset is gone.
        let mut shown = lyric.clone();
        assert_eq!(super::super::apply(&mut shown, &stored, super::super::config::Kind::Word), 2);
        assert_eq!(shown.offset_ms, 0);
        assert_eq!(shown.lines[0].time_ms, Some(timed[0].start_ms - 300));
        assert_eq!(shown.lines[1].words.as_ref().unwrap()[2].start_ms, 9600);
        assert_eq!(shown.lines[2].time_ms, shown.lines[1].end_time_ms);
    }
}

#[test]
fn slow_provider_cannot_hold_up_a_ready_candidate() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(Lyrics { provider: "fast".into(), ..Default::default() }).unwrap();
    let deadline = Instant::now();
    assert_eq!(next_answer(&mut rx, deadline).unwrap().provider, "fast");
    assert!(next_answer(&mut rx, deadline).is_none());
    drop(rx);
    assert!(tx.is_closed());
}
