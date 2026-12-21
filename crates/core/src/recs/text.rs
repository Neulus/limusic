//! Text matching for the fallback: normalized keys, query coverage, version words, artist variety.

use std::collections::HashSet;

use innertube::SongItem;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// Lowercase, accents off, apostrophes gone, everything that isn't a letter or digit a space.
/// Letters of every script survive (Hangul included).
pub fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfkd() {
        match c {
            _ if is_combining_mark(c) => {}
            '\'' | '\u{2019}' | '\u{2018}' | '`' => {}
            '&' => out.push_str(" and "),
            _ if c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => out.push(' '),
        }
    }
    let joined = out.split_whitespace().collect::<Vec<_>>().join(" ");
    // NFKD splits precomposed Hangul into jamo; compose it back so "밤편지" stays one syllable run.
    joined.nfc().collect()
}

fn tokens(s: &str) -> Vec<String> {
    norm(s).split(' ').filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

/// First credited artist keeping its display spelling ("IVE, Jay Park" → "IVE",
/// "Orangestar (feat. 夏背 & ルワン)" → "Orangestar").
pub fn primary_artist_display(artists: &str) -> String {
    let lower = artists.to_lowercase();
    let mut end = artists.len();
    for sep in [
        ", ", " & ", " x ", " (feat", " (ft.", " [feat", " (with ", " feat", " ft.", " with ",
        " and ", "、",
    ] {
        if let Some(i) = lower.find(sep) {
            end = end.min(i);
        }
    }
    artists.get(..end).unwrap_or(artists).trim().to_owned()
}

/// The first credited artist of an artist line, normalized ("IVE, Jay Park" → "ive",
/// "Orangestar (feat. 夏背 & ルワン)" → "orangestar").
pub fn primary_artist(artists: &str) -> String {
    norm(&primary_artist_display(artists))
}

/// The same song across uploads: normalized title (bracketed dressing dropped) + first artist.
pub fn song_key(title: &str, artists: &str) -> String {
    format!("{}\u{1f}{}", norm(&strip_brackets(title)), primary_artist(artists))
}

/// The title with every bracketed part removed ("Supernova (Grimes Remix)" → "Supernova").
pub fn strip_brackets(title: &str) -> String {
    let mut out = String::new();
    let mut depth = 0u32;
    for c in title.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.trim();
    if out.is_empty() {
        title.trim().to_owned()
    } else {
        out.to_owned()
    }
}

/// Words that make a recording a different take of the song. A hit carrying one the query
/// doesn't ask for is not what the user searched for.
const VERSION_WORDS: &[&str] = &[
    "remix",
    "remixed",
    "live",
    "acoustic",
    "instrumental",
    "karaoke",
    "cover",
    "covered by",
    "inst",
    "mr",
    "sped",
    "slowed",
    "nightcore",
    "8d",
    "piano",
    "lofi",
    "emulation",
    "8 bit",
    "8bit",
    "no guide melody",
    "version",
    "ver",
    "edit",
    "mix",
];

/// Unambiguous CJK cover / karaoke / anime-clip phrases that appear without word spaces.
const CJK_VERSION_PHRASES: &[&str] = &[
    "歌ってみた",
    "弾いてみた",
    "カラオケ",
    "原曲歌手",
    "ガイドメロディ",
    "노래방",
    "노래커버",
    "ノンクレジット",
];

/// The version words in `s` (normalized, whole words; "8 bit" as a phrase; CJK phrases anywhere).
pub fn version_words(s: &str) -> HashSet<&'static str> {
    let cleaned = norm(s);
    let padded = format!(" {cleaned} ");
    VERSION_WORDS
        .iter()
        .copied()
        .filter(|w| padded.contains(&format!(" {w} ")))
        .chain(CJK_VERSION_PHRASES.iter().copied().filter(|w| cleaned.contains(w)))
        .collect()
}

/// Unmistakable karaoke, fan-cover, or anime TV-clip uploads that should never be recommended
/// by music radio, even when YouTube classifies them under a music video type.
pub fn is_karaoke_or_cover_spam(title: &str) -> bool {
    let cleaned = norm(title);
    let padded = format!(" {cleaned} ");
    const SPAM_WORDS: &[&str] = &["karaoke", "covered by", "no guide melody"];
    const SPAM_CJK: &[&str] = &[
        "歌ってみた",
        "弾いてみた",
        "カラオケ",
        "原曲歌手",
        "ガイドメロディ",
        "노래방",
        "노래커버",
        "ノンクレジット",
        "ed映像",
        "op映像",
    ];
    SPAM_WORDS.iter().any(|w| padded.contains(&format!(" {w} ")))
        || SPAM_CJK.iter().any(|w| cleaned.contains(w))
}

/// Share of the query's tokens found in `hay` (title + artists), 0 to 1. A token counts when it
/// is a whole token of `hay` or, for tokens of three letters or more, a prefix of one.
pub fn coverage(query: &str, hay: &str) -> f64 {
    let q = tokens(query);
    if q.is_empty() {
        return 0.0;
    }
    let h = tokens(hay);
    let joined: String = h.concat();
    let found = q
        .iter()
        .filter(|t| {
            h.iter().any(|w| w == *t || (t.chars().count() >= 3 && w.starts_with(t.as_str())))
                // "takeonme" typed without spaces, or Hangul typed without the space.
                || (t.chars().count() >= 3 && joined.contains(t.as_str()))
        })
        .count();
    found as f64 / q.len() as f64
}

/// How relevant a canonical hit is to a typed query, 0 to 1: every word of the (bracket-free)
/// title must be in the query, and the score is how much of the query title + artists cover.
/// Zero when the hit is a version (remix, live, cover…) the query didn't ask for.
pub fn relevance(query: &str, title: &str, artists: &str) -> f64 {
    let asked = version_words(query);
    let has = version_words(title);
    if has.iter().any(|w| !asked.contains(w)) {
        return 0.0;
    }
    if coverage(&strip_brackets(title), query) < 1.0 {
        return 0.0;
    }
    coverage(query, &format!("{title} {artists}"))
}

/// Reorder so no artist plays more than `max_run` times in a row where the batch allows it,
/// otherwise keeping the given order. `before` is the queue tail the batch continues.
pub fn spread_artists(items: Vec<SongItem>, before: &[String], max_run: usize) -> Vec<SongItem> {
    let mut pending: Vec<SongItem> = items;
    let mut out: Vec<SongItem> = Vec::with_capacity(pending.len());
    let mut tail: Vec<String> = before.to_vec();
    while !pending.is_empty() {
        let run_artist = |tail: &[String]| -> Option<String> {
            let last = tail.last()?;
            let run = tail.iter().rev().take_while(|a| *a == last).count();
            (run >= max_run).then(|| last.clone())
        };
        let blocked = run_artist(&tail);
        let pick =
            pending.iter().position(|s| Some(primary_artist(&s.artists)) != blocked).unwrap_or(0);
        let item = pending.remove(pick);
        tail.push(primary_artist(&item.artists));
        out.push(item);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str, artists: &str) -> SongItem {
        SongItem {
            video_id: id.into(),
            title: id.into(),
            artists: artists.into(),
            ..Default::default()
        }
    }

    #[test]
    fn normalizes_across_scripts() {
        assert_eq!(norm("Beyoncé – Déjà Vu"), "beyonce deja vu");
        assert_eq!(norm("Don't Stop"), "dont stop");
        assert_eq!(tokens("아이유 밤편지"), ["아이유", "밤편지"]);
    }

    #[test]
    fn primary_artist_splits_credits() {
        assert_eq!(primary_artist("Tame Impala & JENNIE"), "tame impala");
        assert_eq!(primary_artist("IVE, Jay Park"), "ive");
        assert_eq!(primary_artist("aespa"), "aespa");
        assert_eq!(primary_artist("SMTOWN and aespa"), "smtown");
        assert_eq!(primary_artist("Orangestar (feat. 夏背 & ルワン)"), "orangestar");
        assert_eq!(primary_artist_display("Orangestar (feat. 夏背 & ルワン)"), "Orangestar");
        assert_eq!(primary_artist("Eve (ft. suis)"), "eve");
    }

    #[test]
    fn same_song_key_ignores_dressing() {
        assert_eq!(song_key("Supernova", "aespa"), song_key("Supernova (Official MV)", "aespa"));
        assert_ne!(song_key("Supernova", "aespa"), song_key("Supernova", "Joki"));
    }

    #[test]
    fn relevance_rejects_unasked_versions() {
        assert_eq!(relevance("aespa supernova", "Supernova (Grimes Remix)", "aespa"), 0.0);
        assert_eq!(relevance("aespa supernova", "Supernova", "aespa"), 1.0);
        assert_eq!(relevance("supernova remix", "Supernova (Grimes Remix)", "aespa"), 1.0);
        assert_eq!(relevance("take on me", "Take On Me", "a-ha"), 1.0);
        assert_eq!(relevance("take on me", "Take Me Home", "Head On"), 0.0);
        assert!((relevance("아이유 밤편지", "밤편지", "IU") - 0.5).abs() < 1e-9);
        assert_eq!(relevance("아이유 밤편지", "드라마", "아이유"), 0.0);
        assert_eq!(relevance("aespa supernova", "Supernova (8-Bit Aespa Emulation)", "8-Bit"), 0.0);
        assert_eq!(
            relevance(
                "yoasobi idol",
                "アイドル(カラオケ)[原曲歌手:YOASOBI] - IDOL KARAOKE",
                "YOASOBI"
            ),
            0.0
        );
        assert_eq!(
            relevance(
                "orangestar petals",
                "Petals-Orangestar / なのぴ花【歌ってみた】",
                "なのぴ花"
            ),
            0.0
        );
        assert_eq!(
            relevance(
                "orangestar noctiluca",
                "ノクティルーカ / Orangestar - Covered by しほ",
                "Shiho"
            ),
            0.0
        );
    }

    #[test]
    fn karaoke_and_cover_spam_classifier_leaves_real_songs_alone() {
        assert!(is_karaoke_or_cover_spam("夜もすがら君想ふ 歌ってみた【花鋏キョウ】"));
        assert!(is_karaoke_or_cover_spam("ノクティルーカ / Orangestar - Covered by しほ"));
        assert!(is_karaoke_or_cover_spam("アイドル(カラオケ)[原曲歌手:YOASOBI]"));
        assert!(is_karaoke_or_cover_spam(
            "【ED映像】TVアニメ「春夏秋冬代行者 春の舞」ノンクレジットエンディング映像"
        ));
        assert!(!is_karaoke_or_cover_spam("Petals (feat. 夏背)"));
        assert!(!is_karaoke_or_cover_spam("Aloud (Ash Ver.)"));
        assert!(!is_karaoke_or_cover_spam("Cover Me"));
        assert!(!is_karaoke_or_cover_spam("Covered in Rain"));
    }

    #[test]
    fn spreads_long_artist_runs() {
        let items = vec![
            song("a1", "aespa"),
            song("a2", "aespa"),
            song("a3", "aespa"),
            song("i1", "IVE"),
            song("a4", "aespa"),
            song("l1", "LE SSERAFIM"),
        ];
        let ids: Vec<String> =
            spread_artists(items, &[], 2).into_iter().map(|s| s.video_id).collect();
        assert_eq!(ids, ["a1", "a2", "i1", "a3", "a4", "l1"]);
        // The queue already ends on two aespa songs.
        let items = vec![song("a5", "aespa"), song("i2", "IVE")];
        let ids: Vec<String> = spread_artists(items, &["aespa".into(), "aespa".into()], 2)
            .into_iter()
            .map(|s| s.video_id)
            .collect();
        assert_eq!(ids, ["i2", "a5"]);
        // Nothing else to play: keep the order rather than dropping songs.
        let ids: Vec<String> =
            spread_artists(vec![song("x", "a"), song("y", "a"), song("z", "a")], &[], 2)
                .into_iter()
                .map(|s| s.video_id)
                .collect();
        assert_eq!(ids, ["x", "y", "z"]);
    }
}
