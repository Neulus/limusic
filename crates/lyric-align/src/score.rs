//! How well a candidate lyric fits the audio.
//!
//! - [`greedy_distance`]: CTC greedy phones of the audio vs the candidate's phones, Levenshtein,
//!   divided by the greedy length. This catches wrong songs but can miss repeated lines.
//! - [`fit_cost`]: Viterbi forced-alignment cost over the frame scores, minus the unconstrained
//!   best path, per frame, with a reward per candidate phone. Compare candidates for one
//!   recording only: the scale depends on how much of the song is sung.

use crate::engine::Emissions;

/// Per-phone reward of [`fit_cost`], in nats. Without it, leaving out a hard-to-hear line can cost
/// less than aligning it.
pub const PHONE_REWARD: f32 = 0.5;

/// Greedy CTC decode: per-frame argmax, repeats collapsed, blank and unk dropped.
pub fn greedy(em: &Emissions, blank: u32, unk: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut prev = u32::MAX;
    for t in 0..em.frames {
        let row = em.row(t);
        let mut best = 0usize;
        for (i, &v) in row.iter().enumerate() {
            if v > row[best] {
                best = i;
            }
        }
        let best = best as u32;
        if best != prev && best != blank && best != unk {
            out.push(best);
        }
        prev = best;
    }
    out
}

pub fn levenshtein(a: &[u32], b: &[u32]) -> usize {
    crate::guide::distance(a, b)
}

/// Levenshtein distance from the audio's greedy phones to `phones`, divided by the greedy length.
pub fn greedy_distance(greedy: &[u32], phones: &[u32]) -> f32 {
    if greedy.is_empty() {
        return if phones.is_empty() { 0.0 } else { 1.0 };
    }
    levenshtein(greedy, phones) as f32 / greedy.len() as f32
}

/// Forced-alignment fit of `phones` to the audio, lower is better. Every frame is on the current
/// candidate phone or on blank, phones in order, none skipped. Returns
/// `(cost − free_cost − PHONE_REWARD × phones) / frames`, or `f32::INFINITY` when `phones` cannot
/// fit at all.
pub fn fit_cost(em: &Emissions, phones: &[u32], blank: u32) -> f32 {
    let t_len = em.frames;
    let m = phones.len();
    if t_len == 0 || m > t_len {
        return f32::INFINITY;
    }
    let free: f64 = em
        .log_probs
        .chunks_exact(em.vocab)
        .map(|row| -row.iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64)
        .sum();
    let mut width = (m + 1).min(160);
    let centers = if width <= m {
        crate::guide::centers(em, phones, blank as usize, 1, false)
    } else {
        vec![0; t_len]
    };
    loop {
        if let Some(cost) = band_cost(em, phones, blank, &centers, width) {
            return ((cost as f64 - free - PHONE_REWARD as f64 * m as f64) / t_len as f64) as f32;
        }
        width = (width * 2).min(m + 1);
    }
}

// The single best path's edge flag travels with its cost. No traceback allocation.
fn band_cost(
    em: &Emissions,
    phones: &[u32],
    blank: u32,
    centers: &[usize],
    width: usize,
) -> Option<f32> {
    let m = phones.len();
    let mut prev = vec![f32::INFINITY; width + 2];
    let mut cur = prev.clone();
    let mut touched = vec![false; width + 2];
    let mut next = touched.clone();
    prev[1] = 0.0;
    let mut last = 0;
    for (t, &center) in centers.iter().enumerate() {
        let lo = center.saturating_sub(width / 2).min(m + 1 - width);
        let delta = lo - last;
        last = lo;
        let row = em.row(t);
        let b = -row[blank as usize];
        if lo == 0 {
            cur[1] = prev[1] + b;
        }
        for i in usize::from(lo == 0)..width {
            let e = -row[phones[lo + i - 1] as usize];
            let p = i + 1 + delta;
            let stay = prev[p] + e.min(b);
            let step = prev[p - 1] + e;
            cur[i + 1] = stay.min(step);
            next[i + 1] = touched[p - usize::from(step < stay)]
                || (lo > 0 && i < 2)
                || (lo + width <= m && i + 2 >= width);
        }
        std::mem::swap(&mut prev, &mut cur);
        std::mem::swap(&mut touched, &mut next);
    }
    (!touched[width]).then_some(prev[width])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_chorus_after_silence_matches_full_fit() {
        let ids: Vec<u32> = (0..600).map(|i| 2 + i % 5).collect();
        let mut em =
            Emissions { frames: 2400, frame_sec: 0.02, vocab: 7, log_probs: vec![-12.0; 2400 * 7] };
        for (t, row) in em.log_probs.chunks_exact_mut(7).enumerate() {
            let id = match t {
                0..600 => ids[t / 2],
                1800.. => ids[(t - 1200) / 2],
                _ => 0,
            };
            row[id as usize] = 0.0;
        }
        assert_eq!(fit_cost(&em, &ids, 0), -0.125);
        let mut missing = ids.clone();
        missing.drain(220..320);
        let full = band_cost(&em, &missing, 0, &vec![0; em.frames], missing.len() + 1).unwrap();
        assert_eq!(fit_cost(&em, &missing, 0), (full - 250.0) / 2400.0);
        assert!(fit_cost(&em, &vec![2; 2401], 0).is_infinite());
    }
}
