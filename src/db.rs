//! relay.db: keys, bench, model cache, call log (and later tasks, schedules).

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Mutex;

pub struct Db {
    conn: Mutex<Connection>,
}

pub fn hash_key(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

pub fn now() -> String {
    Utc::now().to_rfc3339()
}

pub fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

#[derive(Debug, Clone)]
pub struct KeyRow {
    pub name: String,
    pub kind: String, // client | answer (may only ask in mode "answer") | task
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BenchRow {
    pub provider: String,
    pub model: String,
    pub until: String,
    pub strikes: i64,
    pub reason: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelRow {
    pub model: String,
    pub free: bool,
    pub source: String,
}

#[derive(Debug, Clone, Default)]
pub struct CallRow {
    pub provider: String,
    pub model: String,
    pub kind: String,
    pub task_id: Option<String>,
    pub duration_ms: i64,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub ok: bool,
    pub error: Option<String>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS keys(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, hash TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL DEFAULT 'client', task_id TEXT, created TEXT NOT NULL, revoked INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS bench(
  provider TEXT NOT NULL, model TEXT NOT NULL, until TEXT NOT NULL, strikes INTEGER NOT NULL,
  reason TEXT NOT NULL, PRIMARY KEY(provider, model));
CREATE TABLE IF NOT EXISTS models(
  provider TEXT NOT NULL, model TEXT NOT NULL, free INTEGER NOT NULL, source TEXT NOT NULL,
  ord INTEGER NOT NULL, PRIMARY KEY(provider, model));
CREATE TABLE IF NOT EXISTS models_meta(provider TEXT PRIMARY KEY, fetched TEXT NOT NULL, error TEXT);
CREATE TABLE IF NOT EXISTS calls(
  id INTEGER PRIMARY KEY, at TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL, kind TEXT NOT NULL,
  task_id TEXT, duration_ms INTEGER NOT NULL, tokens_in INTEGER NOT NULL, tokens_out INTEGER NOT NULL,
  ok INTEGER NOT NULL, error TEXT);
CREATE TABLE IF NOT EXISTS answer_checks(
  provider TEXT PRIMARY KEY, what TEXT NOT NULL, version TEXT, at TEXT NOT NULL);
"#;

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Db { conn: Mutex::new(conn) })
    }

    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(f(&c)?)
    }

    pub fn exec_batch(&self, sql: &str) -> Result<()> {
        self.with(|c| c.execute_batch(sql))
    }

    // ---- keys ----
    pub fn add_key(&self, name: &str, key: &str, kind: &str, task_id: Option<&str>) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO keys(name, hash, kind, task_id, created) VALUES(?1, ?2, ?3, ?4, ?5)",
                params![name, hash_key(key), kind, task_id, now()],
            )
            .map(|_| ())
        })
    }
    pub fn lookup_key(&self, key: &str) -> Result<Option<KeyRow>> {
        self.with(|c| {
            c.query_row(
                "SELECT name, kind, task_id FROM keys WHERE hash = ?1 AND revoked = 0",
                params![hash_key(key)],
                |r| Ok(KeyRow { name: r.get(0)?, kind: r.get(1)?, task_id: r.get(2)? }),
            )
            .optional()
        })
    }
    pub fn revoke_task_keys(&self, task_id: &str) -> Result<()> {
        self.with(|c| c.execute("UPDATE keys SET revoked = 1 WHERE task_id = ?1", params![task_id]).map(|_| ()))
    }
    pub fn list_keys(&self) -> Result<Vec<(String, String, String)>> {
        self.with(|c| {
            let mut s = c.prepare("SELECT name, kind, created FROM keys WHERE revoked = 0 AND kind != 'task' ORDER BY id")?;
            let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect()
        })
    }
    pub fn revoke_client_key(&self, name: &str) -> Result<usize> {
        self.with(|c| c.execute("UPDATE keys SET revoked = 1 WHERE name = ?1 AND kind != 'task'", params![name]))
    }

    // ---- bench ----
    pub fn bench_get(&self, provider: &str, model: &str) -> Result<Option<BenchRow>> {
        self.with(|c| {
            c.query_row(
                "SELECT provider, model, until, strikes, reason FROM bench WHERE provider = ?1 AND model = ?2",
                params![provider, model],
                |r| Ok(BenchRow { provider: r.get(0)?, model: r.get(1)?, until: r.get(2)?, strikes: r.get(3)?, reason: r.get(4)? }),
            )
            .optional()
        })
    }
    pub fn bench_set(&self, row: &BenchRow) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO bench(provider, model, until, strikes, reason) VALUES(?1, ?2, ?3, ?4, ?5)",
                params![row.provider, row.model, row.until, row.strikes, row.reason],
            )
            .map(|_| ())
        })
    }
    pub fn bench_clear(&self, provider: &str, model: Option<&str>) -> Result<usize> {
        self.with(|c| match model {
            Some(m) => c.execute("DELETE FROM bench WHERE provider = ?1 AND model = ?2", params![provider, m]),
            None => c.execute("DELETE FROM bench WHERE provider = ?1", params![provider]),
        })
    }
    pub fn bench_list(&self, provider: &str) -> Result<Vec<BenchRow>> {
        self.with(|c| {
            let mut s = c.prepare("SELECT provider, model, until, strikes, reason FROM bench WHERE provider = ?1")?;
            let rows = s.query_map(params![provider], |r| {
                Ok(BenchRow { provider: r.get(0)?, model: r.get(1)?, until: r.get(2)?, strikes: r.get(3)?, reason: r.get(4)? })
            })?;
            rows.collect()
        })
    }

    // ---- models ----
    pub fn models_get(&self, provider: &str) -> Result<(Vec<ModelRow>, Option<String>, Option<String>)> {
        self.with(|c| {
            let mut s = c.prepare("SELECT model, free, source FROM models WHERE provider = ?1 ORDER BY ord")?;
            let rows: Vec<ModelRow> = s
                .query_map(params![provider], |r| Ok(ModelRow { model: r.get(0)?, free: r.get::<_, i64>(1)? != 0, source: r.get(2)? }))?
                .collect::<rusqlite::Result<_>>()?;
            let meta: Option<(String, Option<String>)> = c
                .query_row("SELECT fetched, error FROM models_meta WHERE provider = ?1", params![provider], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (fetched, err) = meta.map(|(a, b)| (Some(a), b)).unwrap_or((None, None));
            Ok((rows, fetched, err))
        })
    }
    pub fn models_put(&self, provider: &str, rows: &[ModelRow], error: Option<&str>) -> Result<()> {
        let mut c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = c.transaction()?;
        if error.is_none() {
            tx.execute("DELETE FROM models WHERE provider = ?1", params![provider])?;
            for (i, r) in rows.iter().enumerate() {
                tx.execute(
                    "INSERT OR REPLACE INTO models(provider, model, free, source, ord) VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![provider, r.model, r.free as i64, r.source, i as i64],
                )?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO models_meta(provider, fetched, error) VALUES(?1, ?2, ?3)",
            params![provider, now(), error],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---- calls ----
    pub fn log_call(&self, r: &CallRow) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO calls(at, provider, model, kind, task_id, duration_ms, tokens_in, tokens_out, ok, error)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![now(), r.provider, r.model, r.kind, r.task_id, r.duration_ms, r.tokens_in, r.tokens_out, r.ok as i64, r.error],
            )
            .map(|_| ())
        })
    }
}
