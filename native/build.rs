//! Windows only: the exe's icon (packaging/windows/limusic-native.rc). Without it the window and the
//! taskbar show Windows' blank one. Fork: on every system, the fork's repository.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Fork: the repository whose `native` channel, releases and issues this build uses (CI sets it
    // to the building repository; this fork by default).
    println!("cargo:rerun-if-env-changed=LIMUSIC_REPO");
    let repo = std::env::var("LIMUSIC_REPO").unwrap_or_default();
    let repo = if repo.trim().is_empty() { "Neulus/limusic".to_owned() } else { repo };
    println!("cargo:rustc-env=LIMUSIC_REPO={repo}");
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=packaging/windows/limusic-native.rc");
        println!("cargo:rerun-if-changed=../assets/icons/icon.ico");
        embed_resource::compile(
            "packaging/windows/limusic-native.rc",
            embed_resource::ParamsIncludeDirs(["../assets/icons"]),
        )
        .manifest_optional()
        .unwrap();
    }
}
