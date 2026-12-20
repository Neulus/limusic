//! Whisper's log-mel spectrogram of one 30 s chunk, the model input.
//!
//! Matches the model's training front end (Whisper's log-mel, padded to 30 s): zero-pad to 30 s, reflect-pad
//! by n_fft/2, periodic Hann window, |rFFT|², drop the last STFT frame, Slaney mel filterbank,
//! log10 clamped at 1e-10, floor at (max − 8), then (x + 4) / 4.

use realfft::RealFftPlanner;
use std::sync::Arc;

pub struct LogMel {
    n_fft: usize,
    hop: usize,
    n_mels: usize,
    chunk_samples: usize,
    frames: usize,
    window: Vec<f32>,
    /// Slaney triangles overlap only adjacent filters. Store just the nonzero weights per bin.
    filters: Vec<(usize, f32)>,
    offsets: Vec<usize>,
    fft: Arc<dyn realfft::RealToComplex<f32>>,
}

impl LogMel {
    pub fn new(
        n_fft: usize,
        hop: usize,
        n_mels: usize,
        chunk_samples: usize,
        frames: usize,
        weights: &[f32],
    ) -> LogMel {
        assert_eq!(weights.len(), (n_fft / 2 + 1) * n_mels);
        let mut filters = Vec::new();
        let mut offsets = vec![0];
        for bin in weights.chunks_exact(n_mels) {
            filters.extend(bin.iter().copied().enumerate().filter(|&(_, w)| w != 0.0));
            offsets.push(filters.len());
        }
        let window = (0..n_fft)
            .map(|n| {
                (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / n_fft as f64).cos()) as f32
            })
            .collect();
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n_fft);
        LogMel { n_fft, hop, n_mels, chunk_samples, frames, window, filters, offsets, fft }
    }

    /// Log-mel of `samples` (at most one chunk, 16 kHz mono), time-major `frames × n_mels`, written
    /// into `out`.
    pub fn compute(&self, samples: &[f32], out: &mut [f32]) {
        assert!(samples.len() <= self.chunk_samples);
        assert_eq!(out.len(), self.frames * self.n_mels);
        let pad = self.n_fft / 2;
        let n = self.chunk_samples;
        // Reflect padding of the zero-padded chunk, without building it: index into a virtual
        // signal of length n.
        let at = |i: isize| -> f32 {
            let j = if i < 0 {
                -i
            } else if i >= n as isize {
                2 * (n as isize - 1) - i
            } else {
                i
            } as usize;
            samples.get(j).copied().unwrap_or(0.0)
        };
        let mut frame = self.fft.make_input_vec();
        let mut spec = self.fft.make_output_vec();
        let mut scratch = self.fft.make_scratch_vec();
        let mut max = f32::NEG_INFINITY;
        for t in 0..self.frames {
            let start = (t * self.hop) as isize - pad as isize;
            for (k, v) in frame.iter_mut().enumerate() {
                *v = at(start + k as isize) * self.window[k];
            }
            self.fft
                .process_with_scratch(&mut frame, &mut spec, &mut scratch)
                .expect("FFT sizes are fixed at construction");
            let row = &mut out[t * self.n_mels..(t + 1) * self.n_mels];
            row.fill(0.0);
            for (b, c) in spec.iter().enumerate() {
                let p = c.re * c.re + c.im * c.im;
                for &(i, w) in &self.filters[self.offsets[b]..self.offsets[b + 1]] {
                    row[i] += p * w;
                }
            }
            for v in row.iter_mut() {
                *v = v.max(1e-10).log10();
                max = max.max(*v);
            }
        }
        let floor = max - 8.0;
        for v in out.iter_mut() {
            *v = (v.max(floor) + 4.0) / 4.0;
        }
    }
}
