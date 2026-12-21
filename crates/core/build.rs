fn main() {
    // Fork: the AI sidecar's file name in `src-tauri/binaries/` (ai/sidecar.rs, debug builds).
    println!("cargo:rustc-env=LIMUSIC_TARGET_TRIPLE={}", std::env::var("TARGET").unwrap());
    // Last.fm API credentials live in a gitignored `src-tauri/lastfm.keys` (the repo is public, they
    // must never be tracked; the release workflows write the file there from secrets). Format:
    // `LIMUSIC_LASTFM_API_KEY=…` and `LIMUSIC_LASTFM_API_SECRET=…`, one per line. Exported as
    // compile-time env for `option_env!` in lastfm.rs; a missing file just means the scrobbler
    // reports "not configured".
    const KEYS: &str = "../../src-tauri/lastfm.keys";
    println!("cargo:rerun-if-changed={KEYS}");
    if let Ok(keys) = std::fs::read_to_string(KEYS) {
        for line in keys.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                if k == "LIMUSIC_LASTFM_API_KEY" || k == "LIMUSIC_LASTFM_API_SECRET" {
                    println!("cargo:rustc-env={k}={v}");
                }
            }
        }
    }
}
