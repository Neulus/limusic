//! The acoustic model: 16 kHz mono audio in, 50 Hz phone log-probabilities out.

use crate::mel::LogMel;
use crate::model::{ModelDir, Quant};
use anyhow::{anyhow, bail, Result};
use karaoke::mdx::Device;
use karaoke::runtime::RuntimeReady;
use std::path::PathBuf;

/// Where and how to run the model.
#[derive(Debug, Clone)]
pub struct EngineOptions {
    pub quant: Quant,
    pub device: Device,
    /// Processor threads for the CPU provider; `None` lets ONNX Runtime decide.
    pub intra_threads: Option<usize>,
    /// CoreML keeps its compiled model here, so later loads reuse it. Required for CoreML.
    pub coreml_cache_dir: Option<PathBuf>,
    /// The WebGPU plugin library (absolute) for `Device::WebGpu`, when it is not the one karaoke's
    /// runtime registered (Linux x86_64 only): e.g. the macOS build, Dawn over Metal.
    pub webgpu_plugin: Option<PathBuf>,
}

/// Frame log-probabilities of a whole recording: `frames × vocab`, row-major, 20 ms per frame.
#[derive(Debug, Clone)]
pub struct Emissions {
    pub frames: usize,
    pub vocab: usize,
    pub frame_sec: f64,
    pub log_probs: Vec<f32>,
}

impl Emissions {
    #[inline]
    pub fn row(&self, t: usize) -> &[f32] {
        &self.log_probs[t * self.vocab..(t + 1) * self.vocab]
    }

    /// Little-endian f32 bytes for caching, with the shape in front.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.log_probs.len() * 4);
        out.extend_from_slice(&(self.frames as u32).to_le_bytes());
        out.extend_from_slice(&(self.vocab as u32).to_le_bytes());
        out.extend_from_slice(&self.frame_sec.to_le_bytes());
        for v in &self.log_probs {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn from_bytes(b: &[u8]) -> Result<Emissions> {
        if b.len() < 16 {
            bail!("truncated emissions");
        }
        let frames = u32::from_le_bytes(b[0..4].try_into()?) as usize;
        let vocab = u32::from_le_bytes(b[4..8].try_into()?) as usize;
        let frame_sec = f64::from_le_bytes(b[8..16].try_into()?);
        let body = &b[16..];
        if body.len() != frames * vocab * 4 {
            bail!("emissions size mismatch");
        }
        let log_probs = body.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        Ok(Emissions { frames, vocab, frame_sec, log_probs })
    }
}

pub struct Engine {
    session: ort::session::Session,
    mel: LogMel,
    pub model: ModelDir,
    pub options: EngineOptions,
}

fn ort_err<E: std::fmt::Display>(e: E) -> anyhow::Error {
    anyhow!("{e}")
}

/// Stops ONNX Runtime logging, for the process's last moments. At exit the WebGPU plugin reports
/// its device lost through ort's `tracing` bridge after the main thread's thread-locals are gone;
/// the panic that raises cannot unwind out of the C callback and aborts the process (exit code
/// 134). Taking a [`RuntimeReady`] means this never loads the runtime itself.
pub fn silence_runtime_logs(_rt: RuntimeReady) {
    if let Ok(env) = ort::environment::Environment::current() {
        env.set_log_level(ort::logging::LogLevel::Fatal);
    }
}

impl Engine {
    /// `RuntimeReady` proves ONNX Runtime is loaded (karaoke's runtime, see `karaoke::runtime`).
    pub fn load(rt: RuntimeReady, model: ModelDir, options: EngineOptions) -> Result<Engine> {
        let path = model.onnx_path(options.quant)?;
        let mut builder = ort::session::Session::builder().map_err(ort_err)?;
        if let Some(n) = options.intra_threads {
            builder = builder.with_intra_threads(n).map_err(ort_err)?;
        }
        match options.device {
            Device::Cpu => {}
            Device::DirectMl { device_id } => {
                #[cfg(not(windows))]
                {
                    let _ = device_id;
                    bail!("DirectML is only available on Windows");
                }
                #[cfg(windows)]
                {
                    if !rt.directml() {
                        bail!("DirectML is not available in this runtime");
                    }
                    builder = builder
                        .with_memory_pattern(false)
                        .map_err(ort_err)?
                        .with_parallel_execution(false)
                        .map_err(ort_err)?
                        .with_execution_providers([ort::ep::DirectML::default()
                            .with_device_id(device_id)
                            .build()
                            .error_on_failure()])
                        .map_err(ort_err)?;
                }
            }
            Device::CoreMl => {
                #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                {
                    bail!("CoreML is only available on Apple Silicon");
                }
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    use ort::ep::coreml::{ComputeUnits, ModelFormat};
                    if !rt.coreml() {
                        bail!("CoreML is not available in this runtime");
                    }
                    let cache = options
                        .coreml_cache_dir
                        .as_ref()
                        .ok_or_else(|| anyhow!("CoreML needs a model cache directory"))?;
                    std::fs::create_dir_all(cache)?;
                    // CPU and GPU only. With the Neural Engine allowed, CoreML recompiles this
                    // model on every load, cache or not.
                    builder = builder
                        .with_execution_providers([ort::ep::CoreML::default()
                            .with_compute_units(ComputeUnits::CPUAndGPU)
                            .with_model_format(ModelFormat::MLProgram)
                            .with_static_input_shapes(true)
                            .with_model_cache_dir(cache.to_string_lossy())
                            .build()
                            .error_on_failure()])
                        .map_err(ort_err)?;
                }
            }
            Device::WebGpu => {
                let plugin = match options.webgpu_plugin.as_deref() {
                    Some(p) => p,
                    None if rt.webgpu() => karaoke::runtime::webgpu_plugin_path()
                        .ok_or_else(|| anyhow!("the WebGPU plugin path is not set"))?,
                    None => bail!("the WebGPU plugin is not available in this runtime"),
                };
                builder = builder
                    .with_memory_pattern(false)
                    .map_err(ort_err)?
                    .with_parallel_execution(false)
                    .map_err(ort_err)?;
                builder = karaoke::webgpu::attach(builder, plugin)?;
            }
        }
        let session = builder.commit_from_file(&path).map_err(ort_err)?;
        #[cfg(windows)]
        if matches!(options.device, Device::DirectMl { .. }) {
            karaoke::runtime::check_directml_module().map_err(|e| anyhow!(e))?;
        }
        #[cfg(not(windows))]
        let _ = rt;
        let a = &model.config.audio;
        let mel = LogMel::new(
            a.n_fft,
            a.hop_length,
            a.n_mels,
            a.chunk_samples,
            model.config.model.mel_frames,
            &model.mel_filters,
        );
        Ok(Engine { session, mel, model, options })
    }

    /// Phone log-probabilities of `samples` (16 kHz mono): 30 s chunks with the configured overlap,
    /// each chunk keeping the frames nearest its own centre.
    /// `cancel` is checked between chunks.
    pub fn emissions(
        &mut self,
        samples: &[f32],
        cancel: &std::sync::atomic::AtomicBool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Emissions> {
        let cfg = &self.model.config;
        let sr = cfg.audio.sample_rate as f64;
        let frame_sec = cfg.model.frame_sec;
        let vocab = cfg.model.vocab_size;
        let n_mels = cfg.audio.n_mels;
        let mel_frames = cfg.model.mel_frames;
        let chunk_frames = cfg.model.frames;
        let chunk = (cfg.decode.chunk_sec * sr).round() as usize;
        let step = chunk - (cfg.decode.overlap_sec * sr).round() as usize;
        let half_overlap = ((cfg.decode.overlap_sec / 2.0) / frame_sec).round() as usize;
        let samples_per_frame = sr * frame_sec;

        let mut starts = vec![0usize];
        while starts.last().unwrap() + chunk < samples.len() {
            starts.push(starts.last().unwrap() + step);
        }
        let total = ((samples.len() as f64 / samples_per_frame).ceil() as usize).max(1);
        let mut out = vec![0f32; total * vocab];
        let mut filled = vec![false; total];
        let input = cfg.model.input.clone();
        // One chunk of lookahead: build features on the CPU while ORT consumes the
        // previous buffer. Keep the session on its owning thread (notably for WebGPU).
        let mel = &self.mel;
        let session = &mut self.session;
        let mut mel_time = std::time::Duration::ZERO;
        let mut ort_time = std::time::Duration::ZERO;
        let start = std::time::Instant::now();
        std::thread::scope(|scope| -> Result<()> {
            let (ready_tx, ready) = std::sync::mpsc::sync_channel(1);
            let (recycle, free) = std::sync::mpsc::sync_channel(2);
            for _ in 0..starts.len().min(2) {
                recycle.send(vec![0f32; mel_frames * n_mels]).unwrap();
            }
            let offsets = &starts;
            scope.spawn(move || {
                for &st in offsets {
                    let Ok(mut buf) = free.recv() else { break };
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let now = std::time::Instant::now();
                    mel.compute(&samples[st..(st + chunk).min(samples.len())], &mut buf);
                    if ready_tx.send((buf, now.elapsed())).is_err() {
                        break;
                    }
                }
            });
            for (i, &st) in starts.iter().enumerate() {
                let (buf, elapsed) = ready.recv().map_err(|_| anyhow!("cancelled"))?;
                mel_time += elapsed;
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    bail!("cancelled");
                }
                let seg = &samples[st..(st + chunk).min(samples.len())];
                let tensor = ort::value::TensorRef::from_array_view((
                    [1usize, mel_frames, n_mels],
                    buf.as_slice(),
                ))
                .map_err(ort_err)?;
                let now = std::time::Instant::now();
                let outputs =
                    session.run(ort::inputs! { input.as_str() => tensor }).map_err(ort_err)?;
                let (_, logits) = outputs[0].try_extract_tensor::<f32>().map_err(ort_err)?;
                ort_time += now.elapsed();
                if logits.len() != chunk_frames * vocab {
                    bail!(
                        "model returned {} values, expected {}",
                        logits.len(),
                        chunk_frames * vocab
                    );
                }
                // Valid encoder frames of this chunk: ceil(len / hop) mel frames, two per encoder frame.
                let n_mel = mel_frames.min(seg.len().div_ceil(cfg.audio.hop_length));
                let valid = n_mel.div_ceil(2).clamp(1, chunk_frames);
                let st_frame = (st as f64 / samples_per_frame).round() as usize;
                let keep_l = if i == 0 { 0 } else { half_overlap };
                let keep_r = if i + 1 == starts.len() {
                    valid
                } else {
                    valid.min(chunk_frames - half_overlap)
                };
                if keep_r > keep_l {
                    let g0 = st_frame + keep_l;
                    let g1 = total.min(st_frame + keep_r);
                    for g in g0..g1 {
                        let src = &logits[(keep_l + g - g0) * vocab..(keep_l + g - g0 + 1) * vocab];
                        log_softmax_into(src, &mut out[g * vocab..(g + 1) * vocab]);
                        filled[g] = true;
                    }
                }
                drop(outputs);
                let _ = recycle.send(buf);
                progress(i + 1, starts.len());
            }
            Ok(())
        })?;
        tracing::info!(target: "app_lib::align", chunks = starts.len(), device = ?self.options.device,
            mel_ms = mel_time.as_millis() as u64, ort_ms = ort_time.as_millis() as u64,
            wall_ms = start.elapsed().as_millis() as u64, "CTC inference");
        if let Some(last) = filled.iter().rposition(|&f| f) {
            for g in last + 1..total {
                out.copy_within(last * vocab..(last + 1) * vocab, g * vocab);
            }
        }
        Ok(Emissions { frames: total, vocab, frame_sec, log_probs: out })
    }
}

fn log_softmax_into(src: &[f32], dst: &mut [f32]) {
    let max = src.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let lse = max + src.iter().map(|&v| (v - max).exp()).sum::<f32>().ln();
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = s - lse;
    }
}
