//! Fork: the local translation cache, `ai_translations`. One row per (lyric, language, model);
//! `lines` is a JSON array the length of the lyric, `null` where a line has no translation.

use rusqlite::{params, Connection};

use super::pairs::{Translation, TranslationFields};

/// One cached translation.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub model: String,
    pub translation: Translation,
    /// `fresh` (made here), `forced` (explicitly force-translated here, overrides provider),
    /// `shared` (from the shared cache).
    pub origin: String,
    pub created_at: i64,
}

pub fn create(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ai_translations (
            lyrics_hash TEXT NOT NULL,
            lang TEXT NOT NULL,
            model TEXT NOT NULL,
            lines TEXT NOT NULL,
            origin TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            pairs TEXT,
            PRIMARY KEY (lyrics_hash, lang, model)
        )",
    )?;
    let has_pairs = conn
        .prepare("SELECT 1 FROM pragma_table_info('ai_translations') WHERE name = 'pairs'")
        .and_then(|mut s| s.exists([]))?;
    if !has_pairs {
        conn.execute("ALTER TABLE ai_translations ADD COLUMN pairs TEXT", [])?;
    }
    Ok(())
}

/// Every model's translation of the lyric into `lang`, newest first.
pub fn rows(conn: &Connection, hash: &str, lang: &str) -> Vec<Row> {
    let Ok(mut stmt) = conn.prepare_cached(
        "SELECT model, lines, pairs, origin, created_at FROM ai_translations
         WHERE lyrics_hash = ?1 AND lang = ?2 ORDER BY created_at DESC, model",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map(params![hash, lang], |r| {
        let pairs: Option<String> = r.get(2)?;
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, pairs, r.get(3)?, r.get(4)?))
    });
    let Ok(rows) = rows else { return Vec::new() };
    rows.flatten()
        .filter_map(|(model, lines, pairs, origin, created_at)| {
            let lines = serde_json::from_str(&lines).ok()?;
            let pairs = pairs.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or_default();
            let translation = TranslationFields { lines, pairs }.into();
            Some(Row { model, translation, origin, created_at })
        })
        .collect()
}

pub fn put(
    conn: &Connection,
    hash: &str,
    lang: &str,
    model: &str,
    translation: &Translation,
    origin: &str,
    created_at: i64,
) -> rusqlite::Result<()> {
    let TranslationFields { lines, pairs } = translation.into();
    let lines = serde_json::to_string(&lines).unwrap_or_else(|_| "[]".into());
    let pairs = (!pairs.is_empty()).then(|| serde_json::to_string(&pairs).ok()).flatten();
    conn.execute(
        "INSERT OR REPLACE INTO ai_translations
         (lyrics_hash, lang, model, lines, pairs, origin, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![hash, lang, model, lines, pairs, origin, created_at],
    )?;
    Ok(())
}

/// Drops every cached translation; how many there were.
pub fn clear(conn: &Connection) -> rusqlite::Result<u64> {
    Ok(conn.execute("DELETE FROM ai_translations", [])? as u64)
}

#[cfg(test)]
mod tests {
    use super::super::pairs::{pairs, plain};
    use super::*;

    #[test]
    fn put_rows_clear() {
        let conn = Connection::open_in_memory().unwrap();
        create(&conn).unwrap();
        create(&conn).unwrap(); // idempotent
        let a = plain(&[Some("안녕"), None]);
        put(&conn, "h", "ko", "p/old", &a, "shared", 10).unwrap();
        put(&conn, "h", "ko", "p/new", &a, "fresh", 20).unwrap();
        put(&conn, "h", "ja", "p/new", &a, "fresh", 30).unwrap();
        let got = rows(&conn, "h", "ko");
        assert_eq!(got.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(), ["p/new", "p/old"]);
        assert_eq!(got[0].translation, a);
        assert_eq!(got[1].origin, "shared");
        // Same key again replaces.
        put(&conn, "h", "ko", "p/old", &plain(&[None, None]), "fresh", 40).unwrap();
        assert_eq!(rows(&conn, "h", "ko")[0].translation, plain(&[None, None]));
        assert_eq!(clear(&conn).unwrap(), 3);
        assert!(rows(&conn, "h", "ko").is_empty());
    }

    #[test]
    fn a_table_from_before_pairs_is_kept_and_takes_them() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE ai_translations (
                lyrics_hash TEXT NOT NULL, lang TEXT NOT NULL, model TEXT NOT NULL,
                lines TEXT NOT NULL, origin TEXT NOT NULL, created_at INTEGER NOT NULL,
                PRIMARY KEY (lyrics_hash, lang, model));
             INSERT INTO ai_translations VALUES ('h', 'ko', 'p/old', '[\"안녕\",null]', 'fresh', 1);",
        )
        .unwrap();
        create(&conn).unwrap();
        assert_eq!(rows(&conn, "h", "ko")[0].translation, plain(&[Some("안녕"), None]));

        let mut paired = plain(&[Some("비가 그치면"), None]);
        paired.lines[0].as_mut().unwrap().pairs =
            pairs(&[("雨が", "비가"), ("止んだら", "그치면")]);
        put(&conn, "h", "ko", "p/new", &paired, "fresh", 2).unwrap();
        assert_eq!(rows(&conn, "h", "ko")[0].translation, paired);
    }
}
