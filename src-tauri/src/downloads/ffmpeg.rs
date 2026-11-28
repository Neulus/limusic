//! Fork: optional `ffmpeg` discovery and remux/transcode helper for Opus, MP3, and FLAC output.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::config::AudioFormat;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FfmpegInfo {
    pub available: bool,
    pub path: Option<String>,
    pub version: Option<String>,
}

/// Find `ffmpeg` (custom path first, then `PATH`, then common OS install locations).
pub fn resolve_binary(custom: &str) -> Option<PathBuf> {
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return Some(p);
        }
        return None;
    }

    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    // macOS GUI apps launched from Finder often don't inherit Homebrew's PATH.
    #[cfg(target_os = "macos")]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }

    #[cfg(target_os = "linux")]
    for dir in ["/usr/bin", "/usr/local/bin", "/snap/bin"] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }

    None
}

/// Probe `ffmpeg -version` for UI status reporting.
pub async fn probe(custom: &str) -> FfmpegInfo {
    let Some(bin) = resolve_binary(custom) else {
        return FfmpegInfo { available: false, path: None, version: None };
    };
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("-version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match cmd.output().await {
        Ok(out) if out.status.success() => {
            let first = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            let version = first
                .strip_prefix("ffmpeg version ")
                .and_then(|s| s.split_whitespace().next())
                .map(str::to_owned)
                .or_else(|| (!first.is_empty()).then_some(first));
            FfmpegInfo {
                available: true,
                path: Some(bin.to_string_lossy().into_owned()),
                version,
            }
        }
        _ => FfmpegInfo { available: false, path: None, version: None },
    }
}

/// Remux or transcode `input` into `output` according to `format`.
pub async fn convert(
    bin: &Path,
    input: &Path,
    output: &Path,
    format: AudioFormat,
    input_mime: &str,
    mp3_bitrate_kbps: u32,
) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("-y")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(input)
        .arg("-vn");

    match format {
        AudioFormat::Opus => {
            if input_mime.contains("opus") {
                // Lossless remux from WebM Opus to standard Ogg Opus (milliseconds, zero quality loss).
                cmd.args(["-c:a", "copy"]);
            } else {
                cmd.args(["-c:a", "libopus", "-b:a", "192k"]);
            }
        }
        AudioFormat::Mp3 => {
            let br = format!("{mp3_bitrate_kbps}k");
            cmd.args(["-c:a", "libmp3lame", "-b:a", &br, "-id3v2_version", "3"]);
        }
        AudioFormat::Flac => {
            cmd.args(["-c:a", "flac"]);
        }
        AudioFormat::M4a => {
            if input_mime.contains("mp4a") {
                cmd.args(["-c:a", "copy", "-movflags", "+faststart"]);
            } else {
                cmd.args(["-c:a", "aac", "-b:a", "256k", "-movflags", "+faststart"]);
            }
        }
        AudioFormat::BestOriginal => {
            cmd.args(["-c:a", "copy"]);
        }
    }

    cmd.arg(output);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    let out = cmd.output().await.map_err(|e| format!("failed to run ffmpeg: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("ffmpeg exited with status {}", out.status)
        } else {
            format!("ffmpeg failed: {stderr}")
        });
    }
    Ok(())
}
