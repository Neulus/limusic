//! Lyrics id shared by the app and this server (contract §2).
//!
//! `norm(line)` = trim + collapse every run of Unicode whitespace (`char::is_whitespace`, i.e. the
//! Unicode `White_Space` property) to one ASCII space. `lyrics_hash` = lowercase hex SHA-256 of
//! the UTF-8 of all normalized lines joined with `\n`, empty lines included as "".

use sha2::{Digest, Sha256};

/// Normalizes one lyric line: trimmed, inner whitespace runs collapsed to a single ASCII space.
pub fn norm(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for (i, word) in line.split_whitespace().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Lowercase hex SHA-256 over the normalized lines joined with `\n`.
///
/// Streams the normalized text into the hasher, so no intermediate string is built.
pub fn lyrics_hash<I, S>(lines: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut hasher = Sha256::new();
    for (i, line) in lines.into_iter().enumerate() {
        if i > 0 {
            hasher.update(b"\n");
        }
        for (j, word) in line.as_ref().split_whitespace().enumerate() {
            if j > 0 {
                hasher.update(b" ");
            }
            hasher.update(word.as_bytes());
        }
    }
    format!("{:x}", hasher.finalize())
}

/// True for a 64-char lowercase hex string (the shape `lyrics_hash` produces).
pub fn is_lyrics_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cross-check vector for the app-side implementation (crates/core/src/ai/hash.rs).
    const VECTOR_LINES: [&str; 3] = ["  Hello   world ", "", "안녕\t하세요"];
    const VECTOR_HASH: &str = "84f840e63c70946589b378fc8a3ca10f369c15bac6fba04a64a4b78ff84a03a9";

    #[test]
    fn norm_collapses_unicode_whitespace() {
        assert_eq!(norm("  Hello   world "), "Hello world");
        assert_eq!(norm("안녕\t하세요"), "안녕 하세요");
        assert_eq!(norm("a\u{3000}\u{a0}\u{2003}b\r\n"), "a b");
        assert_eq!(norm(" \t "), "");
    }

    #[test]
    fn hash_matches_explicit_join() {
        let joined = VECTOR_LINES.iter().map(|l| norm(l)).collect::<Vec<_>>().join("\n");
        assert_eq!(joined, "Hello world\n\n안녕 하세요");
        assert_eq!(lyrics_hash(VECTOR_LINES), format!("{:x}", Sha256::digest(joined.as_bytes())));
    }

    #[test]
    fn hash_vector() {
        assert_eq!(lyrics_hash(VECTOR_LINES), VECTOR_HASH);
    }

    #[test]
    fn hash_shape() {
        assert!(is_lyrics_hash(&lyrics_hash(["x"])));
        assert!(!is_lyrics_hash(&"A".repeat(64)));
        assert!(!is_lyrics_hash("abc"));
    }
}
