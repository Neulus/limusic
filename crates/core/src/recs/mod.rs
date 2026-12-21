//! Fork: region fallback for radio/autoplay, search and home, plus third-party recommendations.
//!
//! In a region where YouTube Music is Premium-only (South Korea, signed out or without Premium)
//! the WEB_REMIX endpoints the app is built on answer radio with the seed alone, song search with
//! "no results" and home with a "Premium members only" message. Albums, artist pages, user
//! playlists and a bare `next(videoId)` still work, and so does YouTube's plain `WEB` client. This
//! module fills the holes from what still answers:
//!
//! - radio/autoplay: YouTube's WEB mix (`web_mix`) hydrated row by row through the bare `next`,
//!   then Deezer artist radio, Last.fm similar tracks and ListenBrainz artist radio, each resolved
//!   to a YouTube id ([`resolve`]);
//! - song search: Deezer and MusicBrainz hits resolved to YouTube ids, plus WEB video search;
//! - home: a discover page built from the user's own listening history and the region's charts.
//!
//! Everything is gated on [`RecsConfig`] (settings row `recs_config`): `off` is upstream behaviour.

mod browse;
mod cache;
mod home;
mod profile;
mod radio;
mod ranker;
mod resolve;
mod search;
mod sources;
mod text;
mod youtube;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use innertube::{Clients, InnerTube};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::state::AppState;

pub use browse::{artist, playlist};
pub use home::home;
pub use radio::{artist_seed, autoplay_batch, filter_ytm_radio, hydrate_radio, start_radio};
pub use search::{search, search_all, search_videos};

/// Settings row holding [`RecsConfig`] as JSON.
const CONFIG_KEY: &str = "recs_config";

/// When the fallback engine runs. See the contract: `auto` only when YouTube Music's own answer is
/// empty or blocked, `prefer` ahead of YouTube's radio, `off` never.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Prefer,
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecsConfig {
    pub mode: Mode,
    /// Radio sources in the order they are asked; a leading `-` disables one.
    pub sources: Vec<String>,
    pub search_fallback: bool,
    pub home_fallback: bool,
}

/// The radio sources this module knows, in their default order.
pub const SOURCES: [&str; 4] = ["youtube", "deezer", "lastfm", "listenbrainz"];

impl Default for RecsConfig {
    fn default() -> Self {
        RecsConfig {
            mode: Mode::Auto,
            sources: SOURCES.iter().map(|s| (*s).to_owned()).collect(),
            search_fallback: true,
            home_fallback: true,
        }
    }
}

impl RecsConfig {
    pub fn load(db: &Db) -> Self {
        db.get_setting(CONFIG_KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, db: &Db) {
        if let Ok(json) = serde_json::to_string(self) {
            db.set_setting(CONFIG_KEY, &json);
        }
    }

    /// The enabled sources, in order, known names only. A known source the list doesn't mention
    /// at all (a config saved before it existed) is appended, enabled.
    pub fn enabled_sources(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        for s in &self.sources {
            if let Some(known) = SOURCES.iter().find(|k| **k == s.as_str()) {
                if !out.contains(known) {
                    out.push(*known);
                }
            }
        }
        for k in SOURCES {
            let mentioned = self.sources.iter().any(|s| s.trim_start_matches('-') == k);
            if !mentioned {
                out.push(k);
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecsStatus {
    pub restricted: bool,
    pub lastfm: bool,
    pub last_source: Option<String>,
}

/// Session-wide state: what YouTube Music said about this network, and who fed the last batch.
struct Shared {
    restricted: AtomicBool,
    probed: AtomicBool,
    last_source: Mutex<Option<String>>,
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    restricted: AtomicBool::new(false),
    probed: AtomicBool::new(false),
    last_source: Mutex::new(None),
});

pub(crate) fn restricted() -> bool {
    SHARED.restricted.load(Ordering::Relaxed)
}

fn set_last_source(source: &str) {
    *SHARED.last_source.lock().unwrap() = Some(source.to_owned());
}

pub fn status() -> RecsStatus {
    RecsStatus {
        restricted: restricted(),
        lastfm: sources::lastfm::available(),
        last_source: SHARED.last_source.lock().unwrap().clone(),
    }
}

/// What every fallback needs from the app, borrowed so the live tests can build one without a
/// running Tauri app.
#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a> {
    pub it: &'a InnerTube,
    pub clients: &'a Clients,
    pub db: &'a Db,
}

impl<'a> Ctx<'a> {
    pub fn of(state: &'a AppState) -> Self {
        Ctx { it: &state.it, clients: &state.clients, db: &state.db }
    }

    pub fn remix(&self) -> Option<&'a innertube::YouTubeClient> {
        self.clients.get(innertube::METADATA_CLIENT)
    }

    pub fn web(&self) -> Option<&'a innertube::YouTubeClient> {
        self.clients.get("WEB")
    }

    /// The UI language decides the titles of the sections this module builds.
    pub fn korean(&self) -> bool {
        self.db.get_setting("locale").is_some_and(|l| l == "ko" || l.starts_with("ko-"))
    }
}

/// Ask YouTube Music once per session whether it is Premium-only here. Cheap (one ~3 KB browse).
pub(crate) async fn probe_restricted(ctx: Ctx<'_>) -> bool {
    if SHARED.probed.load(Ordering::Relaxed) {
        return restricted();
    }
    let Some(remix) = ctx.remix() else { return false };
    match youtube::limited(ctx.it.ytm_restricted(remix)).await {
        Ok(r) => {
            SHARED.probed.store(true, Ordering::Relaxed);
            SHARED.restricted.store(r, Ordering::Relaxed);
            if r {
                tracing::info!("YouTube Music is Premium-only on this network; fallback engaged");
            }
            r
        }
        Err(e) => {
            tracing::debug!(error = %e, "region probe failed");
            restricted()
        }
    }
}

/// Create the cache tables and learn, in the background, whether YouTube Music is Premium-only
/// on this network. Called once from setup.
pub fn init(state: &Arc<AppState>) {
    state.db.with_raw_conn(|conn| {
        if let Err(e) = cache::create(conn) {
            tracing::warn!(error = %e, "recs cache tables");
        }
        cache::prune(conn, crate::db::now_secs());
    });
    if RecsConfig::load(&state.db).mode == Mode::Off {
        return;
    }
    let state = state.clone();
    crate::rt::spawn(async move {
        probe_restricted(Ctx::of(&state)).await;
    });
}

/// Saves the settings; a mode other than Off asks YouTube Music whether it is Premium-only here.
pub fn set_config(state: &Arc<AppState>, config: RecsConfig) {
    let probe = config.mode != Mode::Off;
    config.save(&state.db);
    if probe {
        let state = state.clone();
        crate::rt::spawn(async move {
            probe_restricted(Ctx::of(&state)).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_round_trip() {
        let c: RecsConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c, RecsConfig::default());
        assert_eq!(c.enabled_sources(), SOURCES.to_vec());
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["mode"], "auto");
        assert_eq!(json["searchFallback"], true);
        assert_eq!(json["homeFallback"], true);
        let p: RecsConfig = serde_json::from_str(r#"{"mode":"prefer"}"#).unwrap();
        assert_eq!(p.mode, Mode::Prefer);
    }

    #[test]
    fn source_order_and_disabling() {
        let c = RecsConfig {
            sources: vec!["deezer".into(), "-youtube".into(), "bogus".into(), "deezer".into()],
            ..RecsConfig::default()
        };
        // youtube disabled, lastfm/listenbrainz unmentioned so appended enabled.
        assert_eq!(c.enabled_sources(), ["deezer", "lastfm", "listenbrainz"]);
    }
}
