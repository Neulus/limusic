//! The fallback's own tables: hydrated track metadata, canonical → YouTube matches, and small
//! lookups (artist ids on other services). Everything is a cache: losing it costs requests only.

use innertube::SongItem;
use rusqlite::{params, Connection, OptionalExtension};

use crate::db::Db;

/// A hydrated track (clean title/artist for a videoId) stays good this long.
pub const SONG_TTL: i64 = 14 * 24 * 3600;
/// A canonical track resolved to a videoId.
pub const MATCH_TTL: i64 = 30 * 24 * 3600;
/// A canonical track nothing matched: retried sooner, since uploads appear.
pub const MISS_TTL: i64 = 2 * 24 * 3600;
/// Artist id lookups (Deezer id, MusicBrainz id, YouTube channel id).
pub const LOOKUP_TTL: i64 = 30 * 24 * 3600;
/// Rows older than this go at startup, whatever their kind.
const PRUNE_AFTER: i64 = 60 * 24 * 3600;

pub fn create(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS recs_song (
             video_id   TEXT PRIMARY KEY,
             song_json  TEXT NOT NULL,
             fetched_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS recs_match (
             key        TEXT PRIMARY KEY,
             song_json  TEXT,
             fetched_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS recs_lookup (
             key        TEXT PRIMARY KEY,
             value      TEXT,
             fetched_at INTEGER NOT NULL
         );",
    )
}

pub fn prune(conn: &Connection, now: i64) {
    for table in ["recs_song", "recs_match", "recs_lookup"] {
        let _ = conn
            .execute(&format!("DELETE FROM {table} WHERE fetched_at < ?1"), [now - PRUNE_AFTER]);
    }
}

pub fn get_song(conn: &Connection, video_id: &str, now: i64) -> Option<SongItem> {
    let json: String = conn
        .query_row(
            "SELECT song_json FROM recs_song WHERE video_id = ?1 AND fetched_at >= ?2",
            params![video_id, now - SONG_TTL],
            |r| r.get(0),
        )
        .optional()
        .ok()??;
    serde_json::from_str(&json).ok()
}

pub fn put_song(conn: &Connection, song: &SongItem, now: i64) {
    let Ok(json) = serde_json::to_string(song) else { return };
    let _ = conn.execute(
        "INSERT INTO recs_song(video_id, song_json, fetched_at) VALUES(?1, ?2, ?3)
         ON CONFLICT(video_id) DO UPDATE SET song_json = excluded.song_json,
                                             fetched_at = excluded.fetched_at",
        params![song.video_id, json, now],
    );
}

/// `Some(Some(song))` a cached match, `Some(None)` a cached miss, `None` not cached (or stale).
pub fn get_match(conn: &Connection, key: &str, now: i64) -> Option<Option<SongItem>> {
    let (json, at): (Option<String>, i64) = conn
        .query_row("SELECT song_json, fetched_at FROM recs_match WHERE key = ?1", [key], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .ok()??;
    match json {
        Some(json) if at >= now - MATCH_TTL => serde_json::from_str(&json).ok().map(Some),
        None if at >= now - MISS_TTL => Some(None),
        _ => None,
    }
}

pub fn put_match(conn: &Connection, key: &str, song: Option<&SongItem>, now: i64) {
    let json = song.and_then(|s| serde_json::to_string(s).ok());
    let _ = conn.execute(
        "INSERT INTO recs_match(key, song_json, fetched_at) VALUES(?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET song_json = excluded.song_json,
                                        fetched_at = excluded.fetched_at",
        params![key, json, now],
    );
}

/// `Some(Some(v))` known, `Some(None)` known to have no answer, `None` not cached.
pub fn get_lookup(conn: &Connection, key: &str, now: i64) -> Option<Option<String>> {
    conn.query_row(
        "SELECT value FROM recs_lookup WHERE key = ?1 AND fetched_at >= ?2",
        params![key, now - LOOKUP_TTL],
        |r| r.get(0),
    )
    .optional()
    .ok()?
}

pub fn put_lookup(conn: &Connection, key: &str, value: Option<&str>, now: i64) {
    let _ = conn.execute(
        "INSERT INTO recs_lookup(key, value, fetched_at) VALUES(?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, fetched_at = excluded.fetched_at",
        params![key, value, now],
    );
}

// --- `Db` wrappers: one short lock each, never held across an await -------------------------

pub fn song(db: &Db, video_id: &str) -> Option<SongItem> {
    db.with_raw_conn(|c| get_song(c, video_id, crate::db::now_secs()))
}

pub fn store_song(db: &Db, song: &SongItem) {
    db.with_raw_conn(|c| put_song(c, song, crate::db::now_secs()));
}

pub fn matched(db: &Db, key: &str) -> Option<Option<SongItem>> {
    db.with_raw_conn(|c| get_match(c, key, crate::db::now_secs()))
}

pub fn store_match(db: &Db, key: &str, song: Option<&SongItem>) {
    db.with_raw_conn(|c| put_match(c, key, song, crate::db::now_secs()));
}

pub fn lookup(db: &Db, key: &str) -> Option<Option<String>> {
    db.with_raw_conn(|c| get_lookup(c, key, crate::db::now_secs()))
}

pub fn store_lookup(db: &Db, key: &str, value: Option<&str>) {
    db.with_raw_conn(|c| put_lookup(c, key, value, crate::db::now_secs()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        create(&c).unwrap();
        create(&c).unwrap(); // idempotent
        c
    }

    fn song(id: &str) -> SongItem {
        SongItem {
            video_id: id.into(),
            title: "T".into(),
            artists: "A".into(),
            ..Default::default()
        }
    }

    #[test]
    fn songs_expire() {
        let c = conn();
        put_song(&c, &song("v1"), 1000);
        assert_eq!(get_song(&c, "v1", 1000).unwrap().title, "T");
        assert!(get_song(&c, "v1", 1000 + SONG_TTL + 1).is_none());
        assert!(get_song(&c, "nope", 1000).is_none());
    }

    #[test]
    fn matches_and_misses_have_their_own_ttl() {
        let c = conn();
        put_match(&c, "hit", Some(&song("v1")), 0);
        put_match(&c, "miss", None, 0);
        assert_eq!(get_match(&c, "hit", 10).unwrap().unwrap().video_id, "v1");
        assert_eq!(get_match(&c, "miss", 10), Some(None));
        assert_eq!(get_match(&c, "miss", MISS_TTL + 1), None);
        assert!(get_match(&c, "hit", MISS_TTL + 1).is_some());
        assert_eq!(get_match(&c, "hit", MATCH_TTL + 1), None);
        assert_eq!(get_match(&c, "unknown", 0), None);
        // A later answer replaces a miss.
        put_match(&c, "miss", Some(&song("v2")), 20);
        assert_eq!(get_match(&c, "miss", 30).unwrap().unwrap().video_id, "v2");
    }

    #[test]
    fn lookups_and_prune() {
        let c = conn();
        put_lookup(&c, "deezer:aespa", Some("113547672"), 0);
        put_lookup(&c, "deezer:nobody", None, 0);
        assert_eq!(get_lookup(&c, "deezer:aespa", 5), Some(Some("113547672".into())));
        assert_eq!(get_lookup(&c, "deezer:nobody", 5), Some(None));
        assert_eq!(get_lookup(&c, "deezer:other", 5), None);
        prune(&c, PRUNE_AFTER + 10);
        assert_eq!(get_lookup(&c, "deezer:aespa", 0), None);
    }
}
