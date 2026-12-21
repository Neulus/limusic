//! Probabilistic user taste and listening-session model built from local SQLite `listens` +
//! `listen_songs` (and optionally enriched with connected Last.fm / ListenBrainz profiles).
//!
//! Computes four grounded statistical quantities from chronological play events:
//! 1. **Dirichlet-smoothed artist affinity** `artist_affinity(a) ∈ [0, 1]` from time-decayed,
//!    completion-weighted listening mass (`H = 30d` half-life).
//! 2. **Bayesian Beta-Binomial track satisfaction** `track_satisfaction(id) ∈ (0, 1)` with
//!    `Beta(2, 1)` prior: distinguishes completed/liked tracks from repeated early skips.
//! 3. **Session co-listening SPPMI** `session_pmi(seed_artist, cand_artist) ≥ 0`: smoothed
//!    positive pointwise mutual information between artists heard within the same listening
//!    session (gap ≤ 30 min, window ±3 plays).
//! 4. **Recency fatigue** `recency_fatigue(id) ≥ 0`: smooth exponential cooldown for tracks
//!    played recently so radio feels fresh instead of looping the last hour.

use std::collections::HashMap;

use innertube::{Rating, SongItem};

use super::text;
use crate::db::{now_secs, Db};

/// Half-life for long-term artist affinity decay (30 days).
const HALF_LIFE_SECS: f64 = 30.0 * 24.0 * 3600.0;
/// Maximum gap between consecutive listens that still belong to the same session (30 minutes).
const SESSION_GAP_SECS: i64 = 30 * 60;
/// Lookahead window inside a listening session for artist co-occurrence.
const SESSION_WINDOW: usize = 3;
/// Cap on recent listen events scanned (fast SQLite read, covers months of listening).
const MAX_HISTORY_EVENTS: usize = 4_000;
/// Beta prior parameters for track satisfaction (`mean = 2/3`).
pub const SAT_PRIOR_ALPHA: f64 = 2.0;
pub const SAT_PRIOR_BETA: f64 = 1.0;
pub const SAT_PRIOR_MEAN: f64 = SAT_PRIOR_ALPHA / (SAT_PRIOR_ALPHA + SAT_PRIOR_BETA);

/// Raw chronological listen event read from `listens JOIN listen_songs`.
#[derive(Debug, Clone)]
pub struct ListenEvent {
    pub video_id: String,
    pub played_at: i64,
    pub secs: i64,
    pub artist: String,
    pub duration_secs: Option<u64>,
    pub rating: Option<Rating>,
}

/// Per-track posterior statistics.
#[derive(Debug, Clone, Default)]
pub struct TrackStats {
    pub plays: f64,
    pub completion_sum: f64,
    pub last_played: i64,
    pub liked: bool,
    pub disliked: bool,
}

/// Probabilistic user model for a single ranking pass.
#[derive(Debug, Clone, Default)]
pub struct UserProfile {
    pub now: i64,
    /// Decayed engagement mass per normalized primary artist.
    artist_mass: HashMap<String, f64>,
    /// Per-track play/completion/rating statistics keyed by `video_id`.
    tracks: HashMap<String, TrackStats>,
    /// Per-song-key last played timestamp (so MV and ATV twins share recency fatigue).
    song_last_played: HashMap<String, i64>,
    /// Marginal artist counts in session co-occurrence graph.
    artist_occ: HashMap<String, f64>,
    /// Symmetric co-occurrence count `(min(a,b), max(a,b)) -> weight`.
    co_occ: HashMap<(String, String), f64>,
    /// Total co-occurrence weight `N`.
    total_co_occ: f64,
}

impl UserProfile {
    /// Load and fit the local user model from SQLite in one short lock.
    pub fn load(db: &Db) -> Self {
        let now = now_secs();
        let events = load_events(db, MAX_HISTORY_EVENTS);
        Self::from_events(&events, now)
    }

    /// Fit the probabilistic user model from a slice of listen events (oldest or newest first).
    pub fn from_events(events: &[ListenEvent], now: i64) -> Self {
        let mut sorted: Vec<&ListenEvent> = events.iter().collect();
        sorted.sort_by_key(|e| e.played_at);

        let mut profile = UserProfile { now, ..Default::default() };

        // 1. Track posteriors + time-decayed completion-weighted artist mass.
        for e in &sorted {
            let age = (now - e.played_at).max(0) as f64;
            let decay = 0.5_f64.powf(age / HALF_LIFE_SECS);
            let completion = match e.duration_secs.filter(|&d| d >= 20) {
                Some(d) => (e.secs.max(0) as f64 / d as f64).clamp(0.0, 1.0),
                None => {
                    if e.secs >= 90 {
                        0.85
                    } else if e.secs >= 30 {
                        0.55
                    } else {
                        0.20
                    }
                }
            };

            let ts = profile.tracks.entry(e.video_id.clone()).or_default();
            ts.plays += 1.0;
            ts.completion_sum += completion;
            ts.last_played = ts.last_played.max(e.played_at);
            match e.rating {
                Some(Rating::Like) => ts.liked = true,
                Some(Rating::Dislike) => ts.disliked = true,
                _ => {}
            }

            let artist = text::primary_artist(&e.artist);
            if !artist.is_empty() {
                // Early skip (<20% heard) contributes almost no positive artist affinity.
                let eng = if completion < 0.20 { 0.05 } else { 0.25 + 0.75 * completion };
                let rating_mult = match e.rating {
                    Some(Rating::Like) => 1.5,
                    Some(Rating::Dislike) => 0.0,
                    _ => 1.0,
                };
                *profile.artist_mass.entry(artist).or_insert(0.0) += decay * eng * rating_mult;
            }
        }

        // 2. Session co-listening graph (only plays where the user stayed past 25% / 30s).
        let engaged: Vec<(i64, String)> = sorted
            .iter()
            .filter_map(|e| {
                let kept = match e.duration_secs.filter(|&d| d >= 20) {
                    Some(d) => (e.secs.max(0) as f64 / d as f64) >= 0.25,
                    None => e.secs >= 30,
                };
                if !kept || e.rating == Some(Rating::Dislike) {
                    return None;
                }
                let a = text::primary_artist(&e.artist);
                (!a.is_empty()).then_some((e.played_at, a))
            })
            .collect();

        for i in 0..engaged.len() {
            let (t_i, ref a_i) = engaged[i];
            for j in (i + 1)..engaged.len().min(i + 1 + SESSION_WINDOW) {
                let (t_j, ref a_j) = engaged[j];
                if t_j - t_i > SESSION_GAP_SECS {
                    break;
                }
                if a_i == a_j {
                    continue;
                }
                let dist_w = 1.0 / (j - i) as f64;
                let age = (now - t_j).max(0) as f64;
                let w = dist_w * 0.5_f64.powf(age / (2.0 * HALF_LIFE_SECS));
                let pair =
                    if a_i < a_j { (a_i.clone(), a_j.clone()) } else { (a_j.clone(), a_i.clone()) };
                *profile.co_occ.entry(pair).or_insert(0.0) += w;
                *profile.artist_occ.entry(a_i.clone()).or_insert(0.0) += w;
                *profile.artist_occ.entry(a_j.clone()).or_insert(0.0) += w;
                profile.total_co_occ += 2.0 * w;
            }
        }

        profile
    }

    /// Fold external user artist affinities (e.g. from connected Last.fm `user.getTopArtists` or
    /// ListenBrainz user taste) into the artist mass map with bounded weight.
    pub fn merge_external_artists(&mut self, artists: &[(String, f64)]) {
        for (name, weight) in artists {
            let key = text::primary_artist(name);
            if !key.is_empty() && *weight > 0.0 {
                *self.artist_mass.entry(key).or_insert(0.0) += weight.clamp(0.0, 4.0);
            }
        }
    }

    /// Record normalized song-key timestamps from `listen_songs` so MV/ATV twins share cooldown.
    pub fn index_song_recency(&mut self, db: &Db) {
        let since = self.now - 14 * 24 * 3600;
        let recent = db.last_played(since);
        if recent.is_empty() {
            return;
        }
        let recent_map: HashMap<String, i64> = recent.into_iter().collect();
        db.with_raw_conn(|conn| {
            let Ok(mut stmt) = conn.prepare("SELECT video_id, song_json FROM listen_songs") else {
                return;
            };
            let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            else {
                return;
            };
            for (vid, json) in rows.flatten() {
                let Some(&at) = recent_map.get(&vid) else { continue };
                if let Ok(song) = serde_json::from_str::<SongItem>(&json) {
                    let key = text::song_key(&song.title, &song.artists);
                    let slot = self.song_last_played.entry(key).or_insert(0);
                    *slot = (*slot).max(at);
                }
            }
        });
    }

    /// Empirical-Bayes bounded artist affinity in `[0, 1]`. Zero on cold start or unknown artist.
    pub fn artist_affinity(&self, artist_norm: &str) -> f64 {
        let Some(&mass) = self.artist_mass.get(artist_norm) else { return 0.0 };
        if mass <= 0.0 {
            return 0.0;
        }
        // Saturating Michaelis-Menten curve (`tau = 3.0`): 1 full recent play ≈ 0.25,
        // 3 plays ≈ 0.50, 12 plays ≈ 0.80, preventing one artist from overwhelming the score.
        (mass / (mass + 3.0)).clamp(0.0, 1.0)
    }

    /// Smoothed Positive PMI (`≥ 0`, capped at `2.0`) between two artists in the user's own
    /// listening sessions. Measures how much more often this user plays `cand_artist` alongside
    /// `seed_artist` than expected by chance.
    pub fn session_pmi(&self, seed_artist_norm: &str, cand_artist_norm: &str) -> f64 {
        if self.total_co_occ < 2.0
            || seed_artist_norm.is_empty()
            || cand_artist_norm.is_empty()
            || seed_artist_norm == cand_artist_norm
        {
            return 0.0;
        }
        let pair = if seed_artist_norm < cand_artist_norm {
            (seed_artist_norm.to_owned(), cand_artist_norm.to_owned())
        } else {
            (cand_artist_norm.to_owned(), seed_artist_norm.to_owned())
        };
        let Some(&c_ab) = self.co_occ.get(&pair) else { return 0.0 };
        let c_a = self.artist_occ.get(seed_artist_norm).copied().unwrap_or(0.0);
        let c_b = self.artist_occ.get(cand_artist_norm).copied().unwrap_or(0.0);
        // Empirical-Bayes shrunk PPMI: `c_ab / (c_ab + K)` dampens noisy one-off co-occurrences
        // without biasing the baseline `P(a, b) / (P(a) * P(b))` ratio.
        const K: f64 = 1.5;
        let den = c_a * c_b;
        let num = c_ab * self.total_co_occ;
        if den <= 0.0 || num <= den {
            return 0.0;
        }
        let shrink = c_ab / (c_ab + K);
        (shrink * (num / den).ln()).clamp(0.0, 2.0)
    }

    /// Bayesian Beta-Binomial posterior expected satisfaction `E[p_sat | history] ∈ (0, 1)`.
    pub fn track_satisfaction(&self, video_id: &str) -> f64 {
        let Some(ts) = self.tracks.get(video_id) else {
            return SAT_PRIOR_MEAN;
        };
        if ts.disliked {
            return 0.05;
        }
        let like_bonus = if ts.liked { 2.0 } else { 0.0 };
        let alpha = SAT_PRIOR_ALPHA + ts.completion_sum + like_bonus;
        let beta = SAT_PRIOR_BETA + (ts.plays - ts.completion_sum).max(0.0);
        (alpha / (alpha + beta)).clamp(0.05, 0.98)
    }

    /// Whether the user explicitly disliked this track.
    pub fn is_disliked(&self, video_id: &str) -> bool {
        self.tracks.get(video_id).is_some_and(|t| t.disliked)
    }

    /// Smooth exponential recency fatigue `≥ 0` for recently heard tracks (and their MV/ATV twins).
    pub fn recency_fatigue(&self, video_id: &str, title: &str, artists: &str) -> f64 {
        let by_id = self.tracks.get(video_id).map(|t| t.last_played).unwrap_or(0);
        let by_key =
            self.song_last_played.get(&text::song_key(title, artists)).copied().unwrap_or(0);
        let last = by_id.max(by_key);
        if last <= 0 {
            return 0.0;
        }
        let age_secs = (self.now - last).max(0) as f64;
        if age_secs < 2.0 * 3600.0 {
            // Heard in the last 2 hours: strong cooldown.
            2.4 * (-age_secs / (2.0 * 3600.0)).exp() + 0.6
        } else if age_secs < 24.0 * 3600.0 {
            // Heard today: moderate cooldown.
            1.2 * (-(age_secs - 2.0 * 3600.0) / (18.0 * 3600.0)).exp()
        } else if age_secs < 14.0 * 24.0 * 3600.0 {
            // Heard in the last 2 weeks: gentle decaying nudge toward fresher songs.
            0.55 * (-(age_secs - 24.0 * 3600.0) / (5.0 * 24.0 * 3600.0)).exp()
        } else {
            0.0
        }
    }

    /// True if the user has never played this track before (novelty signal).
    pub fn is_unheard(&self, video_id: &str, title: &str, artists: &str) -> bool {
        !self.tracks.contains_key(video_id)
            && !self.song_last_played.contains_key(&text::song_key(title, artists))
    }
}

fn parse_duration_secs(d: Option<&str>) -> Option<u64> {
    d?.split(':').try_fold(0u64, |acc, p| p.trim().parse::<u64>().ok().map(|n| acc * 60 + n))
}

fn load_events(db: &Db, limit: usize) -> Vec<ListenEvent> {
    db.with_raw_conn(|conn| {
        let Ok(mut stmt) = conn.prepare(
            "SELECT l.video_id, l.played_at, l.secs, s.song_json
             FROM listens l
             JOIN listen_songs s ON s.video_id = l.video_id
             ORDER BY l.played_at DESC
             LIMIT ?1",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([limit as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        }) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (video_id, played_at, secs, json) in rows.flatten() {
            let Ok(song) = serde_json::from_str::<SongItem>(&json) else { continue };
            if song.is_episode {
                continue;
            }
            out.push(ListenEvent {
                video_id,
                played_at,
                secs,
                artist: song.artists,
                duration_secs: parse_duration_secs(song.duration.as_deref()),
                rating: song.rating,
            });
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(vid: &str, artist: &str, played_at: i64, secs: i64, dur: u64) -> ListenEvent {
        ListenEvent {
            video_id: vid.into(),
            played_at,
            secs,
            artist: artist.into(),
            duration_secs: Some(dur),
            rating: None,
        }
    }

    #[test]
    fn completion_and_skip_posteriors_separate_loved_from_skipped() {
        let now = 1_000_000;
        let events = vec![
            ev("loved", "Orangestar", now - 10_000, 180, 180),
            ev("loved", "Orangestar", now - 5_000, 175, 180),
            ev("loved", "Orangestar", now - 1_000, 180, 180),
            ev("skipped", "SomeArtist", now - 9_000, 15, 200),
            ev("skipped", "SomeArtist", now - 4_000, 12, 200),
            ev("skipped", "SomeArtist", now - 2_000, 10, 200),
        ];
        let p = UserProfile::from_events(&events, now);
        assert!(p.track_satisfaction("loved") > SAT_PRIOR_MEAN);
        assert!(p.track_satisfaction("skipped") < SAT_PRIOR_MEAN);
        assert!(p.artist_affinity("orangestar") > p.artist_affinity("someartist") * 3.0);
    }

    #[test]
    fn session_pmi_captures_co_listened_artists() {
        let now = 1_000_000;
        // User repeatedly listens to Orangestar -> Yorushika in the same session,
        // and separately listens to Miles Davis in unrelated sessions.
        let mut events = Vec::new();
        for k in 0..4 {
            let base = now - (k + 1) * 86_400;
            events.push(ev("o1", "Orangestar", base, 180, 180));
            events.push(ev("y1", "Yorushika", base + 200, 200, 200));
            events.push(ev("e1", "Eve", base + 420, 210, 210));
            events.push(ev("j1", "Miles Davis", base + 10_000, 300, 300));
            events.push(ev("j2", "Bill Evans", base + 10_350, 280, 280));
        }
        let p = UserProfile::from_events(&events, now);
        assert!(p.session_pmi("orangestar", "yorushika") > 0.3);
        assert!(p.session_pmi("orangestar", "eve") > 0.1);
        assert_eq!(p.session_pmi("orangestar", "miles davis"), 0.0);
    }

    #[test]
    fn recency_fatigue_decays_smoothly() {
        let now = 1_000_000;
        let events = vec![
            ev("just_now", "A", now - 300, 180, 180),
            ev("today", "A", now - 6 * 3600, 180, 180),
            ev("last_week", "A", now - 7 * 86_400, 180, 180),
            ev("ancient", "A", now - 40 * 86_400, 180, 180),
        ];
        let p = UserProfile::from_events(&events, now);
        let f0 = p.recency_fatigue("just_now", "t0", "A");
        let f1 = p.recency_fatigue("today", "t1", "A");
        let f2 = p.recency_fatigue("last_week", "t2", "A");
        let f3 = p.recency_fatigue("ancient", "t3", "A");
        assert!(f0 > f1 && f1 > f2 && f2 > f3);
        assert_eq!(f3, 0.0);
    }
}
