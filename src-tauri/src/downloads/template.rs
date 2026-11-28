//! Fork: configurable folder & filename template renderer with cross-platform sanitization.

use std::path::{Path, PathBuf};

use super::config::ConflictPolicy;

/// Max Unicode characters per path component so paths stay safe on Windows/macOS/Linux.
const MAX_COMPONENT_CHARS: usize = 120;

/// Metadata values available to path templates.
#[derive(Debug, Clone, Default)]
pub struct TemplateContext {
    pub video_id: String,
    pub title: String,
    pub artists: String,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<String>,
    pub playlist: Option<String>,
}

impl TemplateContext {
    /// Sample context used by the Settings live path preview.
    pub fn sample() -> Self {
        Self {
            video_id: "FGBhQbmPwH8".into(),
            title: "One More Time".into(),
            artists: "Daft Punk".into(),
            album_artist: Some("Daft Punk".into()),
            album: Some("Discovery".into()),
            track_number: Some(1),
            disc_number: Some(1),
            year: Some("2001".into()),
            playlist: Some("Favorites".into()),
        }
    }
}

/// Render `template` under `base_dir` with `extension` (without leading dot).
///
/// Each `/`-delimited segment is sanitized individually so directory hierarchy is preserved while
/// traversal (`..`) and illegal filesystem characters inside metadata values are neutralized.
pub fn render_path(
    base_dir: &Path,
    template: &str,
    ctx: &TemplateContext,
    extension: &str,
) -> PathBuf {
    let primary = crate::local::primary_artist(&ctx.artists);
    let artist_val = if primary.trim().is_empty() { "Unknown Artist" } else { primary.trim() };
    let artists_val =
        if ctx.artists.trim().is_empty() { artist_val } else { ctx.artists.trim() };
    let album_artist_val = ctx
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(artist_val);
    let album_val = ctx
        .album
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Singles");
    let title_val = if ctx.title.trim().is_empty() {
        ctx.video_id.as_str()
    } else {
        ctx.title.trim()
    };
    let track_num_val = ctx.track_number.filter(|&n| n > 0).map(|n| format!("{n:02}")).unwrap_or_default();
    let disc_num_val = ctx.disc_number.filter(|&n| n > 0).map(|n| n.to_string()).unwrap_or_default();
    let year_val = ctx.year.as_deref().map(str::trim).unwrap_or_default();
    let playlist_val = ctx
        .playlist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Downloads");
    let ext_clean = extension.trim().trim_start_matches('.');

    // Normalize separators to `/` and split into components.
    let norm = template.replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    for raw_seg in norm.split('/') {
        let raw_seg = raw_seg.trim();
        if raw_seg.is_empty() || raw_seg == "." || raw_seg == ".." {
            continue;
        }
        let expanded = raw_seg
            .replace("{title}", &sanitize_value(title_val))
            .replace("{artist}", &sanitize_value(artist_val))
            .replace("{artists}", &sanitize_value(artists_val))
            .replace("{album_artist}", &sanitize_value(album_artist_val))
            .replace("{album}", &sanitize_value(album_val))
            .replace("{track_num}", &track_num_val)
            .replace("{disc_num}", &disc_num_val)
            .replace("{year}", &sanitize_value(year_val))
            .replace("{playlist}", &sanitize_value(playlist_val))
            .replace("{video_id}", &sanitize_value(&ctx.video_id))
            .replace("{ext}", ext_clean);

        let cleaned = tidy_component(&expanded);
        if !cleaned.is_empty() {
            parts.push(cleaned);
        }
    }

    if parts.is_empty() {
        parts.push(sanitize_component(title_val));
    }

    // Append extension to the final filename unless the template already included `.{ext}`.
    let last = parts.last_mut().unwrap();
    let suffix = format!(".{ext_clean}");
    if !ext_clean.is_empty() && !last.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase()) {
        // Reserve space for the extension within MAX_COMPONENT_CHARS.
        let max_stem = MAX_COMPONENT_CHARS.saturating_sub(suffix.chars().count());
        *last = truncate_chars(last, max_stem);
        last.push_str(&suffix);
    }

    let mut path = base_dir.to_path_buf();
    for p in parts {
        path.push(p);
    }
    path
}

/// Apply the conflict policy against existing files on disk.
/// Returns `Ok(None)` when policy is `Skip` and the file already exists.
pub fn resolve_conflict(target: PathBuf, policy: ConflictPolicy) -> Option<PathBuf> {
    if !target.exists() {
        return Some(target);
    }
    match policy {
        ConflictPolicy::Skip => None,
        ConflictPolicy::Overwrite => Some(target),
        ConflictPolicy::Rename => {
            let parent = target.parent().map(Path::to_path_buf).unwrap_or_default();
            let stem = target
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "track".into());
            let ext = target.extension().map(|e| e.to_string_lossy().into_owned());
            for n in 2..=9999u32 {
                let candidate = match &ext {
                    Some(e) => parent.join(format!("{stem} ({n}).{e}")),
                    None => parent.join(format!("{stem} ({n})")),
                };
                if !candidate.exists() {
                    return Some(candidate);
                }
            }
            Some(target)
        }
    }
}

/// Sanitize a single metadata value before template interpolation (no path separators allowed).
fn sanitize_value(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Clean up empty-token artifacts (like leading `" - "` when `{track_num}` is empty, or empty `()`
/// when `{year}` is missing) and enforce filesystem-safe rules.
fn tidy_component(raw: &str) -> String {
    let mut s = raw
        .replace("()", "")
        .replace("[]", "")
        .replace("  ", " ");
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    let s = s.trim();
    // Strip dangling separator prefixes/suffixes left when an optional token (track_num, year) was empty.
    let s = s.trim_start_matches(['-', '–', '—', '.', ' ']);
    let s = s.trim_end_matches(['-', '–', '—', '.', ' ']);
    sanitize_component(s)
}

/// Make a single directory or file component legal on Windows, macOS, and Linux.
pub fn sanitize_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return String::new();
    }
    let truncated = truncate_chars(trimmed, MAX_COMPONENT_CHARS);
    // Avoid Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`).
    let upper = truncated.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or(&upper);
    let is_reserved = matches!(
        base,
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        format!("_{truncated}")
    } else {
        truncated
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        s.chars().take(max).collect::<String>().trim_end_matches(['.', ' ']).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_artist_album_with_and_without_track_number() {
        let base = Path::new("/music");
        let ctx = TemplateContext::sample();
        let p = render_path(base, "{artist}/{album}/{track_num} - {title}", &ctx, "m4a");
        assert_eq!(p, PathBuf::from("/music/Daft Punk/Discovery/01 - One More Time.m4a"));

        let no_track = TemplateContext { track_number: None, album: None, ..ctx };
        let p2 = render_path(base, "{artist}/{album}/{track_num} - {title}", &no_track, "m4a");
        assert_eq!(p2, PathBuf::from("/music/Daft Punk/Singles/One More Time.m4a"));
    }

    #[test]
    fn neutralizes_illegal_chars_and_traversal() {
        let base = Path::new("/music");
        let ctx = TemplateContext {
            video_id: "abc".into(),
            title: "AC/DC: Back * In? Black".into(),
            artists: "AC/DC".into(),
            album: Some("..".into()),
            ..Default::default()
        };
        let p = render_path(base, "../{artist}/{album}/{title}", &ctx, "mp3");
        assert!(p.starts_with("/music"));
        assert!(!p.to_string_lossy().contains(".."));
        assert_eq!(p, PathBuf::from("/music/AC_DC/AC_DC_ Back _ In_ Black.mp3"));
    }

    #[test]
    fn preserves_unicode_and_guards_windows_reserved_names() {
        let base = Path::new("/music");
        let ctx = TemplateContext {
            video_id: "xyz".into(),
            title: "밤양갱".into(),
            artists: "비비 (BIBI)".into(),
            album: Some("CON".into()),
            ..Default::default()
        };
        let p = render_path(base, "{artist}/{album}/{title}", &ctx, "m4a");
        assert_eq!(p, PathBuf::from("/music/비비 (BIBI)/_CON/밤양갱.m4a"));
    }

    #[test]
    fn handles_conflict_rename() {
        let dir = std::env::temp_dir().join(format!("limusic_dl_test_{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("song.m4a");
        std::fs::write(&existing, b"a").unwrap();

        assert_eq!(resolve_conflict(existing.clone(), ConflictPolicy::Skip), None);
        assert_eq!(
            resolve_conflict(existing.clone(), ConflictPolicy::Overwrite),
            Some(existing.clone())
        );
        assert_eq!(
            resolve_conflict(existing.clone(), ConflictPolicy::Rename),
            Some(dir.join("song (2).m4a"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
