//! Fork: SQLite persistence for downloaded songs (`downloads` table).

use innertube::SongItem;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// Persisted download row.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRecord {
    pub video_id: String,
    pub title: String,
    pub artists: String,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<u32>,
    pub total_tracks: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<String>,
    pub duration: Option<String>,
    pub thumbnail: Option<String>,
    pub playlist_id: Option<String>,
    pub playlist_title: Option<String>,
    pub file_path: String,
    pub file_size: u64,
    pub format: String,
    pub bitrate: Option<i64>,
    /// `queued` | `downloading` | `completed` | `failed` | `cancelled`
    pub status: String,
    pub error: Option<String>,
    pub auto_downloaded: bool,
    pub created_at: i64,
    pub completed_at: Option<i64>,
    pub song: SongItem,
}

pub fn create(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS downloads (
            video_id        TEXT PRIMARY KEY,
            title           TEXT NOT NULL,
            artists         TEXT NOT NULL,
            album           TEXT,
            album_id        TEXT,
            album_artist    TEXT,
            track_number    INTEGER,
            total_tracks    INTEGER,
            disc_number     INTEGER,
            year            TEXT,
            duration        TEXT,
            thumbnail       TEXT,
            playlist_id     TEXT,
            playlist_title  TEXT,
            file_path       TEXT NOT NULL,
            file_size       INTEGER NOT NULL DEFAULT 0,
            format          TEXT NOT NULL DEFAULT 'm4a',
            bitrate         INTEGER,
            status          TEXT NOT NULL,
            error           TEXT,
            auto_downloaded INTEGER NOT NULL DEFAULT 0,
            created_at      INTEGER NOT NULL,
            completed_at    INTEGER,
            song_json       TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS downloads_status ON downloads(status);
        CREATE INDEX IF NOT EXISTS downloads_created_at ON downloads(created_at DESC);",
    )
}

pub fn upsert(conn: &Connection, rec: &DownloadRecord) -> rusqlite::Result<()> {
    let song_json = serde_json::to_string(&rec.song).unwrap_or_else(|_| "{}".into());
    conn.execute(
        "INSERT INTO downloads (
            video_id, title, artists, album, album_id, album_artist,
            track_number, total_tracks, disc_number, year, duration, thumbnail,
            playlist_id, playlist_title, file_path, file_size, format, bitrate,
            status, error, auto_downloaded, created_at, completed_at, song_json
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23, ?24
        )
        ON CONFLICT(video_id) DO UPDATE SET
            title = excluded.title,
            artists = excluded.artists,
            album = excluded.album,
            album_id = excluded.album_id,
            album_artist = excluded.album_artist,
            track_number = excluded.track_number,
            total_tracks = excluded.total_tracks,
            disc_number = excluded.disc_number,
            year = excluded.year,
            duration = excluded.duration,
            thumbnail = excluded.thumbnail,
            playlist_id = excluded.playlist_id,
            playlist_title = excluded.playlist_title,
            file_path = excluded.file_path,
            file_size = excluded.file_size,
            format = excluded.format,
            bitrate = excluded.bitrate,
            status = excluded.status,
            error = excluded.error,
            auto_downloaded = excluded.auto_downloaded,
            created_at = excluded.created_at,
            completed_at = excluded.completed_at,
            song_json = excluded.song_json",
        params![
            rec.video_id,
            rec.title,
            rec.artists,
            rec.album,
            rec.album_id,
            rec.album_artist,
            rec.track_number.map(|v| v as i64),
            rec.total_tracks.map(|v| v as i64),
            rec.disc_number.map(|v| v as i64),
            rec.year,
            rec.duration,
            rec.thumbnail,
            rec.playlist_id,
            rec.playlist_title,
            rec.file_path,
            rec.file_size as i64,
            rec.format,
            rec.bitrate,
            rec.status,
            rec.error,
            i64::from(rec.auto_downloaded),
            rec.created_at,
            rec.completed_at,
            song_json,
        ],
    )?;
    Ok(())
}

pub fn get(conn: &Connection, video_id: &str) -> Option<DownloadRecord> {
    conn.query_row(
        "SELECT video_id, title, artists, album, album_id, album_artist,
                track_number, total_tracks, disc_number, year, duration, thumbnail,
                playlist_id, playlist_title, file_path, file_size, format, bitrate,
                status, error, auto_downloaded, created_at, completed_at, song_json
         FROM downloads WHERE video_id = ?1",
        params![video_id],
        row_to_record,
    )
    .optional()
    .ok()
    .flatten()
}

/// Fast path for offline playback: look up the completed file path for `video_id`.
pub fn completed_path(conn: &Connection, video_id: &str) -> Option<String> {
    conn.query_row(
        "SELECT file_path FROM downloads WHERE video_id = ?1 AND status = 'completed'",
        params![video_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .filter(|p| !p.is_empty())
}

pub fn list_all(conn: &Connection) -> Vec<DownloadRecord> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT video_id, title, artists, album, album_id, album_artist,
                track_number, total_tracks, disc_number, year, duration, thumbnail,
                playlist_id, playlist_title, file_path, file_size, format, bitrate,
                status, error, auto_downloaded, created_at, completed_at, song_json
         FROM downloads
         ORDER BY
            CASE status
                WHEN 'downloading' THEN 0
                WHEN 'queued' THEN 1
                WHEN 'failed' THEN 2
                WHEN 'cancelled' THEN 3
                ELSE 4
            END,
            COALESCE(completed_at, created_at) DESC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], row_to_record) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

pub fn delete(conn: &Connection, video_id: &str) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM downloads WHERE video_id = ?1", params![video_id])
}

pub fn clear_by_status(conn: &Connection, statuses: &[&str]) -> rusqlite::Result<usize> {
    let mut total = 0;
    for s in statuses {
        total += conn.execute("DELETE FROM downloads WHERE status = ?1", params![s])?;
    }
    Ok(total)
}

pub fn delete_all(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM downloads", [])
}

pub fn total_completed_bytes(conn: &Connection) -> u64 {
    conn.query_row(
        "SELECT COALESCE(SUM(file_size), 0) FROM downloads WHERE status = 'completed'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
    .max(0) as u64
}

/// On launch, any row left in `downloading` from a prior exit/crash becomes `failed` (interrupted)
/// or `queued` so it never hangs forever as a ghost active job.
pub fn reset_interrupted(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE downloads SET status = 'queued', error = NULL WHERE status = 'downloading'",
        [],
    )
}

fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let video_id: String = r.get(0)?;
    let title: String = r.get(1)?;
    let artists: String = r.get(2)?;
    let album: Option<String> = r.get(3)?;
    let album_id: Option<String> = r.get(4)?;
    let duration: Option<String> = r.get(10)?;
    let thumbnail: Option<String> = r.get(11)?;
    let song_json: String = r.get(23)?;
    let song: SongItem = serde_json::from_str(&song_json).unwrap_or_else(|_| SongItem {
        video_id: video_id.clone(),
        title: title.clone(),
        artists: artists.clone(),
        album: album.clone(),
        album_id: album_id.clone(),
        duration: duration.clone(),
        thumbnail: thumbnail.clone(),
        ..Default::default()
    });
    Ok(DownloadRecord {
        video_id,
        title,
        artists,
        album,
        album_id,
        album_artist: r.get(5)?,
        track_number: r.get::<_, Option<i64>>(6)?.and_then(|v| u32::try_from(v).ok()),
        total_tracks: r.get::<_, Option<i64>>(7)?.and_then(|v| u32::try_from(v).ok()),
        disc_number: r.get::<_, Option<i64>>(8)?.and_then(|v| u32::try_from(v).ok()),
        year: r.get(9)?,
        duration,
        thumbnail,
        playlist_id: r.get(12)?,
        playlist_title: r.get(13)?,
        file_path: r.get(14)?,
        file_size: r.get::<_, i64>(15)?.max(0) as u64,
        format: r.get(16)?,
        bitrate: r.get(17)?,
        status: r.get(18)?,
        error: r.get(19)?,
        auto_downloaded: r.get::<_, i64>(20)? != 0,
        created_at: r.get(21)?,
        completed_at: r.get(22)?,
        song,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, status: &str, size: u64) -> DownloadRecord {
        DownloadRecord {
            video_id: id.into(),
            title: format!("Track {id}"),
            artists: "Artist".into(),
            album: Some("Album".into()),
            album_id: None,
            album_artist: Some("Artist".into()),
            track_number: Some(1),
            total_tracks: Some(10),
            disc_number: Some(1),
            year: Some("2024".into()),
            duration: Some("3:30".into()),
            thumbnail: None,
            playlist_id: None,
            playlist_title: None,
            file_path: format!("/music/{id}.m4a"),
            file_size: size,
            format: "m4a".into(),
            bitrate: Some(128_000),
            status: status.into(),
            error: None,
            auto_downloaded: false,
            created_at: 100,
            completed_at: (status == "completed").then_some(200),
            song: SongItem {
                video_id: id.into(),
                title: format!("Track {id}"),
                ..Default::default()
            },
        }
    }

    #[test]
    fn store_crud_and_queries() {
        let conn = Connection::open_in_memory().unwrap();
        create(&conn).unwrap();
        upsert(&conn, &sample("v1", "completed", 4_000_000)).unwrap();
        upsert(&conn, &sample("v2", "downloading", 0)).unwrap();
        upsert(&conn, &sample("v3", "failed", 0)).unwrap();

        assert_eq!(completed_path(&conn, "v1").as_deref(), Some("/music/v1.m4a"));
        assert_eq!(completed_path(&conn, "v2"), None);
        assert_eq!(total_completed_bytes(&conn), 4_000_000);

        let all = list_all(&conn);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].video_id, "v2"); // downloading first

        assert_eq!(reset_interrupted(&conn).unwrap(), 1);
        assert_eq!(get(&conn, "v2").unwrap().status, "queued");

        assert_eq!(clear_by_status(&conn, &["failed"]).unwrap(), 1);
        assert!(get(&conn, "v3").is_none());
        assert_eq!(delete(&conn, "v1").unwrap(), 1);
    }
}
