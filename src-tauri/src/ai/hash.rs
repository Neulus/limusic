//! Fork: the lyric's identity in the translation caches (contract §2). The shared cache server
//! (`crates/translation-cache`) recomputes it from the `source` lines a client posts, so the two
//! must agree byte for byte:
//!
//! - `norm(line)` = trim, then every run of Unicode whitespace (`char::is_whitespace`, the Unicode
//!   `White_Space` property: tabs, NBSP, U+3000 …) collapsed to one ASCII space;
//! - `lyrics_hash` = lowercase hex SHA-256 of the UTF-8 of every line's `norm`, in order, joined by
//!   `"\n"`. Empty lines count (as `""`), so the line count is part of the identity and a
//!   translation's `lines[i]` always belongs to line `i`.
//!
//! Test vector: `["  Hello \t world ", "   ", "안녕\u{3000}하세요", "♪"]` hashes to
//! `e11d5400ac85b178f05e0c77eb3fc9d2d07a7967e40656ddd9810e60e1e4cb6e`.

use sha2::{Digest, Sha256};

/// One line as the caches see it.
pub fn norm(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for word in line.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The hash of lines already put through [`norm`].
pub fn hash_normed<S: AsRef<str>>(lines: &[S]) -> String {
    let mut h = Sha256::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            h.update(b"\n");
        }
        h.update(line.as_ref().as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `norm` of every line, then their hash.
pub fn lyrics_hash<'a>(lines: impl IntoIterator<Item = &'a str>) -> (Vec<String>, String) {
    let normed: Vec<String> = lines.into_iter().map(norm).collect();
    let hash = hash_normed(&normed);
    (normed, hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_trims_and_collapses_unicode_whitespace() {
        assert_eq!(norm("  Hello \t world "), "Hello world");
        assert_eq!(norm("a\u{00A0}\u{00A0}b\u{3000}c\r\nd"), "a b c d");
        assert_eq!(norm("   "), "");
        assert_eq!(norm(""), "");
        assert_eq!(norm("♪"), "♪");
    }

    #[test]
    fn hash_matches_the_contract_vector() {
        let (normed, hash) = lyrics_hash(["  Hello \t world ", "   ", "안녕\u{3000}하세요", "♪"]);
        assert_eq!(normed, ["Hello world", "", "안녕 하세요", "♪"]);
        // `printf 'Hello world\n\n안녕 하세요\n♪' | shasum -a 256`
        assert_eq!(hash, "e11d5400ac85b178f05e0c77eb3fc9d2d07a7967e40656ddd9810e60e1e4cb6e");
        assert_eq!(hash_normed(&normed), hash);
    }

    #[test]
    fn hash_matches_the_server_crate_vector() {
        // Pinned identically in `crates/translation-cache`.
        let (normed, hash) = lyrics_hash(["  Hello   world ", "", "안녕\t하세요"]);
        assert_eq!(normed.join("\n"), "Hello world\n\n안녕 하세요");
        assert_eq!(hash, "84f840e63c70946589b378fc8a3ca10f369c15bac6fba04a64a4b78ff84a03a9");
    }

    #[test]
    fn empty_lines_are_part_of_the_identity() {
        let (_, a) = lyrics_hash(["a", "b"]);
        let (_, b) = lyrics_hash(["a", "", "b"]);
        assert_ne!(a, b);
        let (_, none) = lyrics_hash(std::iter::empty());
        assert_eq!(none, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }
}
