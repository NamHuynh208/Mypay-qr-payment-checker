use crate::db::Db;
use crate::jobs::NewJob;
use crate::types::{iso_date, vn_day_start, vn_now, vn_zone, Payment};
use anyhow::Result;
use chrono::{DateTime, NaiveDate, TimeDelta, Timelike, Utc};
use rusqlite::{params, Connection};
use serde::Serialize;
use std::ops::Range;
use std::sync::{Arc, Mutex};

/// Banks use some reference numbers again, such as the VCB counter. The same number with
/// another amount, or this long after, is another transfer. The date itself can move a little:
/// some banks give only the day at first.
const REUSED_AFTER: TimeDelta = TimeDelta::days(3);

#[derive(Debug, Serialize)]
pub struct Total {
    #[serde(with = "iso_date")]
    pub at: DateTime<Utc>,
    pub count: i64,
    pub amount: i64,
}

/// One damaged row must not hide the others, or keep Mypay from starting.
fn read(row: &str) -> Option<Payment> {
    serde_json::from_str(row)
        .inspect_err(|error| tracing::error!("Skipped an unreadable transaction in mypay.db: {error}"))
        .ok()
}

/// Whether two transfers with one id are the same. Two accounts at one bank can get the same id:
/// with the same description it is one transfer, and the owner has only corrected the account
/// number. To the same account on the same day, the bank writes the description in another way.
fn is_same(a: &Payment, b: &Payment) -> bool {
    let day = |payment: &Payment| payment.date.with_timezone(&vn_zone()).date_naive();
    a.amount == b.amount
        && (a.date.timestamp_millis() - b.date.timestamp_millis()).abs() < REUSED_AFTER.num_milliseconds()
        && (a.content == b.content || a.account_receiver == b.account_receiver && day(a) == day(b))
}

/// The stored transfers with that id; None for a damaged one.
fn with_id(conn: &Connection, id: &str) -> Result<Vec<Option<Payment>>> {
    // '$' follows '#', so this also finds the ids that got a day and an amount in `add`.
    let mut query = conn.prepare_cached(
        "SELECT payment FROM payments
         WHERE transaction_id = ?1 OR (transaction_id > ?1 || '#' AND transaction_id < ?1 || '$')",
    )?;
    let rows = query.query_map([id], |row| row.get::<_, String>(0))?;
    Ok(rows
        .map(|row| Ok(serde_json::from_str(&row?).ok()))
        .collect::<rusqlite::Result<_>>()?)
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
                recent.extend(read(&row?));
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

    pub fn count(&self) -> Result<i64> {
        let conn = self.db.connection.lock().unwrap();
        Ok(conn.query_row("SELECT COUNT(*) FROM payments", [], |row| row.get(0))?)
    }

    /// That transfer as it was stored, with the id that webhooks and bots tell.
    pub fn stored(&self, payment: &Payment) -> Payment {
        let conn = self.db.connection.lock().unwrap();
        let known = with_id(&conn, &payment.transaction_id).unwrap_or_default();
        let mut known = known.into_iter().flatten();
        known
            .find(|known| is_same(known, payment))
            .unwrap_or_else(|| payment.clone())
    }

    /// Everything stored from that time, newest first.
    pub fn between(&self, range: Range<DateTime<Utc>>) -> Result<Vec<Payment>> {
        let conn = self.db.connection.lock().unwrap();
        let mut query = conn.prepare_cached(
            "SELECT payment FROM payments WHERE date >= ? AND date < ? ORDER BY date DESC, rowid DESC",
        )?;
        let range = [range.start.timestamp_millis(), range.end.timestamp_millis()];
        let rows = query.query_map(range, |row| row.get::<_, String>(0))?;
        rows.filter_map(|row| row.map(|row| read(&row)).transpose())
            .map(|row| Ok(row?))
            .collect()
    }

    /// Count and amount of every day in Vietnam, or of every hour of a single day, without the
    /// fake money of the simulator.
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
             FROM payments WHERE date >= ?1 AND date < ?2
                AND CASE WHEN json_valid(payment) THEN json_extract(payment, '$.gate') <> 'TEST'
                    AND json_type(payment, '$.amount') = 'integer' END
             GROUP BY 1",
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
            let mut insert =
                tx.prepare_cached("INSERT INTO payments(transaction_id,date,payment) VALUES(?,?,?)")?;
            for payment in found {
                if payment.date.timestamp_millis() < cutoff {
                    continue;
                }
                let known = with_id(&tx, &payment.transaction_id)?;
                // A damaged row was announced when it was stored.
                if known
                    .iter()
                    .any(|known| known.as_ref().is_none_or(|known| is_same(known, payment)))
                {
                    continue;
                }
                let mut payment = payment.clone();
                let date = payment.date.with_timezone(now.offset());
                if !known.is_empty() {
                    // Shops ignore an id they know, so this transfer needs one of its own.
                    let own = format!("#{}-{}", date.format("%Y%m%d"), payment.amount);
                    payment.transaction_id.push_str(&own);
                    let account = |known: &Payment| known.account_receiver == payment.account_receiver;
                    if !known.iter().flatten().all(account) {
                        payment.transaction_id.push('-');
                        payment.transaction_id.push_str(&payment.account_receiver);
                    }
                }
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
        let jobs = Jobs::new(db).list(10, None).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "700@shop");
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
            Jobs::new(db).list(1, None).unwrap()[0]
                .payment
                .date
                .timestamp_millis(),
            added[0].date.timestamp_millis()
        );
    }

    #[test]
    fn two_accounts_can_get_the_same_id() {
        let store = Payments::open(Arc::new(Db::in_memory().unwrap())).unwrap();
        let to = |account: &str, content: &str| Payment {
            account_receiver: account.into(),
            content: content.into(),
            ..payment(1)
        };
        let both = [to("123", "DH1"), to("456", "DH2")];
        let added = store.add(&both, job).unwrap();
        let day = both[1].date.with_timezone(vn_now().offset()).format("%Y%m%d");
        let ids: Vec<_> = added.iter().map(|p| p.transaction_id.as_str()).collect();
        assert_eq!(ids, ["1".to_owned(), format!("1#{day}-10000-456")]);
        assert!(store.add(&both, job).unwrap().is_empty());
        // Neither an account number that the owner corrects nor a description that the bank
        // writes in another way makes a new transfer.
        for same in [to("0123", "DH1"), to("123", "DH1 FT99")] {
            assert!(store.add(&[same], job).unwrap().is_empty());
        }
        // Whoever asks for a transfer gets the id that the webhook told.
        let stored = |payment: &Payment| store.stored(payment).transaction_id;
        assert_eq!(stored(&both[1]), added[1].transaction_id);
        assert_eq!(stored(&to("123", "DH1 FT99")), "1");
        assert_eq!(stored(&payment(7)), "7");
    }

    #[test]
    fn a_reference_used_again_the_next_day_for_the_same_price_is_another_transfer() {
        let store = Payments::open(Arc::new(Db::in_memory().unwrap())).unwrap();
        let on = |days, content: &str| Payment {
            content: content.into(),
            date: Utc::now() - TimeDelta::days(days),
            ..payment(1)
        };
        let found = [on(2, "DH1001"), on(1, "DH1002")];
        assert_eq!(store.add(&found, job).unwrap().len(), 2);
        assert!(store.add(&found, job).unwrap().is_empty());
    }

    #[test]
    fn one_unreadable_row_does_not_stop_the_start() {
        let db = Arc::new(Db::in_memory().unwrap());
        let store = Payments::open(db.clone()).unwrap();
        store.add(&[payment(1), payment(2)], job).unwrap();
        let broken =
            "UPDATE payments SET payment = json_remove(payment, '$.gate') WHERE transaction_id = '1'";
        db.connection.lock().unwrap().execute(broken, []).unwrap();
        let store = Payments::open(db).unwrap();
        let ids = |payments: &[Payment]| {
            payments
                .iter()
                .map(|p| p.transaction_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&store.list()), ["2"]);
        let day = Utc::now() - TimeDelta::days(1)..Utc::now();
        assert_eq!(ids(&store.between(day).unwrap()), ["2"]);
        assert!(store.add(&[payment(1)], job).unwrap().is_empty());

        // Neither does one that is no JSON at all, for the scans and the statistics.
        let broken = "UPDATE payments SET payment = '{' WHERE transaction_id = '1'";
        store.db.connection.lock().unwrap().execute(broken, []).unwrap();
        assert_eq!(store.add(&[payment(1), payment(3)], job).unwrap().len(), 1);
        let today = vn_now().date_naive();
        let totals = store.totals(today - TimeDelta::days(1), today).unwrap();
        assert_eq!(totals.iter().map(|day| day.count).sum::<i64>(), 2);
        let broken = "UPDATE jobs SET payment = '{' WHERE id LIKE '1%'";
        store.db.connection.lock().unwrap().execute(broken, []).unwrap();
        assert_eq!(Jobs::new(store.db.clone()).list(10, None).unwrap().len(), 2);
    }

    #[test]
    fn a_reference_the_bank_uses_again_is_another_transfer() {
        let store = Payments::open(Arc::new(Db::in_memory().unwrap())).unwrap();
        let on = |days, amount| Payment {
            transaction_id: "vcbbank-5213 - 12345".into(),
            date: Utc::now() - TimeDelta::days(days),
            amount,
            ..payment(1)
        };
        let first = on(90, 50000);
        let moved = Payment {
            date: first.date + TimeDelta::hours(20),
            ..first.clone()
        };
        let scan = [first.clone(), moved, on(1, 50000), on(1, 990_000)];
        let added = store.add(&scan, job).unwrap();
        let day = scan[2].date.with_timezone(vn_now().offset()).format("%Y%m%d");
        let ids: Vec<_> = added.iter().map(|p| p.transaction_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "vcbbank-5213 - 12345".to_owned(),
                format!("vcbbank-5213 - 12345#{day}-50000"),
                format!("vcbbank-5213 - 12345#{day}-990000"),
            ]
        );
        // The next scan shows them again.
        assert!(store.add(&scan, job).unwrap().is_empty());
        assert_eq!(Jobs::new(store.db.clone()).list(10, None).unwrap().len(), 3);

        // Three days after the last one is far enough, a moment less is not.
        let last = scan[2].date;
        for (date, new) in [
            (last - REUSED_AFTER + TimeDelta::milliseconds(1), 0),
            (last - REUSED_AFTER, 1),
        ] {
            let again = Payment {
                date,
                ..scan[2].clone()
            };
            assert_eq!(store.add(&[again], job).unwrap().len(), new, "{date}");
        }
    }
}
