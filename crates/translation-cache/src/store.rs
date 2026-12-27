//! SQLite persistence: one row per (lyrics_hash, lang, model). The first write wins, except that a
//! row without pairs gives way to one with them.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::value::RawValue;

/// One cached translation as returned by `GET /v1/translations/{hash}/{lang}`.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTranslation {
    pub model: String,
    /// JSON array `[string|null, …]` exactly as stored (validated on insert, served verbatim).
    pub lines: Box<RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairs: Option<Box<RawValue>>,
    pub created_at: i64,
}

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug)]
pub struct StoreError(String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError(e.to_string())
    }
}

impl Store {
    /// Opens (creating if needed) the database at `path`; `":memory:"` gives a private in-memory DB.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        // journal_mode returns a row, so it can't go through execute_batch.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS translations (
                 lyrics_hash TEXT NOT NULL,
                 lang        TEXT NOT NULL,
                 model       TEXT NOT NULL,
                 lines       TEXT NOT NULL,
                 created_at  INTEGER NOT NULL,
                 pairs       TEXT,
                 PRIMARY KEY (lyrics_hash, lang, model)
             );",
        )?;
        let has_pairs = conn
            .prepare("SELECT 1 FROM pragma_table_info('translations') WHERE name = 'pairs'")?
            .exists([])?;
        if !has_pairs {
            conn.execute("ALTER TABLE translations ADD COLUMN pairs TEXT", [])?;
        }
        Ok(Store { conn: Arc::new(Mutex::new(conn)) })
    }

    /// Stores unless the key is taken; a row with pairs still replaces one without. Returns
    /// whether this call stored the row.
    pub async fn put(
        &self,
        lyrics_hash: String,
        lang: String,
        model: String,
        lines_json: String,
        pairs_json: Option<String>,
    ) -> Result<bool, StoreError> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        self.blocking(move |conn| {
            let changed = conn.execute(
                "INSERT INTO translations
                 (lyrics_hash, lang, model, lines, pairs, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (lyrics_hash, lang, model) DO UPDATE SET
                 lines = excluded.lines, pairs = excluded.pairs, created_at = excluded.created_at
                 WHERE translations.pairs IS NULL AND excluded.pairs IS NOT NULL",
                params![lyrics_hash, lang, model, lines_json, pairs_json, now],
            )?;
            Ok(changed == 1)
        })
        .await
    }

    /// All models' translations for one lyric + language, newest first.
    pub async fn list(
        &self,
        lyrics_hash: String,
        lang: String,
    ) -> Result<Vec<StoredTranslation>, StoreError> {
        self.blocking(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT model, lines, pairs, created_at FROM translations
                 WHERE lyrics_hash = ?1 AND lang = ?2
                 ORDER BY created_at DESC, rowid DESC",
            )?;
            let rows = stmt.query_map(params![lyrics_hash, lang], |r| {
                let pairs: Option<String> = r.get(2)?;
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, pairs, r.get::<_, i64>(3)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (model, lines, pairs, created_at) = row?;
                let corrupt = |e| StoreError(format!("corrupt lines for {model}: {e}"));
                let lines = RawValue::from_string(lines).map_err(corrupt)?;
                let pairs = pairs.map(RawValue::from_string).transpose().map_err(corrupt)?;
                out.push(StoredTranslation { model, lines, pairs, created_at });
            }
            Ok(out)
        })
        .await
    }

    /// Cheap liveness probe of the database.
    pub async fn ping(&self) -> Result<(), StoreError> {
        self.blocking(|conn| {
            conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0)).optional()?;
            Ok(())
        })
        .await
    }

    async fn blocking<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn.lock().unwrap_or_else(|p| p.into_inner());
            f(&guard)
        })
        .await
        .map_err(|e| StoreError(format!("db task failed: {e}")))?
    }
}
