//! Fork: the aligner's SQLite tables, in the app's database.
//!
//! - `align_cache`: word timings per video, lyric (its `ai::hash`-style hash, so a changed lyric
//!   is aligned again) and model.
//! - `align_picks`: what "pick lyrics by listening" decided for a video, so it runs once.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredWord {
    /// The word as displayed (with the space or punctuation after it).
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    /// `None`: nothing to pronounce, placed between its neighbours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    /// A background vocal, kept as the provider timed it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bg: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredLine {
    pub words: Vec<StoredWord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

/// One "pick lyrics by listening" decision.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pick {
    /// The provider whose lyric was on screen.
    pub shown: String,
    /// The provider switched to; `None` when the shown lyric was kept.
    pub chosen: Option<String>,
    /// `lyric_align::pick::Verdict` as `best`, `same_lyric`, `close_enough`, `wrong_song` or
    /// `better`.
    pub verdict: String,
}

pub fn create(conn: &Connection) -> rusqlite::Result<()> {
    // Builds before the verdict was kept wrote `align_picks` without `shown`/`verdict`. It only
    // records that a song was checked, so it is dropped rather than migrated.
    let has_verdict = conn
        .prepare("SELECT 1 FROM pragma_table_info('align_picks') WHERE name = 'verdict'")
        .and_then(|mut s| s.exists([]))?;
    if !has_verdict {
        conn.execute("DROP TABLE IF EXISTS align_picks", [])?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS align_cache (
            video_id TEXT NOT NULL,
            lyrics_hash TEXT NOT NULL,
            model TEXT NOT NULL,
            lines TEXT NOT NULL, -- JSON [StoredLine]
            created_at INTEGER NOT NULL,
            PRIMARY KEY (video_id, lyrics_hash, model)
        );
        CREATE TABLE IF NOT EXISTS align_picks (
            video_id TEXT NOT NULL,
            model TEXT NOT NULL,
            shown TEXT NOT NULL, -- provider on screen when it was checked
            chosen TEXT NOT NULL, -- provider switched to, '' when the shown lyric was kept
            verdict TEXT NOT NULL,
            scores TEXT NOT NULL, -- JSON {provider: [greedy_distance, fit_cost, phone distance]}
            created_at INTEGER NOT NULL,
            PRIMARY KEY (video_id, model)
        );",
    )
}

pub fn get(conn: &Connection, video_id: &str, hash: &str, model: &str) -> Option<Vec<StoredLine>> {
    conn.prepare_cached(
        "SELECT lines FROM align_cache WHERE video_id = ?1 AND lyrics_hash = ?2 AND model = ?3",
    )
    .and_then(|mut s| {
        s.query_row(params![video_id, hash, model], |r| r.get::<_, String>(0)).optional()
    })
    .ok()
    .flatten()
    .and_then(|json| serde_json::from_str(&json).ok())
}

pub fn put(
    conn: &Connection,
    video_id: &str,
    hash: &str,
    model: &str,
    lines: &[StoredLine],
    now: i64,
) -> rusqlite::Result<()> {
    let json = serde_json::to_string(lines).unwrap_or_else(|_| "[]".into());
    conn.prepare_cached("INSERT OR REPLACE INTO align_cache VALUES (?1, ?2, ?3, ?4, ?5)")?
        .execute(params![video_id, hash, model, json, now])?;
    Ok(())
}

pub fn picked(conn: &Connection, video_id: &str, model: &str) -> bool {
    get_pick(conn, video_id, model).is_some()
}

pub fn get_pick(conn: &Connection, video_id: &str, model: &str) -> Option<Pick> {
    conn.prepare_cached(
        "SELECT shown, chosen, verdict FROM align_picks WHERE video_id = ?1 AND model = ?2",
    )
    .and_then(|mut s| {
        s.query_row(params![video_id, model], |r| {
            let chosen: String = r.get(1)?;
            Ok(Pick {
                shown: r.get(0)?,
                chosen: (!chosen.is_empty()).then_some(chosen),
                verdict: r.get(2)?,
            })
        })
        .optional()
    })
    .ok()
    .flatten()
}

pub fn put_pick(
    conn: &Connection,
    video_id: &str,
    model: &str,
    pick: &Pick,
    scores: &str,
    now: i64,
) -> rusqlite::Result<()> {
    conn.prepare_cached("INSERT OR REPLACE INTO align_picks VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?
        .execute(params![
            video_id,
            model,
            pick.shown,
            pick.chosen.as_deref().unwrap_or(""),
            pick.verdict,
            scores,
            now
        ])?;
    Ok(())
}

pub fn count(conn: &Connection) -> u64 {
    conn.query_row("SELECT COUNT(DISTINCT video_id) FROM align_cache", [], |r| r.get::<_, i64>(0))
        .map(|n| n as u64)
        .unwrap_or(0)
}

/// Removes every stored alignment and pick; returns the alignment rows removed.
pub fn clear(conn: &Connection) -> rusqlite::Result<u64> {
    let n = conn.execute("DELETE FROM align_cache", [])?;
    conn.execute("DELETE FROM align_picks", [])?;
    Ok(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_round_trip_and_create_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        create(&conn).unwrap();
        create(&conn).unwrap();
        let lines = vec![StoredLine {
            words: vec![
                StoredWord {
                    text: "hello ".into(),
                    start_ms: 1000,
                    end_ms: 1400,
                    confidence: Some(0.8),
                    bg: false,
                },
                StoredWord {
                    text: "—".into(),
                    start_ms: 1400,
                    end_ms: 1400,
                    confidence: None,
                    bg: false,
                },
            ],
            confidence: Some(0.8),
        }];
        put(&conn, "v", "h", "m", &lines, 1).unwrap();
        assert_eq!(get(&conn, "v", "h", "m"), Some(lines));
        assert_eq!(get(&conn, "v", "other-lyric", "m"), None);
        assert_eq!(count(&conn), 1);
        assert!(!picked(&conn, "v", "m"));
        let pick = Pick {
            shown: "limusic".into(),
            chosen: Some("lrclib".into()),
            verdict: "better".into(),
        };
        put_pick(&conn, "v", "m", &pick, "{}", 1).unwrap();
        assert_eq!(get_pick(&conn, "v", "m"), Some(pick));
        assert_eq!(clear(&conn).unwrap(), 1);
        assert!(!picked(&conn, "v", "m"));
    }

    #[test]
    fn picks_from_before_the_verdict_column_are_dropped() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE align_picks (video_id TEXT NOT NULL, model TEXT NOT NULL,
                provider TEXT NOT NULL, scores TEXT NOT NULL, created_at INTEGER NOT NULL,
                PRIMARY KEY (video_id, model));
             INSERT INTO align_picks VALUES ('v', 'm', 'lrclib', '{}', 1);",
        )
        .unwrap();
        create(&conn).unwrap();
        assert!(!picked(&conn, "v", "m"));
        let kept = Pick { shown: "lrclib".into(), chosen: None, verdict: "best".into() };
        put_pick(&conn, "v", "m", &kept, "{}", 2).unwrap();
        assert_eq!(get_pick(&conn, "v", "m"), Some(kept));
    }
}
