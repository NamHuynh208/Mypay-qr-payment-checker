use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// The SQLite file next to config.yml: received payments and the job queue.
pub struct Db {
    pub(crate) connection: Mutex<Connection>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        crate::payment_config::open_private(path, std::fs::OpenOptions::new().append(true))?;
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(connection: Connection) -> Result<Self> {
        connection.busy_timeout(Duration::from_secs(5))?;
        // WAL is unsafe on some Docker bind mounts.
        connection.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;")?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        ensure!(version <= 1, "Unsupported mypay.db version: {version}");
        if version == 0 {
            connection.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE payments (
                    transaction_id TEXT PRIMARY KEY NOT NULL,
                    date INTEGER NOT NULL,
                    payment TEXT NOT NULL
                 );
                 CREATE INDEX payments_date ON payments(date);
                 CREATE TABLE jobs (
                    kind TEXT NOT NULL,
                    id TEXT NOT NULL,
                    target TEXT NOT NULL,
                    payment TEXT NOT NULL,
                    state TEXT NOT NULL DEFAULT 'waiting',
                    attempts INTEGER NOT NULL DEFAULT 0,
                    error TEXT,
                    updated INTEGER NOT NULL,
                    due INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY(kind, id)
                 );
                 CREATE INDEX jobs_due ON jobs(kind, state, due);
                 CREATE INDEX jobs_updated ON jobs(updated);
                 PRAGMA user_version=1;
                 COMMIT;",
            )?;
        }
        // Older versions ignore them, so they need no new version number.
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS ended_sessions(expires_at INTEGER PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS refused_logins(
                name TEXT PRIMARY KEY NOT NULL, details TEXT NOT NULL, reason TEXT NOT NULL
             );",
        )?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    /// Remembers a dashboard session that was signed out before it expires, in case someone
    /// has copied its cookie.
    pub fn end_session(&self, expires_at: i64) -> Result<()> {
        let conn = self.connection.lock().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        conn.execute("DELETE FROM ended_sessions WHERE expires_at < ?", [now])?;
        conn.execute("INSERT OR IGNORE INTO ended_sessions VALUES(?)", [expires_at])?;
        Ok(())
    }

    pub fn has_ended(&self, expires_at: i64) -> Result<bool> {
        let conn = self.connection.lock().unwrap();
        let mut query = conn.prepare_cached("SELECT 1 FROM ended_sessions WHERE expires_at = ?")?;
        Ok(query.exists([expires_at])?)
    }

    /// Remembers why a bank refused its login details, or forgets it.
    pub fn set_refusal(&self, name: &str, refusal: Option<(&str, &str)>) -> Result<()> {
        let conn = self.connection.lock().unwrap();
        match refusal {
            Some((details, reason)) => conn.execute(
                "INSERT OR REPLACE INTO refused_logins VALUES(?,?,?)",
                [name, details, reason],
            )?,
            None => conn.execute("DELETE FROM refused_logins WHERE name = ?", [name])?,
        };
        Ok(())
    }

    /// The reason, while the bank has the same details.
    pub fn refusal(&self, name: &str, details: &str) -> Result<Option<String>> {
        let conn = self.connection.lock().unwrap();
        let reason = conn.query_row(
            "SELECT reason FROM refused_logins WHERE name = ? AND details = ?",
            [name, details],
            |row| row.get(0),
        );
        Ok(reason.optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_file_with_durable_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mypay.db");
        // Also one that came from a copy with the usual rights.
        std::fs::write(&path, "").unwrap();
        let db = Db::open(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        let conn = db.connection.lock().unwrap();
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "delete");
        for (key, value) in [("synchronous", 2), ("busy_timeout", 5000), ("user_version", 1)] {
            assert_eq!(
                conn.query_row(&format!("PRAGMA {key}"), [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                value
            );
        }
    }
}
