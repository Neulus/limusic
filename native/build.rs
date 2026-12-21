//! Windows only: the exe's icon (packaging/windows/limusic-native.rc). Without it the window and the
//! taskbar show Windows' blank one. Fork: on every system, the fork's repository and updater key.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Fork: the repository whose `native` channel, releases and issues this build uses (CI sets it
    // to the building repository; this fork by default), and the fork's updater key from
    // `src-tauri/tauri.fork.conf.json`, as `src-tauri/build.rs` exports them for the Tauri app.
    println!("cargo:rerun-if-env-changed=LIMUSIC_REPO");
    let repo = std::env::var("LIMUSIC_REPO").unwrap_or_default();
    let repo = if repo.trim().is_empty() { "Neulus/limusic".to_owned() } else { repo };
    println!("cargo:rustc-env=LIMUSIC_REPO={repo}");
    const FORK_CONF: &str = "../src-tauri/tauri.fork.conf.json";
    println!("cargo:rerun-if-changed={FORK_CONF}");
    // The same plain read as src-tauri/build.rs: the file's one "pubkey" string.
    let conf = std::fs::read_to_string(FORK_CONF).expect("src-tauri/tauri.fork.conf.json");
    let pubkey = conf
        .split("\"pubkey\"")
        .nth(1)
        .and_then(|after| after.split_once(':'))
        .and_then(|(_, v)| v.trim_start().strip_prefix('"'))
        .and_then(|v| v.split('"').next())
        .filter(|k| !k.is_empty())
        .expect("the fork's updater pubkey in tauri.fork.conf.json");
    println!("cargo:rustc-env=LIMUSIC_FORK_PUBKEY={pubkey}");
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=packaging/windows/limusic-native.rc");
        println!("cargo:rerun-if-changed=../src-tauri/icons/icon.ico");
        embed_resource::compile(
            "packaging/windows/limusic-native.rc",
            embed_resource::ParamsIncludeDirs(["../src-tauri/icons"]),
        )
        .manifest_optional()
        .unwrap();
    }
}
