//! Coarse alignment on the greedy CTC transcript. Hirschberg splits give ordered landmarks
//! without storing a transcript × lyric edit matrix. Silence retains its real frame positions.
use crate::Emissions;
use std::collections::HashMap;

// Myers' bit-vector recurrence, carrying the addition and both shifts across 64-bit blocks.
// Each set bit in plus/minus represents a +1/-1 horizontal difference in the final DP row.
fn costs(text: &[u32], pattern: &[u32], reverse: bool) -> Vec<usize> {
    let blocks = pattern.len().div_ceil(64);
    let mut masks = HashMap::new();
    for i in 0..pattern.len() {
        let token = pattern[if reverse { pattern.len() - 1 - i } else { i }];
        masks.entry(token).or_insert_with(|| vec![0u64; blocks])[i / 64] |= 1 << (i % 64);
    }
    let zero = vec![0; blocks];
    let mut plus = vec![u64::MAX; blocks];
    let mut minus = vec![0u64; blocks];
    for i in 0..text.len() {
        let token = text[if reverse { text.len() - 1 - i } else { i }];
        let eq = masks.get(&token).unwrap_or(&zero);
        let (mut carry, mut hp, mut hn) = (0, 1, 0);
        for j in 0..blocks {
            let (p, n) = (plus[j], minus[j]);
            let x = eq[j] | n;
            let (sum, c1) = (eq[j] & p).overflowing_add(p);
            let (sum, c2) = sum.overflowing_add(carry);
            carry = (c1 || c2) as u64;
            let d = (sum ^ p) | eq[j];
            let pos = n | !(d | p);
            let neg = p & d;
            let pp = (pos << 1) | hp;
            let nn = (neg << 1) | hn;
            hp = pos >> 63;
            hn = neg >> 63;
            plus[j] = nn | !(x | pp);
            minus[j] = pp & x;
        }
    }
    let mut row = Vec::with_capacity(pattern.len() + 1);
    let mut value = text.len();
    row.push(value);
    for i in 0..pattern.len() {
        let bit = 1 << (i % 64);
        value += usize::from(plus[i / 64] & bit != 0);
        value -= usize::from(minus[i / 64] & bit != 0);
        row.push(value);
    }
    row
}

pub(crate) fn distance(a: &[u32], b: &[u32]) -> usize {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[prefix..], &b[prefix..]);
    let suffix = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[..a.len() - suffix], &b[..b.len() - suffix]);
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if short.is_empty() {
        return long.len();
    }
    costs(long, short, false)[short.len()]
}

fn landmarks(audio: &[u32], ids: &[u32], t: usize, p: usize, out: &mut Vec<(usize, usize)>) {
    if audio.len() <= 32 || ids.len() <= 16 {
        return;
    }
    let mid = audio.len() / 2;
    let split = {
        let left = costs(&audio[..mid], ids, false);
        let right = costs(&audio[mid..], ids, true);
        (0..=ids.len())
            .min_by_key(|&i| (left[i] + right[ids.len() - i], i.abs_diff(ids.len() / 2)))
            .unwrap()
    };
    landmarks(&audio[..mid], &ids[..split], t, p, out);
    out.push((t + mid, p + split));
    landmarks(&audio[mid..], &ids[split..], t + mid, p + split, out);
}

/// Estimated number of phones consumed per frame. The guide is not a hard alignment:
/// projection onto feasible slopes keeps a path open even for inserted or missing verses.
pub(crate) fn centers(
    em: &Emissions,
    ids: &[u32],
    blank: usize,
    split: usize,
    ctc: bool,
) -> Vec<usize> {
    let frames = em.frames * split;
    let mut audio = Vec::new();
    let mut times = vec![0];
    let mut prev = usize::MAX;
    for t in 0..em.frames {
        let row = em.row(t);
        let mut best = 0;
        for i in 1..row.len() {
            if row[i] > row[best] {
                best = i;
            }
        }
        if best != blank && best != prev {
            audio.push(best as u32);
            times.push((t + 1) * split);
        }
        prev = best;
    }
    let mut anchors = vec![(0, 0)];
    landmarks(&audio, ids, 0, 0, &mut anchors);
    times.push(frames);
    anchors.push((times.len() - 1, ids.len()));
    // A repeated CTC label needs an extra frame for the intervening blank. Interpolate
    // in these minimum-duration units, not in raw phone count.
    let mut ranks = vec![0usize];
    for i in 0..ids.len() {
        ranks.push(ranks[i] + 1 + usize::from(ctc && i > 0 && ids[i] == ids[i - 1]));
    }
    let total = ranks[ids.len()];
    let mut centers = Vec::with_capacity(frames);
    let (mut rank, mut phone) = (0usize, 0usize);
    for pair in anchors.windows(2) {
        let [(a, p), (b, q)] = [pair[0], pair[1]];
        let len = times[b] - times[a];
        for j in 1..=len {
            let target = ranks[p] + ((ranks[q] - ranks[p]) as u64 * j as u64 / len as u64) as usize;
            let required = total.saturating_sub(frames - centers.len() - 1);
            rank = target.clamp(rank, rank + 1).max(required);
            while phone < ids.len() && ranks[phone + 1] <= rank {
                phone += 1;
            }
            centers.push(phone);
        }
    }
    centers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_rows_match_scalar_edit_distance_across_block_boundaries() {
        let a: Vec<_> = (0..277).map(|i| (i * 7 + i / 13) % 19).collect();
        let b: Vec<_> = (0..203).map(|i| (i * 5 + i / 11) % 17).collect();
        for rev in [false, true] {
            let mut row: Vec<_> = (0..=b.len()).collect();
            for i in 0..a.len() {
                let mut diag = row[0];
                row[0] += 1;
                for j in 0..b.len() {
                    let x = a[if rev { a.len() - 1 - i } else { i }];
                    let y = b[if rev { b.len() - 1 - j } else { j }];
                    let next = (diag + usize::from(x != y)).min(row[j] + 1).min(row[j + 1] + 1);
                    diag = row[j + 1];
                    row[j + 1] = next;
                }
            }
            assert_eq!(costs(&a, &b, rev), row);
        }
        assert_eq!(distance(&a, &a), 0);
        assert_eq!(distance(&a, &a[1..]), 1);
    }
}
