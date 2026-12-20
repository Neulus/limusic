//! `model::ensure` against a local stand-in for the Hugging Face server (`HF_ENDPOINT`): first
//! download, the cache, a damaged file, a bad checksum, a missing precision and a config that
//! names a path outside the model folder.

use lyric_align::model::{ensure, ModelSource, Quant};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;
type Hits = Arc<Mutex<Vec<String>>>;

/// A one-request-per-connection HTTP server for `GET /{repo}/resolve/{rev}/{file}`.
fn serve(files: Files, hits: Hits) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let req = String::from_utf8_lossy(&buf);
            let path = req.split_whitespace().nth(1).unwrap_or("").to_owned();
            hits.lock().unwrap().push(path.clone());
            let body = files.lock().unwrap().get(&path).cloned();
            let _ = match body {
                Some(b) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        b.len()
                    );
                    s.write_all(head.as_bytes()).and_then(|_| s.write_all(&b))
                }
                None => s.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                ),
            };
        }
    });
    format!("http://{addr}")
}

fn hex(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}

const REPO: &str = "/owner/aligner/resolve/main";

/// A tiny model: a 3-token vocabulary, real-size filters, one fake "ONNX" file per precision.
fn model_files(onnx: &[u8], vocab_name: &str) -> HashMap<String, Vec<u8>> {
    let tokens = serde_json::json!({ "tokens": ["<blk>", "<unk>", "a"] });
    let config = serde_json::json!({
        "format": "lyric-align/1",
        "audio": { "sample_rate": 16000, "n_fft": 400, "hop_length": 160, "n_mels": 80,
                   "mel_filters": "mel_filters.f32", "chunk_samples": 480000 },
        "model": { "input": "mel", "mel_frames": 3000, "output": "logits", "frames": 1500,
                   "frame_sec": 0.02, "vocab_size": 3 },
        "decode": { "chunk_sec": 30.0, "overlap_sec": 4.0, "intra_word_blank_penalty": 0.5,
                    "blank_bias": 0.0, "word_onset_vowels": "a" },
        "vocab": vocab_name,
        "blank_id": 0,
        "unk_id": 1,
        "variants": { "int8": { "file": "aligner.int8.onnx", "bytes": onnx.len(), "sha256": hex(onnx) } }
    });
    let mut f = HashMap::new();
    f.insert(format!("{REPO}/config.json"), serde_json::to_vec(&config).unwrap());
    f.insert(format!("{REPO}/{vocab_name}"), serde_json::to_vec(&tokens).unwrap());
    f.insert(format!("{REPO}/mel_filters.f32"), vec![0u8; 201 * 80 * 4]);
    f.insert(format!("{REPO}/aligner.int8.onnx"), onnx.to_vec());
    f
}

#[tokio::test]
async fn downloads_caches_repairs_and_refuses() {
    let onnx: Vec<u8> = (0..50_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let files: Files = Arc::new(Mutex::new(model_files(&onnx, "tokens.json")));
    let hits: Hits = Arc::default();
    std::env::set_var("HF_ENDPOINT", serve(files.clone(), hits.clone()));
    let cache = std::env::temp_dir().join(format!("lyric-align-hub-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let client = reqwest::Client::new();
    let source = ModelSource::parse("owner/aligner").unwrap();
    let seen = Arc::new(Mutex::new((0u64, 0u64)));
    let s2 = seen.clone();
    let progress = move |d, t| *s2.lock().unwrap() = (d, t);

    // First use: everything is fetched, the vocabulary under the name config.json gives it.
    let m = ensure(&source, Quant::Int8, &cache, &client, &progress).await.unwrap();
    assert_eq!(m.tokens, ["<blk>", "<unk>", "a"]);
    let path = m.onnx_path(Quant::Int8).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), onnx);
    assert_eq!(*seen.lock().unwrap(), (onnx.len() as u64, onnx.len() as u64));
    assert_eq!(hits.lock().unwrap().len(), 4);

    // Cached: no request at all.
    hits.lock().unwrap().clear();
    ensure(&source, Quant::Int8, &cache, &client, &progress).await.unwrap();
    assert!(hits.lock().unwrap().is_empty());

    // A damaged ONNX file is fetched again, alone.
    std::fs::write(&path, b"truncated").unwrap();
    ensure(&source, Quant::Int8, &cache, &client, &progress).await.unwrap();
    assert_eq!(*hits.lock().unwrap(), [format!("{REPO}/aligner.int8.onnx")]);
    assert_eq!(std::fs::read(&path).unwrap(), onnx);

    // The server sends other bytes than the config's checksum: refused, nothing left behind.
    std::fs::remove_file(&path).unwrap();
    files.lock().unwrap().insert(format!("{REPO}/aligner.int8.onnx"), vec![1u8; onnx.len()]);
    let err = ensure(&source, Quant::Int8, &cache, &client, &progress).await.unwrap_err();
    assert!(err.to_string().contains("checksum"), "{err}");
    assert!(!path.exists() && !path.with_extension("part").exists());

    // A precision the config doesn't list.
    let err = ensure(&source, Quant::Q4, &cache, &client, &progress).await.unwrap_err();
    assert!(err.to_string().contains("q4"), "{err}");

    // A config that names a path outside the model folder is refused before any write.
    let evil = model_files(&onnx, "../escape.json");
    files.lock().unwrap().extend(evil);
    let other = ModelSource::parse("owner/aligner@main").unwrap();
    let cache2 = cache.join("second");
    let err = ensure(&other, Quant::Int8, &cache2, &client, &progress).await.unwrap_err();
    assert!(err.to_string().contains("outside"), "{err}");
    assert!(!cache2.join("owner--aligner").join("escape.json").exists());

    let _ = std::fs::remove_dir_all(&cache);
}
