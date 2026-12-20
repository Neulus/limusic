//! Any decoded audio to the 16 kHz mono the model expects.

use anyhow::{bail, Context, Result};
use rubato::{FftFixedIn, Resampler};

/// Interleaved `channels`-channel samples at `rate` Hz to 16 kHz mono.
pub fn to_16k_mono(interleaved: &[f32], channels: usize, rate: u32) -> Result<Vec<f32>> {
    let channels = channels.max(1);
    let mono: Vec<f32> = if channels == 1 {
        interleaved.to_vec()
    } else {
        interleaved
            .chunks_exact(channels)
            .map(|f| f.iter().sum::<f32>() / channels as f32)
            .collect()
    };
    resample(&mono, rate, 16_000)
}

/// A WAV file (float or integer PCM, any rate and channel count, e.g. `player::decode_to_wav`'s
/// 44.1 kHz stereo float) as 16 kHz mono.
pub fn read_wav_16k(path: &std::path::Path) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path).context("opening the decoded audio")?;
    let spec = reader.spec();
    if spec.channels == 0 {
        bail!("the decoded audio has no channels");
    }
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()?
        }
    };
    if spec.channels == 1 && spec.sample_rate == 16_000 {
        return Ok(samples);
    }
    to_16k_mono(&samples, spec.channels as usize, spec.sample_rate)
}

pub fn resample(mono: &[f32], from: u32, to: u32) -> Result<Vec<f32>> {
    if from == to {
        return Ok(mono.to_vec());
    }
    const CHUNK: usize = 4096;
    let mut rs = FftFixedIn::<f32>::new(from as usize, to as usize, CHUNK, 2, 1)?;
    let delay = rs.output_delay();
    let expected = (mono.len() as u64 * to as u64 / from as u64) as usize;
    let mut out = Vec::with_capacity(expected + delay + CHUNK);
    let mut pos = 0;
    while pos + rs.input_frames_next() <= mono.len() {
        let n = rs.input_frames_next();
        out.extend_from_slice(&rs.process(&[&mono[pos..pos + n]], None)?[0]);
        pos += n;
    }
    if pos < mono.len() {
        out.extend_from_slice(&rs.process_partial(Some(&[&mono[pos..]]), None)?[0]);
    }
    // Flush the filter's tail so the last `delay` samples come out, then drop the leading delay.
    while out.len() < expected + delay {
        let tail = rs.process_partial::<&[f32]>(None, None)?;
        if tail[0].is_empty() {
            break;
        }
        out.extend_from_slice(&tail[0]);
    }
    let end = (delay + expected).min(out.len());
    Ok(out[delay.min(end)..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_length_and_timing() {
        // A click at 1.0 s must stay at 1.0 s.
        let mut x = vec![0f32; 44_100 * 3];
        x[44_100] = 1.0;
        let y = resample(&x, 44_100, 16_000).unwrap();
        assert_eq!(y.len(), 48_000);
        let peak = y.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap().0;
        assert!((peak as i64 - 16_000).abs() <= 2, "peak at {peak}");
    }
}
