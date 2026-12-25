use crate::db::Db;
use crate::jobs::NewJob;
use crate::types::{iso_date, vn_day_start, vn_now, Payment};
use anyhow::Result;
use chrono::{DateTime, NaiveDate, TimeDelta, Timelike, Utc};
use rusqlite::params;
use serde::Serialize;
use std::ops::Range;
use std::sync::{Arc, Mutex};

#[derive(Debug, Serialize)]
pub struct Total {
    #[serde(with = "iso_date")]
    pub at: DateTime<Utc>,
    pub count: i64,
    pub amount: i64,
}

/// Every incoming transfer Mypay has seen.
pub struct Payments {
    db: Arc<Db>,
    recent: Mutex<Vec<Payment>>,
}

impl Payments {
    pub fn open(db: Arc<Db>) -> Result<Self> {
        let mut recent = Vec::new();
        {
            let conn = db.connection.lock().unwrap();
            let cutoff = (Utc::now() - TimeDelta::days(180)).timestamp_millis();
            conn.execute("DELETE FROM payments WHERE date < ?", [cutoff])?;
            let mut query =
                conn.prepare("SELECT payment FROM payments ORDER BY date DESC, rowid DESC LIMIT 500")?;
            for row in query.query_map([], |row| row.get::<_, String>(0))? {
                recent.push(serde_json::from_str(&row?)?);
            }
        }
        Ok(Self {
            db,
            recent: Mutex::new(recent),
        })
    }

    /// The newest 500, newest first.
    pub fn list(&self) -> Vec<Payment> {
        self.recent.lock().unwrap().clone()
    }

    /// Everything stored from that time, newest first.
    pub fn between(&self, range: Range<DateTime<Utc>>) -> Result<Vec<Payment>> {
        let conn = self.db.connection.lock().unwrap();
        let mut query = conn.prepare_cached(
            "SELECT payment FROM payments WHERE date >= ? AND date < ? ORDER BY date DESC, rowid DESC",
        )?;
        let range = [range.start.timestamp_millis(), range.end.timestamp_millis()];
        let rows = query.query_map(range, |row| row.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// Count and amount of every day in Vietnam, or of every hour of a single day.
    pub fn totals(&self, first: NaiveDate, last: NaiveDate) -> Result<Vec<Total>> {
        let step = if first == last {
            TimeDelta::hours(1)
        } else {
            TimeDelta::days(1)
        };
        let start = vn_day_start(first);
        let end = vn_day_start(last) + TimeDelta::days(1);
        let mut totals: Vec<Total> = (0..)
            .map(|index| start + step * index)
            .take_while(|at| *at < end)
            .map(|at| Total {
                at,
                count: 0,
                amount: 0,
            })
            .collect();
        let conn = self.db.connection.lock().unwrap();
        let mut query = conn.prepare_cached(
            "SELECT (date - ?1) / ?3, COUNT(*), SUM(json_extract(payment, '$.amount'))
             FROM payments WHERE date >= ?1 AND date < ?2 GROUP BY 1",
        )?;
        let limits = [
            start.timestamp_millis(),
            end.timestamp_millis(),
            step.num_milliseconds(),
        ];
        let mut rows = query.query(limits)?;
        while let Some(row) = rows.next()? {
            let total = &mut totals[row.get::<_, u32>(0)? as usize];
            (total.count, total.amount) = (row.get(1)?, row.get(2)?);
        }
        Ok(totals)
    }

    /// Stores transfers not seen before, in one transaction with the jobs that
    /// announce them, and returns them.
    pub fn add(&self, found: &[Payment], jobs_for: impl Fn(&Payment) -> Vec<NewJob>) -> Result<Vec<Payment>> {
        let mut conn = self.db.connection.lock().unwrap();
        let tx = conn.transaction()?;
        let now = vn_now();
        let cutoff = (now - TimeDelta::days(180)).timestamp_millis();
        let removed = tx.execute("DELETE FROM payments WHERE date < ?", [cutoff])?;
        let mut created = Vec::new();
        {
            let mut seen = tx.prepare_cached("SELECT 1 FROM payments WHERE transaction_id = ?")?;
            let mut insert =
                tx.prepare_cached("INSERT INTO payments(transaction_id,date,payment) VALUES(?,?,?)")?;
            for payment in found {
                if payment.date.timestamp_millis() < cutoff || seen.exists([&payment.transaction_id])? {
                    continue;
                }
                let mut payment = payment.clone();
                let date = payment.date.with_timezone(now.offset());
                if date.date_naive() == now.date_naive() && date.num_seconds_from_midnight() == 0 {
                    payment.date = now.to_utc();
                }
                insert.execute(params![
                    payment.transaction_id,
                    payment.date.timestamp_millis(),
                    serde_json::to_string(&payment)?
                ])?;
                for job in jobs_for(&payment) {
                    job.insert(&tx, crate::types::now().timestamp_millis())?;
                }
                created.push(payment);
            }
        }
        tx.commit()?;
        if removed != 0 || !created.is_empty() {
            let mut recent = self.recent.lock().unwrap();
            recent.retain(|p| p.date.timestamp_millis() >= cutoff);
            recent.extend_from_slice(&created);
            recent.sort_by_key(|p| std::cmp::Reverse(p.date));
            recent.truncate(500);
        }
        Ok(created)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{JobKind, Jobs};
    use crate::types::GateType;

    fn payment(id: i64) -> Payment {
        Payment {
            transaction_id: id.to_string(),
            content: "CK".into(),
            amount: 10000,
            date: Utc::now() - TimeDelta::minutes(id),
            gate: GateType::Mbbank,
            account_receiver: "123".into(),
        }
    }

    fn job(payment: &Payment) -> Vec<NewJob> {
        vec![NewJob {
            kind: JobKind::Webhook,
            target: "shop".into(),
            payment: payment.clone(),
        }]
    }

    #[test]
    fn announced_once_even_outside_the_newest_500_and_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mypay.db");
        let p = payment(700);
        {
            let store = Payments::open(Arc::new(Db::open(&path).unwrap())).unwrap();
            assert_eq!(store.add(&[p.clone(), p.clone()], job).unwrap().len(), 1);
            let mut more: Vec<_> = (0..501).map(payment).collect();
            more.push(payment(181 * 1440));
            assert_eq!(store.add(&more, |_| vec![]).unwrap().len(), 501);
            assert!(store
                .add(std::slice::from_ref(&p), |_| panic!())
                .unwrap()
                .is_empty());
            let list = store.list();
            assert_eq!(list.len(), 500);
            assert!(list.windows(2).all(|w| w[0].date >= w[1].date));
            assert!(!list.iter().any(|item| item.transaction_id == p.transaction_id));
        }
        let db = Arc::new(Db::open(&path).unwrap());
        let store = Payments::open(db.clone()).unwrap();
        assert_eq!(store.list().len(), 500);
        assert!(store.add(&[p], |_| panic!()).unwrap().is_empty());
        let jobs = Jobs::new(db).list(10).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "700-shop");
    }

    #[test]
    fn totals_and_ranges_follow_days_in_vietnam() {
        let store = Payments::open(Arc::new(Db::in_memory().unwrap())).unwrap();
        let today = vn_now().date_naive();
        let yesterday = today - TimeDelta::days(1);
        let at = |id: &str, date: DateTime<Utc>| Payment {
            transaction_id: id.into(),
            date,
            ..payment(1)
        };
        let midnight = vn_day_start(yesterday);
        let found = [
            at("before", midnight - TimeDelta::seconds(1)),
            at("first", midnight),
            at("last", midnight + TimeDelta::seconds(24 * 3600 - 1)),
        ];
        store.add(&found, |_| vec![]).unwrap();

        let days = store.totals(yesterday - TimeDelta::days(1), today).unwrap();
        let days: Vec<_> = days.iter().map(|day| (day.count, day.amount)).collect();
        assert_eq!(days, [(1, 10000), (2, 20000), (0, 0)]);
        let hours = store.totals(yesterday, yesterday).unwrap();
        assert_eq!(hours.len(), 24);
        assert_eq!((hours[0].count, hours[1].count, hours[23].count), (1, 0, 1));
        assert_eq!(hours[0].at, midnight);

        let list = store.between(midnight..vn_day_start(today)).unwrap();
        let ids: Vec<_> = list.iter().map(|p| &p.transaction_id[..]).collect();
        assert_eq!(ids, ["last", "first"]);
    }

    #[test]
    fn a_job_write_failure_rolls_back_the_payment_and_cache() {
        let db = Arc::new(Db::in_memory().unwrap());
        let store = Payments::open(db.clone()).unwrap();
        db.connection
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject BEFORE INSERT ON jobs BEGIN SELECT RAISE(ABORT,'full'); END;",
            )
            .unwrap();
        let mut p = payment(1);
        p.date = vn_now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(crate::types::vn_zone())
            .unwrap()
            .to_utc();
        assert!(store.add(std::slice::from_ref(&p), job).is_err());
        assert!(store.list().is_empty());
        db.connection
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject")
            .unwrap();
        let added = store.add(std::slice::from_ref(&p), job).unwrap();
        assert!((Utc::now() - added[0].date).num_seconds() < 5);
        assert!(store.add(&[p], job).unwrap().is_empty());
        assert_eq!(store.list(), added);
        assert_eq!(
            Jobs::new(db).list(1).unwrap()[0].payment.date.timestamp_millis(),
            added[0].date.timestamp_millis()
        );
    }
}
