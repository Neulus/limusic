//! Probabilistic multi-source fusion and diversity-penalized Plackett-Luce sequential sampling.
//!
//! Each candidate track `i` (with primary artist `a_i`) receives a log-probability potential:
//! ```text
//!   log p̃(i | seed, u) =
//!       w_item * NoisyOR(item_cf_scores)
//!     + w_art  * NoisyOR(artist_cf_scores[a_i])
//!     + w_cons * ln(1 + independent_source_count)
//!     + w_user * ((0.35 + 0.65 * relevance) * A_u(a_i) + SPPMI_u(a_seed, a_i))
//!     + w_sat  * ln(p_sat(i) / p_0)
//!     + w_nov  * I[unheard(i)]
//!     - w_fat  * fatigue(i)
//!     - w_self * I[a_i == a_seed]
//! ```
//!
//! Tracks are then drawn without replacement via sequential **Plackett-Luce / Gumbel-Max
//! sampling** at temperature `T = 0.35`, with submodular diminishing-returns artist saturation
//! (`-γ_count * ln(1 + n_t(a))`) and short-window artist repulsion (`d = 1, 2, 3`) so no single
//! artist dominates the queue or repeats back-to-back.

use std::collections::{HashMap, HashSet};

use innertube::SongItem;

use super::profile::{UserProfile, SAT_PRIOR_MEAN};
use super::text;

/// Softmax sampling temperature: low enough to respect strong relevance, high enough to keep
/// repeated radios on the same seed fresh and varied.
const TEMPERATURE: f64 = 0.35;

/// Model weights for the log-linear utility function.
const W_ITEM: f64 = 1.65;
const W_ARTIST: f64 = 1.45;
const W_CONSENSUS: f64 = 0.70;
const W_USER_TASTE: f64 = 1.15;
const W_USER_PMI: f64 = 0.85;
const W_SATISFACTION: f64 = 1.10;
const W_NOVELTY: f64 = 0.22;
const W_FATIGUE: f64 = 1.00;
const W_SELF_ARTIST: f64 = 0.15;

/// Sequential diversity penalties (submodular artist saturation + adjacency repulsion).
const GAMMA_COUNT: f64 = 1.45;
const PENALTY_ADJ_1: f64 = 4.2;
const PENALTY_ADJ_2: f64 = 1.6;
const PENALTY_ADJ_3: f64 = 0.65;

/// Cross-source artist similarity graph (`norm_artist -> [(source_tag, score ∈ (0,1])]`).
#[derive(Debug, Default, Clone)]
pub struct ArtistGraph {
    edges: HashMap<String, Vec<(&'static str, f64)>>,
}

impl ArtistGraph {
    pub fn add(&mut self, artist: &str, source: &'static str, score: f64) {
        let key = text::primary_artist(artist);
        if key.is_empty() || !score.is_finite() || score <= 0.0 {
            return;
        }
        let s = score.clamp(0.01, 0.99);
        let entry = self.edges.entry(key).or_default();
        if let Some(prev) = entry.iter_mut().find(|(src, _)| *src == source) {
            prev.1 = prev.1.max(s);
        } else {
            entry.push((source, s));
        }
    }

    /// Probabilistic Noisy-OR fusion of all independent artist-similarity sources for `artist_norm`.
    pub fn similarity(&self, artist_norm: &str) -> (f64, usize) {
        let Some(rows) = self.edges.get(artist_norm) else {
            return (0.0, 0);
        };
        let mut prod_miss = 1.0;
        for &(_, s) in rows {
            prod_miss *= 1.0 - s.clamp(0.0, 0.99);
        }
        (1.0 - prod_miss, rows.len())
    }

    /// Highest-scoring source tag for `artist_norm`, if present.
    pub fn primary_source(&self, artist_norm: &str) -> Option<&'static str> {
        self.edges.get(artist_norm)?.iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|(src, _)| *src)
    }

    /// Ranked similar artists by combined Noisy-OR probability, optionally boosted by user taste.
    pub fn top_artists(
        &self,
        seed_artist_norm: &str,
        profile: &UserProfile,
        limit: usize,
    ) -> Vec<(String, f64)> {
        let mut scored: Vec<(String, f64)> = self
            .edges
            .keys()
            .filter(|a| a.as_str() != seed_artist_norm)
            .map(|a| {
                let (sim, k) = self.similarity(a);
                let cons = (1.0 + k as f64).ln() * 0.25;
                let user = profile.artist_affinity(a) * 0.40
                    + profile.session_pmi(seed_artist_norm, a) * 0.35;
                (a.clone(), sim + cons + user)
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(limit);
        scored
    }
}

/// One candidate song with its per-source item-level similarity evidence.
#[derive(Debug, Clone)]
pub struct ScoredTrack {
    pub song: SongItem,
    pub artist_norm: String,
    /// `(source_tag, item_score ∈ (0, 1])` evidence collected across retrieval sources.
    pub item_scores: Vec<(&'static str, f64)>,
}

impl ScoredTrack {
    pub fn new(song: SongItem, source: &'static str, score: f64) -> Self {
        let artist_norm = text::primary_artist(&song.artists);
        ScoredTrack { song, artist_norm, item_scores: vec![(source, score.clamp(0.01, 0.99))] }
    }

    pub fn merge_evidence(&mut self, source: &'static str, score: f64) {
        let s = score.clamp(0.01, 0.99);
        if let Some(prev) = self.item_scores.iter_mut().find(|(src, _)| *src == source) {
            prev.1 = prev.1.max(s);
        } else {
            self.item_scores.push((source, s));
        }
    }

    fn item_noisy_or(&self) -> f64 {
        let mut prod_miss = 1.0;
        for &(_, s) in &self.item_scores {
            prod_miss *= 1.0 - s.clamp(0.0, 0.99);
        }
        1.0 - prod_miss
    }
}

/// Deduplicate tracks by `video_id` and `song_key`, merging their cross-source item evidence so a
/// song nominated by both YouTube and Deezer/Last.fm/ListenBrainz gets combined Noisy-OR support.
pub fn fuse_candidates(tracks: Vec<ScoredTrack>) -> Vec<ScoredTrack> {
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<ScoredTrack> = Vec::with_capacity(tracks.len());

    for t in tracks {
        let key = text::song_key(&t.song.title, &t.song.artists);
        let existing = by_id.get(&t.song.video_id).or_else(|| by_key.get(&key)).copied();
        if let Some(idx) = existing {
            for (src, s) in t.item_scores {
                out[idx].merge_evidence(src, s);
            }
            // Prefer the richer studio ATV row if one duplicate was a video.
            if out[idx].song.is_video && !t.song.is_video {
                out[idx].song = t.song;
            }
        } else {
            let idx = out.len();
            by_id.insert(t.song.video_id.clone(), idx);
            by_key.insert(key, idx);
            out.push(t);
        }
    }
    out
}

/// Compute the base log-probability potential `log p̃(i | seed, u)` before sequential diversity.
pub fn base_log_potential(
    track: &ScoredTrack,
    seed_artist_norm: &str,
    graph: &ArtistGraph,
    profile: &UserProfile,
) -> f64 {
    if profile.is_disliked(&track.song.video_id) {
        return -10.0;
    }

    let is_seed_artist = !seed_artist_norm.is_empty() && track.artist_norm == seed_artist_norm;

    let item_sim = track.item_noisy_or();
    let (graph_art_sim, _) = graph.similarity(&track.artist_norm);
    let artist_sim = if is_seed_artist {
        // The seed artist is relevant, while starting at count=1 + adjacency repulsion keeps it
        // interleaved rather than dominating or clumping at the tail.
        graph_art_sim.max(0.75)
    } else {
        graph_art_sim
    };

    // Count distinct corroborating sources across item evidence and artist CF graph.
    let mut sources: HashSet<&'static str> = HashSet::new();
    for &(src, _) in &track.item_scores {
        sources.insert(src);
    }
    if let Some(edges) = graph.edges.get(&track.artist_norm) {
        for &(src, _) in edges {
            sources.insert(src);
        }
    }
    let consensus = (1.0 + sources.len() as f64).ln();

    // Contextual user affinity: gate general taste by relevance to the seed so unrelated genres
    // in the user's history don't hijack a themed radio.
    let relevance = item_sim.max(artist_sim);
    let user_aff = profile.artist_affinity(&track.artist_norm);
    let contextual_taste = (0.35 + 0.65 * relevance) * user_aff;
    let session_pmi = profile.session_pmi(seed_artist_norm, &track.artist_norm);

    let sat = profile.track_satisfaction(&track.song.video_id);
    let sat_log_ratio = (sat / SAT_PRIOR_MEAN).ln();
    let fatigue =
        profile.recency_fatigue(&track.song.video_id, &track.song.title, &track.song.artists);
    let novelty =
        if profile.is_unheard(&track.song.video_id, &track.song.title, &track.song.artists) {
            1.0
        } else {
            0.0
        };
    let self_pen = if is_seed_artist { 1.0 } else { 0.0 };

    W_ITEM * item_sim
        + W_ARTIST * artist_sim
        + W_CONSENSUS * consensus
        + W_USER_TASTE * contextual_taste
        + W_USER_PMI * session_pmi
        + W_SATISFACTION * sat_log_ratio
        + W_NOVELTY * novelty
        - W_FATIGUE * fatigue
        - W_SELF_ARTIST * self_pen
}

/// Rank and sample up to `limit` tracks using diversity-penalized Plackett-Luce / Gumbel-Max
/// sequential selection.
///
/// `rng_seed` controls the Gumbel noise (pass a time/seed hash in production, a fixed constant in
/// tests). Set `temperature = 0.0` for pure greedy MAP selection.
pub fn rank_and_sample(
    candidates: Vec<ScoredTrack>,
    seed_artist_norm: &str,
    before: &[String],
    graph: &ArtistGraph,
    profile: &UserProfile,
    limit: usize,
    rng_seed: u64,
    temperature: f64,
) -> Vec<SongItem> {
    let fused = fuse_candidates(candidates);
    if fused.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut pool: Vec<(ScoredTrack, f64)> = fused
        .into_iter()
        .map(|t| {
            let u = base_log_potential(&t, seed_artist_norm, graph, profile);
            (t, u)
        })
        .collect();

    // Soft per-artist cap so no single artist dominates a batch when other artists exist.
    let max_per_artist = ((limit as f64 * 0.25).ceil() as usize).max(2);
    let mut artist_counts: HashMap<String, usize> = HashMap::new();
    if !seed_artist_norm.is_empty() {
        // The seed song is already playing (slot 0), so the seed artist starts at count 1.
        artist_counts.insert(seed_artist_norm.to_owned(), 1);
    }

    let mut recent: Vec<String> = before.iter().filter(|a| !a.is_empty()).cloned().collect();
    if recent.is_empty() && !seed_artist_norm.is_empty() {
        recent.push(seed_artist_norm.to_owned());
    }

    let mut rng = SplitMix64::new(rng_seed);
    let mut out = Vec::with_capacity(limit.min(pool.len()));

    while !pool.is_empty() && out.len() < limit {
        let has_under_cap = pool
            .iter()
            .any(|(t, _)| artist_counts.get(&t.artist_norm).copied().unwrap_or(0) < max_per_artist);

        let mut best_idx = 0usize;
        let mut best_val = f64::NEG_INFINITY;

        for (idx, (t, base_u)) in pool.iter().enumerate() {
            let count = artist_counts.get(&t.artist_norm).copied().unwrap_or(0);
            let sat_pen = GAMMA_COUNT * (1.0 + count as f64).ln();
            let cap_pen = if has_under_cap && count >= max_per_artist { 3.5 } else { 0.0 };

            let adj_pen = match recent.iter().rev().take(3).position(|a| a == &t.artist_norm) {
                Some(0) => PENALTY_ADJ_1,
                Some(1) => PENALTY_ADJ_2,
                Some(2) => PENALTY_ADJ_3,
                _ => 0.0,
            };

            let dyn_u = *base_u - sat_pen - cap_pen - adj_pen;
            let sample_val =
                if temperature > 1e-6 { dyn_u / temperature + rng.gumbel() } else { dyn_u };
            if sample_val > best_val {
                best_val = sample_val;
                best_idx = idx;
            }
        }

        let (picked, _) = pool.swap_remove(best_idx);
        *artist_counts.entry(picked.artist_norm.clone()).or_insert(0) += 1;
        recent.push(picked.artist_norm);
        out.push(picked.song);
    }

    de_clump_adjacent(&mut out, before);
    out
}

/// If the tail of a small pool ran out of other artists right after picking artist `A`, swap the
/// earlier element with the nearest neighbor that breaks the back-to-back repeat without creating
/// a new one.
fn de_clump_adjacent(items: &mut [SongItem], before: &[String]) {
    let mut keys: Vec<String> = items.iter().map(|s| text::primary_artist(&s.artists)).collect();
    for i in 1..keys.len() {
        if keys[i].is_empty() || keys[i] != keys[i - 1] {
            continue;
        }
        // Try moving `i - 1` backward by 1..=4 slots to separate `i - 1` and `i`.
        for j in (i.saturating_sub(5)..i.saturating_sub(1)).rev() {
            let a = &keys[i - 1];
            let b = &keys[j];
            if a == b {
                continue;
            }
            // After swapping `j` (was `b`, becomes `a`) and `i - 1` (was `a`, becomes `b`),
            // check neither position creates an adjacent repeat.
            let left_of_j =
                if j > 0 { Some(keys[j - 1].as_str()) } else { before.last().map(String::as_str) };
            let right_of_j =
                if j + 1 == i - 1 { Some(b.as_str()) } else { keys.get(j + 1).map(String::as_str) };
            let left_of_im1 =
                if i - 2 == j { Some(a.as_str()) } else { keys.get(i - 2).map(String::as_str) };
            let ok_at_j = left_of_j != Some(a.as_str()) && right_of_j != Some(a.as_str());
            let ok_at_im1 = left_of_im1 != Some(b.as_str())
                && keys.get(i).map(String::as_str) != Some(b.as_str());
            if ok_at_j && ok_at_im1 {
                items.swap(j, i - 1);
                keys.swap(j, i - 1);
                break;
            }
        }
    }
}

/// Default production sampling temperature.
pub fn default_temperature() -> f64 {
    TEMPERATURE
}

/// Convert a 0-based list rank (`0, 1, 2, …`) into a calibrated similarity score in `(0, 1]`.
pub fn rank_score(rank: usize, max_score: f64) -> f64 {
    (max_score / (2.0 + rank as f64).ln() * 2.0_f64.ln()).clamp(0.05, max_score)
}

/// Tiny deterministic PRNG for Gumbel-Max sampling (no global state, reproducible in tests).
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        SplitMix64(if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed })
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `(0, 1)`, clamped strictly away from 0 and 1 for safe `-ln(-ln(u))`.
    fn uniform_open(&mut self) -> f64 {
        let u = (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64));
        u.clamp(1e-12, 1.0 - 1e-12)
    }

    /// Standard Gumbel(0, 1) variate: adding to `u_i / T` and taking argmax samples exactly from
    /// `P(i) ∝ exp(u_i / T)`.
    fn gumbel(&mut self) -> f64 {
        -(-self.uniform_open().ln()).ln()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recs::profile::ListenEvent;

    fn mk_song(id: &str, title: &str, artist: &str) -> SongItem {
        SongItem {
            video_id: id.into(),
            title: title.into(),
            artists: artist.into(),
            ..Default::default()
        }
    }

    #[test]
    fn noisy_or_rewards_multi_source_consensus_and_breaks_same_artist_dominance() {
        let mut graph = ArtistGraph::default();
        graph.add("DECO*27", "listenbrainz", 0.85);
        graph.add("DECO*27", "deezer", 0.70);
        graph.add("Yorushika", "listenbrainz", 0.72);
        graph.add("Eve", "deezer", 0.75);
        graph.add("Rokudenashi", "youtube", 0.65);

        let mut cands = Vec::new();
        // 8 tracks by the seed artist (just like YouTube's anonymous RDAMVM mix!)
        for k in 0..8 {
            cands.push(ScoredTrack::new(
                mk_song(&format!("os{k}"), &format!("OS Song {k}"), "Orangestar"),
                "youtube",
                rank_score(k, 0.75),
            ));
        }
        // Diverse CF tracks from similar artists
        cands.push(ScoredTrack::new(mk_song("d1", "Love Words", "DECO*27"), "youtube", 0.60));
        cands.push(ScoredTrack::new(mk_song("d1", "Love Words", "DECO*27"), "deezer", 0.70));
        cands.push(ScoredTrack::new(mk_song("y1", "Sunny", "Yorushika"), "youtube", 0.55));
        cands.push(ScoredTrack::new(mk_song("e1", "Wind's Anthem", "Eve"), "deezer", 0.65));
        cands.push(ScoredTrack::new(mk_song("r1", "Spica", "Rokudenashi"), "youtube", 0.62));
        cands.push(ScoredTrack::new(mk_song("d2", "Ghost Rule", "DECO*27"), "listenbrainz", 0.60));
        cands.push(ScoredTrack::new(mk_song("y2", "Madder", "Yorushika"), "youtube", 0.50));
        cands.push(ScoredTrack::new(mk_song("e2", "Dramaturgy", "Eve"), "deezer", 0.58));

        let profile = UserProfile::default();
        let out = rank_and_sample(
            cands,
            "orangestar",
            &["orangestar".into()],
            &graph,
            &profile,
            10,
            42,
            0.0, // deterministic MAP
        );

        assert_eq!(out.len(), 10);
        // Track #1 must NOT be Orangestar (seed just played, and DECO*27 has multi-source CF).
        assert_ne!(text::primary_artist(&out[0].artists), "orangestar");
        assert_eq!(out[0].video_id, "d1");
        // No back-to-back repeats of the same artist when other artists are available.
        for w in out.windows(2) {
            assert_ne!(
                text::primary_artist(&w[0].artists),
                text::primary_artist(&w[1].artists),
                "back-to-back artist repeat: {} -> {}",
                w[0].artists,
                w[1].artists
            );
        }
        // Seed artist should be capped well below half the queue (<= 3 of 10).
        let os_count =
            out.iter().filter(|s| text::primary_artist(&s.artists) == "orangestar").count();
        assert!(os_count <= 3, "seed artist dominated queue: {os_count}/10");
    }

    #[test]
    fn user_profile_and_session_pmi_personalize_ranking() {
        let now = 1_000_000;
        let mut events = Vec::new();
        for k in 0..5 {
            let t = now - (k + 1) * 86_400;
            events.push(ListenEvent {
                video_id: format!("os_hist_{k}"),
                played_at: t,
                secs: 180,
                artist: "Orangestar".into(),
                duration_secs: Some(180),
                rating: None,
            });
            events.push(ListenEvent {
                video_id: format!("mimi_hist_{k}"),
                played_at: t + 200,
                secs: 180,
                artist: "MIMI".into(),
                duration_secs: Some(180),
                rating: None,
            });
        }
        let profile = UserProfile::from_events(&events, now);
        let mut graph = ArtistGraph::default();
        graph.add("MIMI", "deezer", 0.65);
        graph.add("Guiano", "deezer", 0.65);

        let mimi = ScoredTrack::new(mk_song("m1", "Fragments", "MIMI"), "deezer", 0.65);
        let guiano = ScoredTrack::new(mk_song("g1", "Super Superhero", "Guiano"), "deezer", 0.65);

        let u_mimi = base_log_potential(&mimi, "orangestar", &graph, &profile);
        let u_guiano = base_log_potential(&guiano, "orangestar", &graph, &profile);
        assert!(
            u_mimi > u_guiano + 0.5,
            "user's session-co-listened artist MIMI ({u_mimi:.2}) should outscore Guiano ({u_guiano:.2})"
        );
    }

    #[test]
    fn plackett_luce_sampling_is_stochastic_across_seeds() {
        let graph = ArtistGraph::default();
        let profile = UserProfile::default();
        let mk_pool = || {
            (0..6)
                .map(|k| {
                    ScoredTrack::new(
                        mk_song(&format!("v{k}"), &format!("Song {k}"), &format!("Artist {k}")),
                        "youtube",
                        0.60,
                    )
                })
                .collect::<Vec<_>>()
        };
        let a: Vec<String> = rank_and_sample(mk_pool(), "seed", &[], &graph, &profile, 6, 1, 0.35)
            .into_iter()
            .map(|s| s.video_id)
            .collect();
        let b: Vec<String> =
            rank_and_sample(mk_pool(), "seed", &[], &graph, &profile, 6, 99999, 0.35)
                .into_iter()
                .map(|s| s.video_id)
                .collect();
        assert_ne!(a, b, "different RNG seeds should sample varied orderings");
    }
}
