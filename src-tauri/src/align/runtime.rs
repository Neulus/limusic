//! Fork: ONNX Runtime for the aligner. It is karaoke's (`karaoke_runtime::ensure`, same folder,
//! same pinned files): one runtime per process. Upstream only downloads it together with a
//! karaoke model, so this fetches the runtime alone into the same folder when it is missing.
//!
//! On Apple Silicon the aligner's graphics-card path is the WebGPU plugin (Dawn over Metal),
//! fetched into the aligner's own folder; CoreML, which compiles the model on load, is the
//! fallback.

use karaoke::runtime::{RuntimeReady, Unavailable};
use karaoke::runtime_pkg::{self, ArchiveKind, Part};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

/// The runtime, downloading it first if it isn't installed. Blocking: run on the worker thread.
pub fn ensure(
    app: &AppHandle,
    cancel: &karaoke::download::Cancel,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<RuntimeReady, String> {
    match crate::karaoke_runtime::ensure(app) {
        Ok(rt) => return Ok(rt),
        Err(Unavailable::NotInstalled(_) | Unavailable::Corrupt(_)) => {}
        Err(e) => return Err(e.to_string()),
    }
    let pkg = runtime_pkg::current().ok_or("ONNX Runtime is not available for this platform")?;
    install(pkg.parts, &runtime_dir(app), cancel, progress)?;
    crate::karaoke_runtime::ensure(app).map_err(|e| e.to_string())
}

fn runtime_dir(app: &AppHandle) -> PathBuf {
    app.state::<Arc<crate::karaoke_model::ModelManager>>().runtime_dir().to_path_buf()
}

/// Whether the runtime files are in place (cheap: sizes, no hashing).
pub fn present(app: &AppHandle) -> bool {
    runtime_pkg::current().is_some_and(|pkg| runtime_pkg::present_cheap(pkg, &runtime_dir(app)))
}

/// The WebGPU plugin from the PyPI wheel (the build karaoke pins for Linux, 0.5.0, in its
/// universal macOS form); only the library is extracted and checked.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
static WEBGPU_MACOS: [Part; 1] = [Part {
    name: "webgpu-ep",
    url: "https://files.pythonhosted.org/packages/2c/c3/e047d38981e7d6f198f92b488e2c9cd12e45c73017ec851996ea69778922/onnxruntime_ep_webgpu-0.5.0-py3-none-macosx_14_0_universal2.whl",
    archive_size: 4864395,
    archive_sha256: "c9a757c7afaf114fde86993420810ff616e2d3046d42ae419bb0c8b9ebcf57fb",
    fetch_size: 4864395,
    kind: ArchiveKind::Zip,
    hosts: runtime_pkg::PYPI_HOSTS,
    files: &[
        runtime_pkg::PartFile {
            entry: "onnxruntime_ep_webgpu/libonnxruntime_providers_webgpu.dylib",
            dest: "libonnxruntime_providers_webgpu.dylib",
            size: 14411424,
            sha256: "796e02f9bc1d96c3a163f27a139b7a9358dd40ba850fd3788134960db28994ab",
            optional: false,
        },
        runtime_pkg::PartFile {
            entry: "onnxruntime_ep_webgpu-0.5.0.dist-info/licenses/LICENSE",
            dest: "LICENSE",
            size: 0,
            sha256: "",
            optional: true,
        },
        runtime_pkg::PartFile {
            entry: "onnxruntime_ep_webgpu-0.5.0.dist-info/licenses/ThirdPartyNotices.txt",
            dest: "ThirdPartyNotices.txt",
            size: 0,
            sha256: "",
            optional: true,
        },
    ],
}];

/// The WebGPU plugin the aligner brings itself, downloaded into `dir` if needed. `None` where
/// there is none to bring (Linux x86_64 uses karaoke's; Windows uses DirectML).
pub fn webgpu_plugin(
    dir: &Path,
    cancel: &karaoke::download::Cancel,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Option<PathBuf>, String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let dir = dir.join("webgpu-ep-0.5.0");
        install(&WEBGPU_MACOS, &dir, cancel, progress)?;
        let lib = dir.join(WEBGPU_MACOS[0].files[0].dest);
        return Ok(lib.is_file().then_some(lib));
    }
    #[allow(unreachable_code)]
    {
        let _ = (dir, cancel, progress);
        Ok(None)
    }
}

/// Fetches and extracts every part of `parts` not already in `dir` (sizes checked; every pinned
/// file's SHA-256 is checked on extraction).
fn install(
    parts: &[Part],
    dir: &Path,
    cancel: &karaoke::download::Cancel,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let parent = dir.parent().ok_or("bad folder")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let total: u64 = parts.iter().map(|p| p.fetch_size).sum();
    let client = crate::http::client();
    let timeouts = karaoke::download::Timeouts::default;
    let sanitize = |e: &dyn std::fmt::Display| karaoke::sanitize_error(&e.to_string());
    let mut done = 0u64;
    for part in parts {
        let installed = part
            .files
            .iter()
            .filter(|f| !f.sha256.is_empty() && !f.optional)
            .all(|f| dir.join(f.dest).metadata().map(|m| m.len() == f.size).unwrap_or(false));
        if installed {
            done += part.fetch_size;
            continue;
        }
        let base = done;
        match part.kind {
            ArchiveKind::Tgz | ArchiveKind::Zip => {
                let ext = if part.kind == ArchiveKind::Tgz { "tgz" } else { "zip" };
                let stem = dir.file_name().map_or_else(|| "part".into(), |n| n.to_string_lossy());
                let archive = parent.join(format!("{stem}-{}.{ext}", part.name));
                let part_file = archive.with_extension(format!("{ext}.part"));
                let src = karaoke::download::Source {
                    url: part.url,
                    size: part.archive_size,
                    sha256: part.archive_sha256,
                    hosts: part.hosts,
                    https_only: true,
                };
                tauri::async_runtime::block_on(karaoke::download::fetch(
                    client,
                    &src,
                    &part_file,
                    &archive,
                    timeouts(),
                    cancel,
                    |n| progress(base + n, total),
                ))
                .map_err(|e| sanitize(&e))?;
                let r = runtime_pkg::extract_part(part, &archive, dir);
                let _ = std::fs::remove_file(&archive);
                r.map_err(|e| sanitize(&e))?;
            }
            ArchiveKind::ZipRange => {
                let mut got = 0u64;
                let (len, tail) = tauri::async_runtime::block_on(karaoke::download::fetch_tail(
                    client,
                    part.url,
                    part.hosts,
                    true,
                    runtime_pkg::REMOTE_ZIP_TAIL,
                    timeouts(),
                    cancel,
                    &mut |n| progress(base + n, total),
                ))
                .map_err(|e| sanitize(&e))?;
                got += tail.len() as u64;
                let mut fetch = |start: u64, end: u64| -> Result<Vec<u8>, Unavailable> {
                    let bytes = tauri::async_runtime::block_on(karaoke::download::fetch_range(
                        client,
                        part.url,
                        part.hosts,
                        true,
                        start,
                        end,
                        timeouts(),
                        cancel,
                        &mut |_| {},
                    ))
                    .map_err(|e| Unavailable::LoadFailed(sanitize(&e)))?;
                    got += bytes.len() as u64;
                    progress((base + got).min(total), total);
                    Ok(bytes)
                };
                runtime_pkg::extract_remote_zip(part, len, &tail, dir, &mut fetch)
                    .map_err(|e| sanitize(&e))?;
            }
        }
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        done += part.fetch_size;
        progress(done.min(total), total);
        tracing::info!(target: "app_lib::align", part = part.name, "runtime part installed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Downloads the pinned plugin for this platform into a scratch folder and checks it, then
    /// that a second call finds it without the network. Network: run with `--ignored`.
    #[test]
    #[ignore]
    fn the_pinned_webgpu_plugin_downloads_and_verifies() {
        let dir = std::env::temp_dir().join("limusic-align-webgpu-test");
        let _ = std::fs::remove_dir_all(&dir);
        let cancel = karaoke::download::Cancel::new();
        let mut last = (0, 0);
        let got = webgpu_plugin(&dir, &cancel, &mut |d, t| last = (d, t)).unwrap();
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            let lib = got.expect("a plugin on Apple Silicon");
            assert!(lib.is_absolute() && lib.is_file());
            assert_eq!(last.0, last.1);
            let again =
                webgpu_plugin(&dir, &cancel, &mut |_, _| panic!("downloaded twice")).unwrap();
            assert_eq!(again, Some(lib));
        } else {
            assert!(got.is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
