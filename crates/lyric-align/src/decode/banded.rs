//! Same posterior objective as `super::forced_align`, restricted to a corridor around
//! the coarse transcript alignment. The original decoder remains the rollback/reference.
use super::{logaddexp, Choices, Emissions, Graph, PhoneSpans, Zones, NEG_INF, POST_FLOOR};
use crate::guide;

const WIDTH: usize = 256;

pub(crate) fn forced_align(
    em: &Emissions,
    ids: &[u32],
    inter_word: &[bool],
    blank: usize,
    bias: f32,
    penalty: f32,
    zones: Option<&Zones>,
) -> Option<PhoneSpans> {
    if ids.is_empty() {
        return Some(PhoneSpans { starts: vec![], ends: vec![] });
    }
    let graph = Graph::new(em, ids, inter_word, blank, bias, penalty, zones)?;
    let mut width = WIDTH.min(graph.s_len);
    let centers = if width < graph.s_len {
        guide::centers(em, ids, blank, graph.split, true)
    } else {
        vec![0; graph.t_len]
    };
    loop {
        let left: Vec<_> = centers
            .iter()
            .map(|&p| (2 * p).saturating_sub(width / 2).min(graph.s_len - width))
            .collect();
        if let Some(spans) = refine(&graph, &left, width) {
            return Some(spans);
        }
        if width == graph.s_len {
            return None;
        }
        width = (width * 2).min(graph.s_len);
    }
}

// Four guard cells let consecutive rows move by 0, 1 or 2 states. Outside the window
// neither a stay nor a skip is reachable. Keep the original blank-bias normalization.
fn emit(g: &Graph, t: usize, start: usize, out: &mut [f32]) {
    let row = g.em.row(t / g.split);
    let mut norm = 0.0;
    if g.blank_bias != 0.0 {
        let values =
            row.iter().enumerate().map(|(i, &v)| if i == g.blank { v + g.blank_bias } else { v });
        let max = values.clone().fold(f32::NEG_INFINITY, f32::max);
        norm = max + values.map(|x| (x - max).exp()).sum::<f32>().ln();
    }
    for (i, e) in out.iter_mut().enumerate() {
        let s = start + i;
        let id = g.ext[s];
        let bias = if id == g.blank { g.blank_bias } else { 0.0 };
        *e = (row[id] + bias - norm) + g.pen[s] + g.bonus(t, s);
    }
}

fn forward(g: &Graph, left: &[usize], t: usize, prev: &[f32], row: &mut [f32]) {
    let width = row.len() - 4;
    let out = &mut row[2..2 + width];
    emit(g, t, left[t], out);
    if t == 0 {
        out[2..].fill(NEG_INF);
        return;
    }
    let delta = left[t] - left[t - 1];
    for (i, x) in out.iter_mut().enumerate() {
        let j = i + 2 + delta;
        let mut a = logaddexp(prev[j], prev[j - 1]);
        if g.skip[left[t] + i] {
            a = logaddexp(a, prev[j - 2]);
        }
        *x += a;
    }
}

fn refine(g: &Graph, left: &[usize], width: usize) -> Option<PhoneSpans> {
    let rows = g.t_len;
    let stride = width + 4;
    // Keep short bands in memory; checkpoint larger ones and replay a block at a time.
    let block =
        if rows * stride <= 4_000_000 { rows } else { (rows as f64).sqrt().ceil() as usize };
    let mut alpha = vec![NEG_INF; block * stride];
    let mut checkpoint = Vec::with_capacity((rows.div_ceil(block) - 1) * stride);
    for t in 0..rows {
        let i = t % block;
        let (past, cur) = alpha.split_at_mut(i * stride);
        let prev = if t == 0 {
            &[][..]
        } else if i == 0 {
            checkpoint.extend_from_slice(&cur[cur.len() - stride..]);
            &checkpoint[checkpoint.len() - stride..]
        } else {
            &past[past.len() - stride..]
        };
        forward(g, left, t, prev, &mut cur[..stride]);
    }
    let end = ((rows - 1) % block) * stride + 2 + width;
    let total = logaddexp(alpha[end - 1], alpha[end - 2]);
    if total <= NEG_INF / 2.0 {
        return None;
    }
    let mut choices = Choices::new(rows * width);
    let mut beta = vec![NEG_INF; stride];
    let mut next = vec![NEG_INF; stride];
    let mut v = vec![NEG_INF; stride];
    let mut v_next = vec![NEG_INF; stride];
    for c in (0..rows.div_ceil(block)).rev() {
        let first = c * block;
        let end = (first + block).min(rows);
        if end != rows {
            for t in first..end {
                let (past, cur) = alpha.split_at_mut((t - first) * stride);
                let prev = if t == 0 {
                    &[][..]
                } else if t == first {
                    &checkpoint[(c - 1) * stride..c * stride]
                } else {
                    &past[past.len() - stride..]
                };
                forward(g, left, t, prev, &mut cur[..stride]);
            }
        }
        for t in (first..end).rev() {
            let offset = (t - first) * stride + 2;
            let a = &alpha[offset..offset + width];
            if t + 1 == rows {
                for i in width - 2..width {
                    beta[i + 2] = 0.0;
                    v[i + 2] = (a[i] - total).clamp(-40.0, 0.0).exp();
                }
                continue;
            }
            emit(g, t + 1, left[t + 1], &mut next[2..2 + width]);
            for j in 2..width + 2 {
                next[j] += beta[j];
            }
            let delta = left[t + 1] - left[t];
            for i in 0..width {
                let j = i + 2 - delta;
                let s = left[t] + i;
                let skip = s + 2 < g.s_len && g.skip[s + 2];
                let mut b = logaddexp(next[j], next[j + 1]);
                if skip {
                    b = logaddexp(b, next[j + 2]);
                }
                beta[i + 2] = b;
                let x = a[i] + b - total;
                let post = if x <= -40.0 { POST_FLOOR } else { x.min(0.0).exp() };
                let (mut best, mut ch) = (v[j], 0);
                if v[j + 1] > best {
                    best = v[j + 1];
                    ch = 1;
                }
                if skip && v[j + 2] > best {
                    best = v[j + 2];
                    ch = 2;
                }
                v_next[i + 2] = best + post;
                choices.set(t * width + i, ch);
            }
            std::mem::swap(&mut v, &mut v_next);
        }
    }
    let mut state = usize::from(v[3] > v[2]);
    let mut starts = vec![usize::MAX; g.s_len / 2];
    let mut ends = vec![0; starts.len()];
    for (t, &lo) in left.iter().enumerate() {
        let i = state - lo;
        // Contact with an artificial edge suggests the guide cut off a plausible path.
        if (lo != 0 && i < 4) || (lo + width < g.s_len && i + 4 >= width) {
            return None;
        }
        if state % 2 == 1 {
            let p = state / 2;
            starts[p] = starts[p].min(t);
            ends[p] = t + 1;
        }
        state += choices.get(t * width + i);
    }
    Some(g.spans(starts, ends))
}
