use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

#[derive(Serialize)]
pub struct FetchRow {
    pub id: i64,
    pub url: String,
    pub name: String,
    pub size: Option<i64>,
    pub done: i64,
    pub status: String,
    pub error: Option<String>,
    pub created: i64,
    /// file | video | torrent
    pub kind: String,
    /// Live details: peers, platform and quality, host…
    pub info: Option<String>,
    /// Files this job produced (JSON array), for "delete from disk".
    #[serde(skip)]
    pub files: Option<String>,
    /// Options to restart the job with (JSON), e.g. the video quality.
    #[serde(skip)]
    pub opts: Option<String>,
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS sessions (token_hash TEXT PRIMARY KEY, created INTEGER NOT NULL, expires INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS fetches (
                id INTEGER PRIMARY KEY AUTOINCREMENT, url TEXT NOT NULL, name TEXT NOT NULL DEFAULT '',
                size INTEGER, done INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, error TEXT, created INTEGER NOT NULL);",
        )?;
        // Columns added later: ignore the error when they already exist.
        let _ = c.execute("ALTER TABLE fetches ADD COLUMN kind TEXT NOT NULL DEFAULT 'file'", []);
        let _ = c.execute("ALTER TABLE fetches ADD COLUMN info TEXT", []);
        let _ = c.execute("ALTER TABLE fetches ADD COLUMN files TEXT", []);
        let _ = c.execute("ALTER TABLE fetches ADD COLUMN opts TEXT", []);
        Ok(Db(Arc::new(Mutex::new(c))))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.conn()
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_u32(&self, key: &str, default: u32) -> u32 {
        self.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    /// Remote screen size (width, height).
    pub fn screen(&self) -> (u32, u32) {
        (self.get_u32("width", 1600), self.get_u32("height", 900))
    }

    /// Chrome's device scale factor (the viewer's devicePixelRatio), e.g. 1.25.
    pub fn scale(&self) -> f64 {
        self.get("scale").and_then(|v| v.parse::<f64>().ok()).filter(|v| (0.5..=3.0).contains(v)).unwrap_or(1.0)
    }

    pub fn add_session(&self, token_hash: &str, ttl: i64) -> Result<()> {
        let n = now();
        let c = self.conn();
        c.execute("DELETE FROM sessions WHERE expires < ?1", [n])?;
        c.execute(
            "INSERT INTO sessions(token_hash,created,expires) VALUES(?1,?2,?3)",
            params![token_hash, n, n + ttl],
        )?;
        Ok(())
    }

    pub fn session_valid(&self, token_hash: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT 1 FROM sessions WHERE token_hash=?1 AND expires > ?2",
                params![token_hash, now()],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn delete_session(&self, token_hash: &str) {
        let _ = self.conn().execute("DELETE FROM sessions WHERE token_hash=?1", [token_hash]);
    }

    pub fn clear_sessions(&self) -> Result<()> {
        self.conn().execute("DELETE FROM sessions", [])?;
        Ok(())
    }

    pub fn fetch_add(&self, url: &str, kind: &str) -> Result<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO fetches(url,status,created,kind) VALUES(?1,'running',?2,?3)",
            params![url, now(), kind],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn fetch_update(&self, id: i64, name: &str, size: Option<i64>, done: i64) {
        let _ = self.conn().execute(
            "UPDATE fetches SET name=?2, size=?3, done=?4 WHERE id=?1",
            params![id, name, size, done],
        );
    }

    pub fn fetch_get(&self, id: i64) -> Option<FetchRow> {
        self.conn()
            .query_row(
                "SELECT id,url,name,size,done,status,error,created,kind,info,files,opts FROM fetches WHERE id=?1",
                [id],
                |r| {
                    Ok(FetchRow {
                        id: r.get(0)?, url: r.get(1)?, name: r.get(2)?, size: r.get(3)?, done: r.get(4)?, status: r.get(5)?,
                        error: r.get(6)?, created: r.get(7)?, kind: r.get(8)?, info: r.get(9)?, files: r.get(10)?, opts: r.get(11)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn fetch_set(&self, id: i64, column: &str, value: &str) {
        if matches!(column, "files" | "opts") {
            let _ = self.conn().execute(&format!("UPDATE fetches SET {column}=?2 WHERE id=?1"), params![id, value]);
        }
    }

    /// Mark a paused or failed job as running again.
    pub fn fetch_restart(&self, id: i64) {
        let _ = self.conn().execute("UPDATE fetches SET status='running', error=NULL WHERE id=?1", [id]);
    }

    pub fn fetch_delete(&self, id: i64) {
        let _ = self.conn().execute("DELETE FROM fetches WHERE id=?1", [id]);
    }

    pub fn fetch_info(&self, id: i64, info: &str) {
        let _ = self.conn().execute("UPDATE fetches SET info=?2 WHERE id=?1", params![id, info]);
    }

    /// Remove a finished or failed job from the list (running jobs are cancelled instead).
    pub fn fetch_remove(&self, id: i64) -> bool {
        self.conn().execute("DELETE FROM fetches WHERE id=?1 AND status != 'running'", [id]).map(|n| n > 0).unwrap_or(false)
    }

    pub fn fetch_finish(&self, id: i64, status: &str, error: Option<&str>) {
        let _ = self.conn().execute(
            "UPDATE fetches SET status=?2, error=?3 WHERE id=?1",
            params![id, status, error],
        );
    }

    pub fn fetch_list(&self) -> Result<Vec<FetchRow>> {
        let c = self.conn();
        let mut st = c.prepare(
            "SELECT id,url,name,size,done,status,error,created,kind,info FROM fetches ORDER BY id DESC LIMIT 40",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(FetchRow {
                    id: r.get(0)?,
                    url: r.get(1)?,
                    name: r.get(2)?,
                    size: r.get(3)?,
                    done: r.get(4)?,
                    status: r.get(5)?,
                    error: r.get(6)?,
                    created: r.get(7)?,
                    kind: r.get(8)?,
                    info: r.get(9)?,
                    files: None,
                    opts: None,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn fetch_cleanup(&self, older_than: i64) {
        let c = self.conn();
        let _ = c.execute(
            "DELETE FROM fetches WHERE created < ?1 AND status != 'running'",
            [older_than],
        );
        // Anything still "running" at startup was interrupted.
        let _ = c.execute(
            "UPDATE fetches SET status='failed', error='interrupted' WHERE status='running' AND created < ?1",
            [now() - 1],
        );
    }
}
