//! Forced alignment of a phone sequence to frame log-probabilities.
//!
//! Posterior decoding with word onsets:
//! log-space forward-backward over the CTC state graph turns frame scores into state posteriors,
//! then a Viterbi pass over those posteriors picks the path with the most expected correct frames
//! (posterior / maximum expected accuracy decoding). Blank states inside a word are penalised.
//!
//! Memory: a direct version keeps the whole frames × states posterior matrix (180 MB for a five-minute
//! song) plus byte backpointers (45 MB). Here the forward pass keeps a checkpoint every √T frames
//! and recomputes each stretch while the backward pass walks it; the Viterbi runs backwards in
//! step with the backward pass (same paths, mirrored), so posteriors are never all held at once,
//! and its choices are packed into 2 bits. About 14 MB for that song. Tests compare against a
//! direct version with exact log-sum-exp (`tests::dense`).
//!
//! It stays in log space on purpose: forward and backward mass can sit hundreds of frames apart in
//! a song the lyric fits badly, and per-frame-scaled probabilities then underflow even in f64.

use crate::engine::Emissions;
use std::sync::LazyLock;

pub(crate) mod banded;

const NEG_INF: f32 = -1e30;

/// `ln(e^a + e^b)` = `max + ln(1 + e^-d)`, `d = |a - b|`. Beyond `d = 20` the correction is under
/// 2e-9, below half an f32 ulp of any value of magnitude 0.03 or more, so the answer is the larger
/// one; below it the correction comes from a table with linear interpolation (error under 3e-6).
#[inline]
fn logaddexp(a: f32, b: f32) -> f32 {
    let (hi, lo) = if a < b { (b, a) } else { (a, b) };
    let d = hi - lo;
    if d > LN1P_EXP_MAX {
        return hi;
    }
    let x = d * LN1P_EXP_STEPS as f32 / LN1P_EXP_MAX;
    let i = x as usize;
    let t = &*LN1P_EXP;
    hi + t[i] + (t[i + 1] - t[i]) * (x - i as f32)
}

/// `exp(-40)`: posteriors are clipped to [e^-40, 1].
const POST_FLOOR: f32 = 4.248_354e-18;

const LN1P_EXP_MAX: f32 = 20.0;
const LN1P_EXP_STEPS: usize = 2048;

/// `ln(1 + e^-d)` at `d = i × 20 / 2048`, one entry past the end for the interpolation.
static LN1P_EXP: LazyLock<Vec<f32>> = LazyLock::new(|| {
    (0..=LN1P_EXP_STEPS + 1)
        .map(|i| (-(i as f64) * LN1P_EXP_MAX as f64 / LN1P_EXP_STEPS as f64).exp().ln_1p() as f32)
        .collect()
});

/// Start and end frame (end exclusive) of each phone in `ids`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneSpans {
    pub starts: Vec<usize>,
    pub ends: Vec<usize>,
}

/// Per-phone emission boost for a decoding pass: phone `i` gets `boost` added to its log-probability
/// at every frame in `lo[i]..hi[i]` (recording frames). Blank states are never changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Zones {
    pub lo: Vec<usize>,
    pub hi: Vec<usize>,
    pub boost: f32,
}

/// Line zones: after a first alignment, each line's phones get a small emission boost inside the
/// stretch where most of that line landed, and the lyric is aligned again. A word that drifted
/// away from the rest of its line is pulled back; words that agree with their line barely move.
/// Tuned on JamendoLyrics (+ the `++` set): word-onset mean error 217 → 172 ms on held-out songs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineZones {
    /// Log-probability added per frame inside the zone. Past ~8 it overrides the audio.
    pub boost: f32,
    /// The zone spans this quantile of the line's phone starts to `1 - quantile` of its ends, so
    /// one stray word does not stretch it.
    pub quantile: f64,
    /// Widening on both sides.
    pub margin_sec: f64,
    /// Decoding passes in all, the first without zones.
    pub passes: usize,
}

impl Default for LineZones {
    fn default() -> Self {
        LineZones { boost: 4.0, quantile: 0.2, margin_sec: 2.0, passes: 3 }
    }
}

/// `np.quantile(values, q)` (linear method, including its `t ≥ 0.5` form of the interpolation, so
/// zone edges round the same way) of a non-empty slice.
fn quantile(values: &mut [usize], q: f64) -> f64 {
    values.sort_unstable();
    let pos = q * (values.len() - 1) as f64;
    let i = pos.floor() as usize;
    let (a, b) = (values[i] as f64, values[(i + 1).min(values.len() - 1)] as f64);
    let (t, d) = (pos - i as f64, b - a);
    if t >= 0.5 {
        b - d * (1.0 - t)
    } else {
        a + d * t
    }
}

/// The zone of every phone from an alignment, `line_of[i]` being phone `i`'s line (lines in
/// order, each line's phones contiguous).
pub fn line_zones(spans: &PhoneSpans, line_of: &[usize], cfg: &LineZones, frame_sec: f64) -> Zones {
    let margin = (cfg.margin_sec / frame_sec).round() as i64;
    let (mut lo, mut hi) = (Vec::with_capacity(line_of.len()), Vec::with_capacity(line_of.len()));
    let (mut starts, mut ends) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < line_of.len() {
        let j = i + line_of[i..].iter().take_while(|&&k| k == line_of[i]).count();
        starts.clear();
        starts.extend_from_slice(&spans.starts[i..j]);
        ends.clear();
        ends.extend_from_slice(&spans.ends[i..j]);
        let a = quantile(&mut starts, cfg.quantile).floor() as i64 - margin;
        let b = quantile(&mut ends, 1.0 - cfg.quantile).ceil() as i64 + margin;
        lo.resize(j, a.max(0) as usize);
        hi.resize(j, b.max(0) as usize);
        i = j;
    }
    Zones { lo, hi, boost: cfg.boost }
}

/// The CTC state graph of one phone sequence over one recording.
struct Graph<'a> {
    em: &'a Emissions,
    /// 2 when the recording has too few frames for the phones and every frame counts twice.
    split: usize,
    t_len: usize,
    s_len: usize,
    /// Token of each state: blank at even states, phone `s / 2` at odd ones.
    ext: Vec<usize>,
    pen: Vec<f32>,
    /// State `s` may be entered from `s - 2` (a phone after a blank, unlike the phone before it).
    skip: Vec<bool>,
    blank: usize,
    blank_bias: f32,
    /// Graph-time zone of each phone (empty without zones) and the boost inside it.
    zone_lo: Vec<usize>,
    zone_hi: Vec<usize>,
    boost: f32,
}

impl<'a> Graph<'a> {
    fn new(
        em: &'a Emissions,
        ids: &[u32],
        inter_word: &[bool],
        blank: usize,
        blank_bias: f32,
        intra_word_blank_penalty: f32,
        zones: Option<&Zones>,
    ) -> Option<Graph<'a>> {
        let l = ids.len();
        assert_eq!(inter_word.len(), l + 1);
        let repeats = ids.windows(2).filter(|w| w[0] == w[1]).count();
        let split = if em.frames >= l + repeats {
            1
        } else if em.frames * 2 >= l + repeats {
            2
        } else {
            return None;
        };
        let s_len = 2 * l + 1;
        let ext: Vec<usize> =
            (0..s_len).map(|s| if s % 2 == 1 { ids[s / 2] as usize } else { blank }).collect();
        let mut pen = vec![0f32; s_len];
        if intra_word_blank_penalty > 0.0 {
            for (i, &inter) in inter_word.iter().enumerate() {
                if !inter {
                    pen[2 * i] = -intra_word_blank_penalty;
                }
            }
        }
        let skip = (0..s_len).map(|s| s >= 2 && s % 2 == 1 && ext[s] != ext[s - 2]).collect();
        let (zone_lo, zone_hi, boost) = match zones {
            Some(z) => {
                assert!(z.lo.len() == l && z.hi.len() == l);
                let scale = |v: &[usize]| v.iter().map(|&x| x * split).collect();
                (scale(&z.lo), scale(&z.hi), z.boost)
            }
            None => (vec![], vec![], 0.0),
        };
        Some(Graph {
            em,
            split,
            t_len: em.frames * split,
            s_len,
            ext,
            pen,
            skip,
            blank,
            blank_bias,
            zone_lo,
            zone_hi,
            boost,
        })
    }

    /// The zone boost of state `s` at graph frame `t`.
    #[inline]
    fn bonus(&self, t: usize, s: usize) -> f32 {
        if self.boost == 0.0 || s.is_multiple_of(2) {
            return 0.0;
        }
        let p = s / 2;
        if self.zone_lo[p] <= t && t < self.zone_hi[p] {
            self.boost
        } else {
            0.0
        }
    }

    /// State emission scores of frame `t`.
    fn emit(&self, t: usize, out: &mut [f32], scratch: &mut Vec<f32>) {
        let mut r = self.em.row(t / self.split);
        if self.blank_bias != 0.0 {
            scratch.clear();
            scratch.extend_from_slice(r);
            scratch[self.blank] += self.blank_bias;
            let max = scratch.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let lse = max + scratch.iter().map(|&x| (x - max).exp()).sum::<f32>().ln();
            scratch.iter_mut().for_each(|x| *x -= lse);
            r = scratch;
        }
        for (s, o) in out.iter_mut().enumerate() {
            *o = r[self.ext[s]] + self.pen[s] + self.bonus(t, s);
        }
    }

    fn alpha_first(&self, e: &[f32], out: &mut [f32]) {
        out.fill(NEG_INF);
        out[0] = e[0];
        out[1] = e[1];
    }

    fn alpha_step(&self, prev: &[f32], e: &[f32], cur: &mut [f32]) {
        for s in 0..self.s_len {
            let mut a = prev[s];
            if s >= 1 {
                a = logaddexp(a, prev[s - 1]);
            }
            if self.skip[s] {
                a = logaddexp(a, prev[s - 2]);
            }
            cur[s] = a + e[s];
        }
    }

    /// `beta` holds β(t+1); `e_next` the emissions of t+1. Leaves β(t) in `beta`.
    fn beta_step(&self, beta: &mut [f32], e_next: &[f32], nxt: &mut [f32]) {
        let n = self.s_len;
        for s in 0..n {
            nxt[s] = beta[s] + e_next[s];
        }
        for s in 0..n {
            let mut b = nxt[s];
            if s + 1 < n {
                b = logaddexp(b, nxt[s + 1]);
            }
            if s + 2 < n && self.skip[s + 2] {
                b = logaddexp(b, nxt[s + 2]);
            }
            beta[s] = b;
        }
    }

    fn spans(&self, mut starts: Vec<usize>, mut ends: Vec<usize>) -> PhoneSpans {
        if self.split == 2 {
            for (s, e) in starts.iter_mut().zip(ends.iter_mut()) {
                *s /= 2;
                *e = (*s + 1).max(e.div_ceil(2));
            }
        }
        PhoneSpans { starts, ends }
    }
}

/// 2-bit values (the Viterbi choice: stay, next state, or skip a blank).
struct Choices(Vec<u8>);

impl Choices {
    fn new(n: usize) -> Choices {
        Choices(vec![0; n.div_ceil(4)])
    }
    #[inline]
    fn set(&mut self, i: usize, v: u8) {
        self.0[i >> 2] |= v << ((i & 3) * 2);
    }
    #[inline]
    fn get(&self, i: usize) -> usize {
        ((self.0[i >> 2] >> ((i & 3) * 2)) & 3) as usize
    }
}

/// `ids`: phone token ids; `inter_word[i]` (len `ids.len() + 1`): whether the blank before phone
/// `i` (or after the last) separates words, i.e. is not penalised; `zones`: an emission boost per
/// phone. `None` when the recording has too few frames for the phones even at double rate.
pub fn forced_align(
    em: &Emissions,
    ids: &[u32],
    inter_word: &[bool],
    blank: usize,
    blank_bias: f32,
    intra_word_blank_penalty: f32,
    zones: Option<&Zones>,
) -> Option<PhoneSpans> {
    let l = ids.len();
    if l == 0 {
        return Some(PhoneSpans { starts: vec![], ends: vec![] });
    }
    let g = Graph::new(em, ids, inter_word, blank, blank_bias, intra_word_blank_penalty, zones)?;
    let (t_len, s_len) = (g.t_len, g.s_len);
    let k = ((t_len as f64).sqrt().ceil() as usize).max(1);
    let n_ck = t_len.div_ceil(k);
    let mut scratch = Vec::new();
    let mut e = vec![0f32; s_len];

    // Forward pass, keeping alpha at every k-th frame.
    let mut ck = vec![0f32; n_ck * s_len];
    let mut a = vec![0f32; s_len];
    let mut a2 = vec![0f32; s_len];
    g.emit(0, &mut e, &mut scratch);
    g.alpha_first(&e, &mut a);
    ck[..s_len].copy_from_slice(&a);
    for t in 1..t_len {
        g.emit(t, &mut e, &mut scratch);
        g.alpha_step(&a, &e, &mut a2);
        std::mem::swap(&mut a, &mut a2);
        if t % k == 0 {
            ck[(t / k) * s_len..(t / k + 1) * s_len].copy_from_slice(&a);
        }
    }
    let total = logaddexp(a[s_len - 1], a[s_len - 2]);

    // Backward pass, stretch by stretch from the end, with the Viterbi over posteriors run
    // backwards alongside: v(t, s) is the best sum of posteriors from (t, s) to an end state.
    let mut seg = vec![0f32; k * s_len];
    let mut beta = vec![NEG_INF; s_len];
    let mut nxt = vec![0f32; s_len];
    let mut post = vec![0f32; s_len];
    let mut v = vec![NEG_INF; s_len];
    let mut v2 = vec![0f32; s_len];
    let mut choice = Choices::new(t_len * s_len);
    for c in (0..n_ck).rev() {
        let t0 = c * k;
        let t1 = (t0 + k).min(t_len);
        seg[..s_len].copy_from_slice(&ck[c * s_len..(c + 1) * s_len]);
        for t in t0 + 1..t1 {
            g.emit(t, &mut e, &mut scratch);
            let (done, rest) = seg.split_at_mut((t - t0) * s_len);
            g.alpha_step(&done[(t - t0 - 1) * s_len..], &e, &mut rest[..s_len]);
        }
        for t in (t0..t1).rev() {
            if t == t_len - 1 {
                beta[s_len - 1] = 0.0;
                beta[s_len - 2] = 0.0;
            } else {
                g.emit(t + 1, &mut e, &mut scratch);
                g.beta_step(&mut beta, &e, &mut nxt);
            }
            let alpha = &seg[(t - t0) * s_len..(t - t0 + 1) * s_len];
            for s in 0..s_len {
                let x = alpha[s] + beta[s] - total;
                // exp(clip(x, -40, 0)); below -40 the answer is the floor, no exp needed.
                post[s] = if x <= -40.0 { POST_FLOOR } else { x.min(0.0).exp() };
            }
            if t == t_len - 1 {
                v[s_len - 1] = post[s_len - 1];
                v[s_len - 2] = post[s_len - 2];
                continue;
            }
            for s in 0..s_len {
                let mut best = v[s];
                let mut ch = 0u8;
                if s + 1 < s_len && v[s + 1] > best {
                    best = v[s + 1];
                    ch = 1;
                }
                if s + 2 < s_len && g.skip[s + 2] && v[s + 2] > best {
                    best = v[s + 2];
                    ch = 2;
                }
                v2[s] = best + post[s];
                choice.set(t * s_len + s, ch);
            }
            std::mem::swap(&mut v, &mut v2);
        }
    }

    // Trace forwards from the better start state.
    let mut state = if v[1] > v[0] { 1 } else { 0 };
    let mut starts = vec![usize::MAX; l];
    let mut ends = vec![usize::MAX; l];
    for t in 0..t_len {
        if state % 2 == 1 {
            let p = state / 2;
            if starts[p] == usize::MAX {
                starts[p] = t;
            }
            ends[p] = t + 1;
        }
        if t + 1 < t_len {
            state += choice.get(t * s_len + state);
        }
    }
    Some(g.spans(starts, ends))
}

/// Word landmarks from the occupancy path (`_word_onsets`): a word-initial vowel reclaims up to
/// 40 ms (2 frames) of preceding blank without touching the phone before it; a word-initial
/// consonant's start moves to the middle of its span, at most 60 ms (3 frames). Ends never move.
pub fn word_onsets(
    spans: &mut PhoneSpans,
    ids: &[u32],
    word_start: &[bool],
    unk: u32,
    is_vowel: impl Fn(u32) -> bool,
) {
    let original = spans.starts.clone();
    for i in 0..ids.len() {
        if !word_start[i] || ids[i] == unk {
            continue;
        }
        if is_vowel(ids[i]) {
            let lower =
                if i > 0 { spans.ends[i - 1] + usize::from(ids[i - 1] == ids[i]) } else { 0 };
            spans.starts[i] = original[i].min(lower.max(original[i].saturating_sub(2)));
        } else {
            spans.starts[i] += 3.min((spans.ends[i] - original[i]) / 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact `ln(e^a + e^b)`, as numpy's `logaddexp`, for the reference decoder.
    fn logaddexp_exact(a: f32, b: f32) -> f32 {
        if a < b {
            b + (a - b).exp().ln_1p()
        } else if a == NEG_INF {
            a
        } else {
            a + (b - a).exp().ln_1p()
        }
    }

    fn exact_alpha_step(g: &Graph, prev: &[f32], e: &[f32], cur: &mut [f32]) {
        for s in 0..g.s_len {
            let mut a = prev[s];
            if s >= 1 {
                a = logaddexp_exact(a, prev[s - 1]);
            }
            if g.skip[s] {
                a = logaddexp_exact(a, prev[s - 2]);
            }
            cur[s] = a + e[s];
        }
    }

    fn exact_beta_step(g: &Graph, beta: &mut [f32], e_next: &[f32], nxt: &mut [f32]) {
        let n = g.s_len;
        for s in 0..n {
            nxt[s] = beta[s] + e_next[s];
        }
        for s in 0..n {
            let mut b = nxt[s];
            if s + 1 < n {
                b = logaddexp_exact(b, nxt[s + 1]);
            }
            if s + 2 < n && g.skip[s + 2] {
                b = logaddexp_exact(b, nxt[s + 2]);
            }
            beta[s] = b;
        }
    }

    /// The straightforward version: exact log-sum-exp, whole
    /// posterior matrix, forward Viterbi, backtrace.
    fn dense(
        em: &Emissions,
        ids: &[u32],
        inter_word: &[bool],
        blank: usize,
        bias: f32,
        pen: f32,
        zones: Option<&Zones>,
    ) -> Option<PhoneSpans> {
        let g = Graph::new(em, ids, inter_word, blank, bias, pen, zones)?;
        let (t_len, s_len, l) = (g.t_len, g.s_len, ids.len());
        let mut scratch = Vec::new();
        let mut e = vec![0f32; s_len];
        let mut post = vec![NEG_INF; t_len * s_len];
        g.emit(0, &mut e, &mut scratch);
        g.alpha_first(&e, &mut post[..s_len]);
        for t in 1..t_len {
            g.emit(t, &mut e, &mut scratch);
            let (prev, cur) = post.split_at_mut(t * s_len);
            exact_alpha_step(&g, &prev[(t - 1) * s_len..], &e, &mut cur[..s_len]);
        }
        let last = &post[(t_len - 1) * s_len..];
        let total = logaddexp_exact(last[s_len - 1], last[s_len - 2]);
        let mut beta = vec![NEG_INF; s_len];
        beta[s_len - 1] = 0.0;
        beta[s_len - 2] = 0.0;
        let mut nxt = vec![0f32; s_len];
        for t in (0..t_len).rev() {
            if t < t_len - 1 {
                g.emit(t + 1, &mut e, &mut scratch);
                exact_beta_step(&g, &mut beta, &e, &mut nxt);
            }
            for s in 0..s_len {
                let x = &mut post[t * s_len + s];
                *x = (*x + beta[s] - total).clamp(-40.0, 0.0).exp();
            }
        }
        let mut back = vec![0u8; t_len * s_len];
        let mut prev = vec![NEG_INF; s_len];
        prev[0] = post[0];
        prev[1] = post[1];
        let mut cur = vec![0f32; s_len];
        for t in 1..t_len {
            for s in 0..s_len {
                let (mut best, mut b) = (prev[s], 0u8);
                if s >= 1 && prev[s - 1] > best {
                    best = prev[s - 1];
                    b = 1;
                }
                if g.skip[s] && prev[s - 2] > best {
                    best = prev[s - 2];
                    b = 2;
                }
                cur[s] = best + post[t * s_len + s];
                back[t * s_len + s] = b;
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        let mut state = if prev[s_len - 2] > prev[s_len - 1] { s_len - 2 } else { s_len - 1 };
        let mut starts = vec![usize::MAX; l];
        let mut ends = vec![usize::MAX; l];
        for t in (0..t_len).rev() {
            if state % 2 == 1 {
                let p = state / 2;
                if ends[p] == usize::MAX {
                    ends[p] = t + 1;
                }
                starts[p] = t;
            }
            state -= back[t * s_len + state] as usize;
        }
        Some(g.spans(starts, ends))
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn unit(&mut self) -> f32 {
            self.next() as f32 / (1u64 << 31) as f32
        }
    }

    /// Frame scores where the phones really are there, in order, with noise and silence around.
    fn case(
        seed: u64,
        frames: usize,
        phones: usize,
        vocab: usize,
    ) -> (Emissions, Vec<u32>, Vec<bool>) {
        let mut r = Lcg(seed);
        let ids: Vec<u32> =
            (0..phones).map(|_| 2 + (r.next() % (vocab as u64 - 2)) as u32).collect();
        let inter: Vec<bool> =
            (0..=phones).map(|i| i == 0 || i == phones || r.next().is_multiple_of(3)).collect();
        let mut lp = vec![0f32; frames * vocab];
        for t in 0..frames {
            let truth = (t * phones / frames).min(phones - 1);
            let row = &mut lp[t * vocab..(t + 1) * vocab];
            for (v, x) in row.iter_mut().enumerate() {
                *x = r.unit() * 3.0
                    + if v as u32 == ids[truth] {
                        4.0
                    } else if v == 0 {
                        2.0
                    } else {
                        0.0
                    };
            }
            let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let lse = max + row.iter().map(|x| (x - max).exp()).sum::<f32>().ln();
            row.iter_mut().for_each(|x| *x -= lse);
        }
        (Emissions { frames, vocab, frame_sec: 0.02, log_probs: lp }, ids, inter)
    }

    #[test]
    fn coarse_alignment_preserves_repeats_and_instrumental_breaks() {
        for seed in [15, 83] {
            let (mut em, ids, inter) = case(seed, 1900, 384, 16);
            let mut silence = vec![-16.0; 1300 * em.vocab];
            for row in silence.chunks_exact_mut(em.vocab) {
                row[0] = 0.0;
            }
            em.log_probs.splice(700 * em.vocab..700 * em.vocab, silence);
            em.frames += 1300;
            let expected = forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).unwrap();
            let actual = banded::forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).unwrap();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn checkpointed_matches_the_dense_decoder() {
        for seed in 0..40 {
            let frames = 50 + (seed as usize * 37) % 400;
            let phones = 3 + (seed as usize * 13) % (frames / 3);
            let (em, ids, inter) = case(seed, frames, phones, 12);
            // Zones from a first pass over lines of 7 phones, as `Decoder::align` builds them.
            let first = forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).unwrap();
            let line_of: Vec<usize> = (0..phones).map(|i| i / 7).collect();
            let cfg = LineZones { margin_sec: 0.1, ..LineZones::default() };
            let zones = line_zones(&first, &line_of, &cfg, em.frame_sec);
            for (bias, pen, z) in
                [(0.0, 0.0, None), (0.0, 0.5, None), (0.7, 0.5, None), (0.0, 0.5, Some(&zones))]
            {
                assert_eq!(
                    banded::forced_align(&em, &ids, &inter, 0, bias, pen, z),
                    forced_align(&em, &ids, &inter, 0, bias, pen, z)
                );
                assert_eq!(
                    forced_align(&em, &ids, &inter, 0, bias, pen, z),
                    dense(&em, &ids, &inter, 0, bias, pen, z),
                    "seed {seed}, {frames} frames, {phones} phones, bias {bias}, pen {pen}, zones {}",
                    z.is_some()
                );
            }
        }
    }

    #[test]
    fn zero_boost_is_the_plain_decoder() {
        let (em, ids, inter) = case(5, 600, 90, 16);
        let plain = forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).unwrap();
        let line_of: Vec<usize> = (0..ids.len()).map(|i| i / 9).collect();
        let cfg = LineZones { boost: 0.0, ..LineZones::default() };
        let zones = line_zones(&plain, &line_of, &cfg, em.frame_sec);
        assert_eq!(
            banded::forced_align(&em, &ids, &inter, 0, 0.0, 0.5, Some(&zones)).unwrap(),
            plain
        );
    }

    #[test]
    fn line_zones_use_quantiles_and_margin() {
        // Line 0: starts 10, 20, 30, 40, 1000 (one stray phone); line 1: one phone.
        let spans = PhoneSpans {
            starts: vec![10, 20, 30, 40, 1000, 2000],
            ends: vec![15, 25, 35, 45, 1005, 2010],
        };
        let cfg = LineZones { quantile: 0.2, margin_sec: 0.2, ..LineZones::default() };
        let z = line_zones(&spans, &[0, 0, 0, 0, 0, 1], &cfg, 0.02);
        // numpy: quantile(starts, 0.2) = 18 → 18 − 10 = 8; quantile(ends, 0.8) = 237.00000000000017
        // (0.8 is inexact), whose ceiling is 238 → 248.
        assert_eq!(z.lo, vec![8, 8, 8, 8, 8, 1990]);
        assert_eq!(z.hi, vec![248, 248, 248, 248, 248, 2020]);
    }

    #[test]
    fn a_boosted_zone_pulls_a_phone_in() {
        // The phone sounds clearly at frames 10..20 and faintly at 60..70: the plain decoder takes
        // the clear one, a zone over 55..75 the faint one.
        let vocab = 4;
        let mut lp = vec![-6f32; 100 * vocab];
        for (t, row) in lp.chunks_exact_mut(vocab).enumerate() {
            (row[0], row[2]) = match t {
                10..20 => (-3.0, -0.1),
                60..70 => (-1.5, -1.0),
                _ => (-0.1, -6.0),
            };
        }
        let em = Emissions { frames: 100, vocab, frame_sec: 0.02, log_probs: lp };
        let inside =
            |s: &PhoneSpans, a, b| a <= s.starts[0] && s.starts[0] < s.ends[0] && s.ends[0] <= b;
        let plain = banded::forced_align(&em, &[2], &[true, true], 0, 0.0, 0.5, None).unwrap();
        assert!(inside(&plain, 10, 20), "{plain:?}");
        let zones = Zones { lo: vec![55], hi: vec![75], boost: 4.0 };
        let s = banded::forced_align(&em, &[2], &[true, true], 0, 0.0, 0.5, Some(&zones)).unwrap();
        assert!(inside(&s, 60, 70), "{s:?}");
    }

    #[test]
    fn too_few_frames_doubles_or_refuses() {
        let (em, ids, inter) = case(7, 30, 25, 12);
        let s = forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).unwrap();
        assert_eq!(Some(s.clone()), banded::forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None));
        assert_eq!(Some(s.clone()), dense(&em, &ids, &inter, 0, 0.0, 0.5, None));
        assert!(s.starts.windows(2).all(|w| w[0] <= w[1]) && s.ends.iter().all(|&e| e <= 30));
        let (em, ids, inter) = case(8, 10, 25, 12);
        assert!(forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).is_none());
        assert!(banded::forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).is_none());
    }

    #[test]
    fn every_phone_gets_a_span_in_order() {
        let (em, ids, inter) = case(3, 1000, 120, 20);
        let s = forced_align(&em, &ids, &inter, 0, 0.0, 0.5, None).unwrap();
        for i in 0..ids.len() {
            assert!(s.starts[i] < s.ends[i] && s.ends[i] <= 1000);
            if i > 0 {
                assert!(s.starts[i] >= s.ends[i - 1]);
            }
        }
    }
}
