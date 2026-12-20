//! Which of several lyrics to show for a recording: the one already shown unless another is a
//! different lyric that fits the audio clearly better.
//!
//! Providers mostly send the same words with small differences (an ad-lib written out or left
//! out, a spelling). Those change the fit cost a lot when the missing word is a held note, but
//! switching for them would only reset the translation and reload the lyric mid-song. So a
//! candidate replaces the shown lyric only when its phones differ from it by more than
//! [`SAME_LYRIC`] and it fits at least [`MIN_GAIN`] better than the shown words do, counting a
//! same-words candidate's fit as theirs (the shown words with an ad-lib more fit that well); or
//! when the shown lyric is not this song at all.

use crate::Fit;

/// Reject a candidate above this greedy phone distance as a likely different song.
pub const WRONG_SONG: f32 = 0.78;
/// Two lyrics whose phone sequences differ by at most this share (edit distance over the longer)
/// are the same lyric.
pub const SAME_LYRIC: f32 = 0.1;
/// Fit-cost improvement (per frame) a different lyric needs over the shown words to replace them.
pub const MIN_GAIN: f32 = 0.02;

/// A candidate's fit and its normalized phone edit distance from the displayed lyric.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candidate {
    pub fit: Fit,
    pub distance: f32,
}

/// Why [`choose`] kept or replaced the shown lyric.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The shown lyric fits best, or nothing else is plausibly this song.
    Best,
    /// Another candidate fits better but has the same words.
    SameLyric,
    /// Another candidate is a different lyric but fits less than [`MIN_GAIN`] better than the
    /// shown words.
    CloseEnough,
    /// Replace with the candidate at this index: the shown lyric is another song.
    WrongSong(usize),
    /// Replace with the candidate at this index: a different lyric that fits clearly better.
    Better(usize),
}

impl Verdict {
    pub fn replacement(self) -> Option<usize> {
        match self {
            Verdict::WrongSong(i) | Verdict::Better(i) => Some(i),
            _ => None,
        }
    }
}

fn plausible(f: &Fit) -> bool {
    f.fit_cost.is_finite() && f.greedy_distance <= WRONG_SONG
}

/// `shown` is the lyric on screen; `others` the alternatives, indexed in the verdict.
pub fn choose(shown: Fit, others: &[Candidate]) -> Verdict {
    let Some((i, best)) = others
        .iter()
        .enumerate()
        .filter(|(_, c)| plausible(&c.fit))
        .min_by(|a, b| a.1.fit.fit_cost.total_cmp(&b.1.fit.fit_cost))
    else {
        return Verdict::Best;
    };
    if !plausible(&shown) {
        return Verdict::WrongSong(i);
    }
    if best.fit.fit_cost >= shown.fit_cost {
        return Verdict::Best;
    }
    if best.distance <= SAME_LYRIC {
        return Verdict::SameLyric;
    }
    let shown_words = others
        .iter()
        .filter(|c| c.distance <= SAME_LYRIC && plausible(&c.fit))
        .map(|c| c.fit.fit_cost)
        .fold(shown.fit_cost, f32::min);
    if shown_words - best.fit.fit_cost < MIN_GAIN {
        Verdict::CloseEnough
    } else {
        Verdict::Better(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(greedy_distance: f32, fit_cost: f32) -> Fit {
        Fit { greedy_distance, fit_cost }
    }

    fn cand(gd: f32, cost: f32, distance: f32) -> Candidate {
        Candidate { fit: fit(gd, cost), distance }
    }

    #[test]
    fn the_shown_lyric_stays_unless_another_is_clearly_better_and_different() {
        let shown = fit(0.6, 0.19);
        // The same words with a held "あぁ" written out: fits much better, still the same lyric.
        assert_eq!(choose(shown, &[cand(0.6, 0.16, 0.01)]), Verdict::SameLyric);
        // A different lyric, barely better.
        assert_eq!(choose(shown, &[cand(0.6, 0.18, 0.3)]), Verdict::CloseEnough);
        // A different lyric (the chorus the shown one leaves out), clearly better.
        assert_eq!(
            choose(shown, &[cand(0.6, 0.30, 0.0), cand(0.6, 0.12, 0.2)]),
            Verdict::Better(1)
        );
        // Nothing better.
        assert_eq!(choose(shown, &[cand(0.6, 0.25, 0.4)]), Verdict::Best);
    }

    #[test]
    fn a_different_lyric_must_beat_the_shown_words_with_their_ad_libs() {
        // Seen live: LyricsPlus shown (0.813); LRCLIB has the same words plus a little (0.767);
        // Netease other words (21% of phones) that fit no better than LRCLIB's. Keep LyricsPlus.
        let shown = fit(0.713, 0.813);
        let others = [cand(0.704, 0.767, 0.039), cand(0.708, 0.765, 0.216)];
        assert_eq!(choose(shown, &others), Verdict::CloseEnough);
        // Without the same-words candidate, Netease's gain over the shown lyric counts.
        assert_eq!(choose(shown, &others[1..]), Verdict::Better(0));
    }

    #[test]
    fn another_song_is_replaced_and_never_chosen() {
        let wrong = fit(0.9, 0.5);
        assert_eq!(
            choose(wrong, &[cand(0.85, 0.1, 0.9), cand(0.6, 0.49, 0.9)]),
            Verdict::WrongSong(1)
        );
        assert_eq!(choose(wrong, &[cand(0.85, 0.1, 0.9)]), Verdict::Best);
        assert_eq!(choose(fit(0.6, 0.2), &[cand(0.9, 0.01, 0.9)]), Verdict::Best);
        // A lyric that cannot fit the recording at all is no candidate.
        assert_eq!(choose(fit(0.6, 0.2), &[cand(0.5, f32::INFINITY, 0.9)]), Verdict::Best);
        assert_eq!(choose(fit(0.6, f32::INFINITY), &[cand(0.6, 0.3, 0.9)]), Verdict::WrongSong(0));
    }
}
