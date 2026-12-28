use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use libmpv2::events::{Event, EventContext};
use libmpv2::Mpv;

/// Decodes any audio file or URL to a WAV file using a separate temporary libmpv instance.
///
/// A separate instance is used because configuring mpv for PCM output (`ao=pcm`) alters
/// global audio parameters and output redirection for that instance. Isolating this in a
/// dedicated `Mpv` object prevents any interference with the player's active playback decks.
pub fn decode_to_wav(
    input: &str,
    out_wav: &Path,
    headers: &std::collections::HashMap<String, String>,
    cancel: &AtomicBool,
    // Stop decoding after this many seconds (mpv's `end`), so a track too long to process never
    // fills the disk with a multi-GB WAV first. `None` decodes everything.
    max_secs: Option<f64>,
) -> anyhow::Result<()> {
    decode(input, out_wav, headers, cancel, max_secs, 44100, "stereo")
}

/// Let mpv downmix and resample at decode time instead of writing a stereo intermediate.
pub fn decode_speech_wav(
    input: &str,
    out_wav: &Path,
    headers: &std::collections::HashMap<String, String>,
    cancel: &AtomicBool,
    max_secs: Option<f64>,
) -> anyhow::Result<()> {
    decode(input, out_wav, headers, cancel, max_secs, 16000, "mono")
}

fn decode(
    input: &str,
    out_wav: &Path,
    headers: &std::collections::HashMap<String, String>,
    cancel: &AtomicBool,
    max_secs: Option<f64>,
    rate: i64,
    channels: &str,
) -> anyhow::Result<()> {
    let mpv = Mpv::new().map_err(|e| anyhow::anyhow!("{}", e))?;
    super::check_certificates(&mpv).map_err(|e| anyhow::anyhow!("{}", e))?;

    if let Some(ua) = headers.get("User-Agent").or_else(|| headers.get("user-agent")) {
        mpv.set_property("user-agent", ua.as_str()).map_err(|e| anyhow::anyhow!("{}", e))?;
    }
    let fields: String = headers
        .iter()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case("user-agent") && !k.eq_ignore_ascii_case("http-proxy")
        })
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join(",");
    if !fields.is_empty() {
        mpv.set_property("http-header-fields", fields.as_str())
            .map_err(|e| anyhow::anyhow!("{}", e))?;
    }
    if let Some(proxy) = headers.get("http-proxy").or_else(|| headers.get("HTTP-PROXY")) {
        mpv.set_property("http-proxy", proxy.as_str()).map_err(|e| anyhow::anyhow!("{}", e))?;
    }

    mpv.set_property("vid", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("ao", "pcm").map_err(|e| anyhow::anyhow!("{}", e))?;
    let path_str = out_wav.to_str().ok_or_else(|| anyhow::anyhow!("invalid output path"))?;
    mpv.set_property("ao-pcm-file", path_str).map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("ao-pcm-waveheader", "yes").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("audio-samplerate", rate).map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("audio-channels", channels).map_err(|e| anyhow::anyhow!("{}", e))?;
    if mpv.set_property("audio-format", "floatp").is_err() {
        mpv.set_property("audio-format", "float").map_err(|e| anyhow::anyhow!("{}", e))?;
    }
    mpv.set_property("untimed", "yes").map_err(|e| anyhow::anyhow!("{}", e))?;
    if let Some(secs) = max_secs {
        mpv.set_property("end", format!("{secs:.0}").as_str())
            .map_err(|e| anyhow::anyhow!("{}", e))?;
    }
    mpv.set_property("idle", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("cache", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("audio-display", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("terminal", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("config", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("load-scripts", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("ytdl", "no").map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("volume", 100.0).map_err(|e| anyhow::anyhow!("{}", e))?;
    mpv.set_property("af", "").map_err(|e| anyhow::anyhow!("{}", e))?;

    mpv.command("loadfile", &[&super::quoted(input), "replace"])
        .map_err(|e| anyhow::anyhow!("{}", super::friendly_error(&e)))?;

    let mut ev = EventContext::new(mpv.ctx);
    ev.disable_deprecated_events().ok();

    let mut result = Ok(());
    loop {
        if cancel.load(Ordering::Relaxed) {
            result = Err(anyhow::anyhow!("cancelled"));
            break;
        }
        match ev.wait_event(0.1) {
            Some(Ok(Event::EndFile(reason))) => {
                match reason as i32 {
                    0 => break, // EOF
                    other if other == 4 => {
                        result =
                            Err(anyhow::anyhow!("mpv decoding failed with error reason {other}"));
                        break;
                    }
                    other => {
                        if other != 0 {
                            result = Err(anyhow::anyhow!("mpv decoding ended with reason {other}"));
                        }
                        break;
                    }
                }
            }
            Some(Err(e)) => {
                result = Err(anyhow::anyhow!("{}", super::friendly_error(&e)));
                break;
            }
            _ => {}
        }
    }

    drop(mpv); // finalize WAV file header before returning

    if cancel.load(Ordering::Relaxed) || result.is_err() {
        let _ = std::fs::remove_file(out_wav);
        if cancel.load(Ordering::Relaxed) && result.is_ok() {
            return Err(anyhow::anyhow!("cancelled"));
        }
    }

    result
}

#[test]
fn speech_decode_keeps_cue_position_and_outputs_mono() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("stereo.wav");
    let output = tmp.path().join("speech.wav");
    let mut w = hound::WavWriter::create(
        &input,
        hound::WavSpec {
            channels: 2,
            sample_rate: 44100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for i in 0..44100 {
        w.write_sample(if i == 22050 { 20000i16 } else { 0 }).unwrap();
        w.write_sample(0i16).unwrap();
    }
    w.finalize().unwrap();
    decode_speech_wav(
        input.to_str().unwrap(),
        &output,
        &Default::default(),
        &AtomicBool::new(false),
        None,
    )
    .unwrap();
    let mut wav = hound::WavReader::open(output).unwrap();
    assert_eq!((wav.spec().channels, wav.spec().sample_rate), (1, 16000));
    let (peak, amplitude) = wav
        .samples::<f32>()
        .map(|s| s.unwrap().abs())
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    assert!(amplitude > 0.01 && peak.abs_diff(8000) <= 2);
}
