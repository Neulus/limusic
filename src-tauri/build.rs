fn main() {
    // Last.fm API credentials live in a gitignored `lastfm.keys` next to this file (the repo is
    // public — they must never be tracked). Format: `LIMUSIC_LASTFM_API_KEY=…` and
    // `LIMUSIC_LASTFM_API_SECRET=…`, one per line. Exported as compile-time env for `option_env!`
    // in lastfm.rs; missing file just means the scrobbler reports "not configured".
    println!("cargo:rerun-if-changed=lastfm.keys");
    if let Ok(keys) = std::fs::read_to_string("lastfm.keys") {
        for line in keys.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                if k == "LIMUSIC_LASTFM_API_KEY" || k == "LIMUSIC_LASTFM_API_SECRET" {
                    println!("cargo:rustc-env={k}={v}");
                }
            }
        }
    }
    // tauri-build watches tauri.conf.json but not the icons it embeds, so editing a PNG here
    // leaves `generate_context!` emitting the old `default_window_icon` (window, tray, taskbar).
    println!("cargo:rerun-if-changed=icons");
    // Fork: the target triple finds a debug build's AI sidecar; LIMUSIC_REPO is the repository whose
    // releases the updater and release notes read (CI sets it to the building repo; defaults to
    // this fork so local builds match CI). Also export the fork's updater pubkey from
    // `tauri.fork.conf.json` so dev/local builds without `--config tauri.fork.conf.json` still
    // verify against the same key.
    println!("cargo:rustc-env=LIMUSIC_TARGET_TRIPLE={}", std::env::var("TARGET").unwrap());
    println!("cargo:rerun-if-env-changed=LIMUSIC_TRANSLATION_CACHE_URL");
    println!("cargo:rerun-if-env-changed=LIMUSIC_REPO");
    println!("cargo:rerun-if-changed=tauri.fork.conf.json");
    let repo = std::env::var("LIMUSIC_REPO").unwrap_or_default();
    let repo = if repo.trim().is_empty() { "Neulus/limusic".to_owned() } else { repo };
    println!("cargo:rustc-env=LIMUSIC_REPO={repo}");
    let fork_pubkey = std::fs::read_to_string("tauri.fork.conf.json")
        .ok()
        .and_then(|s| {
            let after = s.split("\"pubkey\"").nth(1)?;
            let after_colon = after.split(':').nth(1)?.trim_start();
            let rest = after_colon.strip_prefix('"')?;
            Some(rest.split('"').next()?.to_owned())
        })
        .unwrap_or_default();
    println!("cargo:rustc-env=LIMUSIC_FORK_PUBKEY={fork_pubkey}");

    // `tauri-build` links its app manifest into binaries only, so the lib test binary binds
    // comctl32 v5, which lacks `TaskDialogIndirect`, and dies at load with
    // STATUS_ENTRYPOINT_NOT_FOUND (0xC0000139). Link the manifest into every target instead.
    // `/MANIFEST:*` is link.exe syntax, so msvc only. Keep the file identical to tauri-build's
    // default; the shipped exe uses it too.
    let mut attributes = tauri_build::Attributes::new();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rerun-if-changed=windows-app-manifest.xml");
        let manifest =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("windows-app-manifest.xml");
        attributes = attributes
            .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    }
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
