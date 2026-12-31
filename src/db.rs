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
             );
             CREATE TABLE IF NOT EXISTS transfer_claims(
                transaction_id TEXT NOT NULL,
                content TEXT NOT NULL,
                code TEXT NOT NULL,
                claimed_at INTEGER NOT NULL,
                PRIMARY KEY(transaction_id, content)
             );
             CREATE INDEX IF NOT EXISTS transfer_claims_claimed_at ON transfer_claims(claimed_at);",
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

    /// Atomically claims `(transaction_id, content)` for `code`, returning false when another code
    /// already owns the transfer. Stored in SQLite so claims survive restarts.
    pub fn claim_transfer(
        &self,
        transaction_id: &str,
        content: &str,
        code: &str,
        now_ms: i64,
        retain_since_ms: i64,
    ) -> Result<bool> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("database connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM transfer_claims WHERE claimed_at < ?",
            [retain_since_ms],
        )?;
        let inserted = tx.execute(
            "INSERT INTO transfer_claims (transaction_id, content, code, claimed_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(transaction_id, content) DO NOTHING",
            rusqlite::params![transaction_id, content, code, now_ms],
        )?;
        let owned = if inserted == 1 {
            true
        } else {
            let owner: String = tx.query_row(
                "SELECT code FROM transfer_claims WHERE transaction_id = ?1 AND content = ?2",
                rusqlite::params![transaction_id, content],
                |row| row.get(0),
            )?;
            owner == code
        };
        tx.commit()?;
        Ok(owned)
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

    #[test]
    fn transfer_claims_are_atomic_and_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mypay.db");
        let db = Db::open(&path).unwrap();

        // Fresh claim succeeds, same code is idempotent, different code is rejected.
        assert!(db.claim_transfer("FT1", "PAY1 PAY2", "PAY1", 1000, 0).unwrap());
        assert!(db.claim_transfer("FT1", "PAY1 PAY2", "PAY1", 1001, 0).unwrap());
        assert!(!db.claim_transfer("FT1", "PAY1 PAY2", "PAY2", 1002, 0).unwrap());

        // Different content with the same transaction_id is a distinct transfer.
        assert!(db.claim_transfer("FT1", "OTHER PAY2", "PAY2", 1003, 0).unwrap());

        // Retention cleanup allows re-claiming once older than retain_since_ms.
        assert!(db.claim_transfer("FT1", "PAY1 PAY2", "PAY2", 5000, 2000).unwrap());
        assert!(!db.claim_transfer("FT1", "PAY1 PAY2", "PAY1", 5001, 2000).unwrap());

        // Fail-closed when SQLite rejects writes.
        db.connection
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only = ON;")
            .unwrap();
        assert!(db.claim_transfer("FT2", "PAY3", "PAY3", 6000, 2000).is_err());
        db.connection
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only = OFF;")
            .unwrap();

        // Concurrent claims across two connections: strictly one winner.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for code in ["ORDER1", "ORDER2"] {
            let path = path.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let handle_db = Db::open(&path).unwrap();
                barrier.wait();
                handle_db
                    .claim_transfer("FT-RACE", "ORDER1 ORDER2", code, 7000, 2000)
                    .unwrap()
            }));
        }
        let mut results: Vec<bool> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        results.sort();
        assert_eq!(results, vec![false, true]);
    }
}
