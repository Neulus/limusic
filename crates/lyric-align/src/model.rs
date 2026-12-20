//! The model directory: `config.json`, `vocab.json`, `mel_filters.f32` and one ONNX file per
//! precision. A model is named like a Hugging Face `from_pretrained` argument: a local directory
//! when one exists at that path, else an `owner/name[@revision]` repository, downloaded into a
//! cache directory on first use.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Weight precision of the ONNX graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Quant {
    Fp32,
    /// Encoder in fp16, head in fp32. For graphics cards.
    Fp16,
    /// Dynamic int8 MatMuls. For the processor.
    Int8,
    /// 4-bit block-quantized MatMuls. Smallest; processor and WebGPU.
    Q4,
}

impl Quant {
    pub const ALL: [Quant; 4] = [Quant::Fp32, Quant::Fp16, Quant::Int8, Quant::Q4];

    pub fn key(self) -> &'static str {
        match self {
            Quant::Fp32 => "fp32",
            Quant::Fp16 => "fp16",
            Quant::Int8 => "int8",
            Quant::Q4 => "q4",
        }
    }

    pub fn from_key(key: &str) -> Option<Quant> {
        Quant::ALL.into_iter().find(|q| q.key() == key)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub n_fft: usize,
    pub hop_length: usize,
    pub n_mels: usize,
    pub mel_filters: String,
    pub chunk_samples: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GraphConfig {
    pub input: String,
    pub mel_frames: usize,
    pub output: String,
    pub frames: usize,
    pub frame_sec: f64,
    pub vocab_size: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DecodeConfig {
    pub chunk_sec: f64,
    pub overlap_sec: f64,
    pub intra_word_blank_penalty: f32,
    pub blank_bias: f32,
    pub word_onset_vowels: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VariantFile {
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub format: String,
    pub audio: AudioConfig,
    pub model: GraphConfig,
    pub decode: DecodeConfig,
    pub vocab: String,
    pub blank_id: usize,
    pub unk_id: usize,
    pub variants: BTreeMap<String, VariantFile>,
}

pub const FORMAT: &str = "lyric-align/1";

/// A model directory that has been read and checked.
#[derive(Debug, Clone)]
pub struct ModelDir {
    pub dir: PathBuf,
    pub config: Config,
    /// `tokens[id]`: `<blk>`, `<unk>`, then the phones.
    pub tokens: Vec<String>,
    /// `(n_fft / 2 + 1) × n_mels`, row-major.
    pub mel_filters: Vec<f32>,
}

impl ModelDir {
    pub fn open(dir: &Path) -> Result<ModelDir> {
        let config: Config = serde_json::from_slice(
            &std::fs::read(dir.join("config.json")).context("reading config.json")?,
        )
        .context("parsing config.json")?;
        if config.format != FORMAT {
            bail!("unsupported model format {:?}", config.format);
        }
        #[derive(Deserialize)]
        struct Vocab {
            tokens: Vec<String>,
        }
        let vocab: Vocab = serde_json::from_slice(
            &std::fs::read(dir.join(&config.vocab)).context("reading the vocabulary")?,
        )
        .context("parsing the vocabulary")?;
        if vocab.tokens.len() != config.model.vocab_size
            || vocab.tokens.get(config.blank_id).map(String::as_str) != Some("<blk>")
            || vocab.tokens.get(config.unk_id).map(String::as_str) != Some("<unk>")
        {
            bail!("the vocabulary does not match config.json");
        }
        let raw = std::fs::read(dir.join(&config.audio.mel_filters))
            .context("reading the mel filters")?;
        let bins = config.audio.n_fft / 2 + 1;
        if raw.len() != bins * config.audio.n_mels * 4 {
            bail!(
                "mel filters are {} bytes, expected {}",
                raw.len(),
                bins * config.audio.n_mels * 4
            );
        }
        let mel_filters = raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        Ok(ModelDir { dir: dir.to_path_buf(), config, tokens: vocab.tokens, mel_filters })
    }

    /// Precisions this directory lists, whether or not their file is present yet.
    pub fn listed(&self) -> Vec<Quant> {
        Quant::ALL.into_iter().filter(|q| self.config.variants.contains_key(q.key())).collect()
    }

    pub fn variant(&self, quant: Quant) -> Result<&VariantFile> {
        self.config
            .variants
            .get(quant.key())
            .with_context(|| format!("this model has no {} variant", quant.key()))
    }

    /// The ONNX file of `quant`, which must exist.
    pub fn onnx_path(&self, quant: Quant) -> Result<PathBuf> {
        let path = self.dir.join(&self.variant(quant)?.file);
        if !path.is_file() {
            bail!("{} is missing", path.display());
        }
        Ok(path)
    }
}

/// Where a model comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSource {
    Dir(PathBuf),
    Hub { repo: String, revision: String },
}

impl ModelSource {
    /// A directory when `spec` names one, else `owner/name` or `owner/name@revision` (revision
    /// defaults to `main`). When both match, the directory wins.
    pub fn parse(spec: &str) -> Result<ModelSource> {
        let spec = spec.trim();
        if spec.is_empty() {
            bail!("no model given");
        }
        let path = Path::new(spec);
        if path.is_dir() {
            return Ok(ModelSource::Dir(path.to_path_buf()));
        }
        let (repo, revision) = match spec.split_once('@') {
            Some((r, rev)) => (r, rev),
            None => (spec, "main"),
        };
        let valid = |s: &str| {
            !s.is_empty()
                && !s.starts_with(['.', '-'])
                && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        match repo.split_once('/') {
            Some((owner, name))
                if valid(owner) && valid(name) && !name.contains('/') && valid(revision) =>
            {
                Ok(ModelSource::Hub { repo: repo.to_owned(), revision: revision.to_owned() })
            }
            _ => bail!("{spec:?} is neither a directory nor a Hugging Face owner/name"),
        }
    }

    /// The directory this source lives in once downloaded (`cache_root/owner--name/revision`).
    pub fn local_dir(&self, cache_root: &Path) -> PathBuf {
        match self {
            ModelSource::Dir(d) => d.clone(),
            ModelSource::Hub { repo, revision } => {
                cache_root.join(repo.replace('/', "--")).join(revision)
            }
        }
    }
}

/// The Hugging Face server: `HF_ENDPOINT` when set (as `huggingface_hub` reads it: a mirror, or a
/// local server in tests), else huggingface.co.
fn hub_endpoint() -> String {
    std::env::var("HF_ENDPOINT")
        .ok()
        .map(|e| e.trim().trim_end_matches('/').to_owned())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "https://huggingface.co".into())
}

/// Bytes done and total of a download, for a progress bar.
pub type Progress<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

/// Makes `quant` of `source` available and opens it. A directory is only opened; a repository is
/// fetched into the cache (`config.json`, the vocabulary and filter files it names, then the one
/// ONNX file, checked against the SHA-256 the config lists) unless it is already there. A cached
/// revision is not looked at again: name a revision (`owner/name@<commit>`) to pin one, or delete
/// its cache folder to fetch a moved branch anew.
pub async fn ensure(
    source: &ModelSource,
    quant: Quant,
    cache_root: &Path,
    client: &reqwest::Client,
    progress: Progress<'_>,
) -> Result<ModelDir> {
    let dir = source.local_dir(cache_root);
    let ModelSource::Hub { repo, revision } = source else {
        let model = ModelDir::open(&dir)?;
        model.onnx_path(quant)?;
        return Ok(model);
    };
    tokio::fs::create_dir_all(&dir).await?;
    let base = format!("{}/{repo}/resolve/{revision}", hub_endpoint());
    let url = |file: &str| format!("{base}/{file}");
    let config_path = dir.join("config.json");
    if !config_path.is_file() {
        download(client, &url("config.json"), &config_path, None, &|_, _| {}).await?;
    }
    let config: Config = serde_json::from_slice(&tokio::fs::read(&config_path).await?)
        .context("parsing the downloaded config.json")?;
    for file in [&config.vocab, &config.audio.mel_filters] {
        if !plain_name(file) {
            bail!("config.json names a file outside the model folder: {file:?}");
        }
        let dest = dir.join(file);
        if !dest.is_file() {
            download(client, &url(file), &dest, None, &|_, _| {}).await?;
        }
    }
    let model = ModelDir::open(&dir)?;
    let v = model.variant(quant)?.clone();
    if !plain_name(&v.file) {
        bail!("config.json names a file outside the model folder: {:?}", v.file);
    }
    let dest = dir.join(&v.file);
    if !(dest.is_file() && file_sha256(&dest).await? == v.sha256) {
        download(client, &url(&v.file), &dest, Some((&v.sha256, v.bytes)), progress).await?;
    }
    Ok(model)
}

/// A file name with no path in it: a downloaded config can't make us write elsewhere.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && !name.starts_with('.')
}

async fn file_sha256(path: &Path) -> Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<String> {
        let mut f = std::fs::File::open(&path)?;
        let mut h = Sha256::new();
        std::io::copy(&mut f, &mut h)?;
        Ok(format!("{:x}", h.finalize()))
    })
    .await?
}

/// Streams `url` into `dest` through a `.part` file, checking size and SHA-256 when given.
async fn download(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expect: Option<(&str, u64)>,
    progress: Progress<'_>,
) -> Result<()> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let resp = client.get(url).send().await?.error_for_status()?;
    let total = expect.map(|e| e.1).or(resp.content_length()).unwrap_or(0);
    let part = dest.with_extension("part");
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        progress(done, total);
    }
    file.flush().await?;
    drop(file);
    if let Some((sha, bytes)) = expect {
        let got = format!("{:x}", hasher.finalize());
        if done != bytes || got != sha {
            let _ = tokio::fs::remove_file(&part).await;
            bail!("downloaded file does not match its checksum");
        }
    }
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_wins_over_a_repo_shaped_name() {
        let tmp = std::env::temp_dir().join("lyric-align-model-test/owner/name");
        std::fs::create_dir_all(&tmp).unwrap();
        let spec = tmp.to_str().unwrap();
        assert_eq!(ModelSource::parse(spec).unwrap(), ModelSource::Dir(tmp.clone()));
        std::fs::remove_dir_all(std::env::temp_dir().join("lyric-align-model-test")).unwrap();
    }

    #[test]
    fn repo_names_and_revisions_parse() {
        assert_eq!(
            ModelSource::parse("neulus/affogato").unwrap(),
            ModelSource::Hub { repo: "neulus/affogato".into(), revision: "main".into() }
        );
        assert_eq!(
            ModelSource::parse("neulus/aligner@v1.0").unwrap(),
            ModelSource::Hub { repo: "neulus/aligner".into(), revision: "v1.0".into() }
        );
        for bad in ["", "noslash", "a/b/c", "../x", "/abs/missing/dir", "a/b@", "own er/x"] {
            assert!(ModelSource::parse(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn hub_models_cache_under_owner_and_revision() {
        let s = ModelSource::parse("o/n@r").unwrap();
        assert_eq!(s.local_dir(Path::new("/c")), Path::new("/c/o--n/r"));
    }
}
