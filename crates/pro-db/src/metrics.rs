//! What sites and the server used, added up per minute, hour and day.
//!
//! The edge and the process watcher hand over one minute at a time, and the
//! same figures are added to the running minute, hour and day. So there is no
//! nightly job turning minutes into hours: an hour is right as soon as it is
//! looked at, and only the clean-up has to run.
use chrono::{DateTime, Utc};
use pro_core::{DbErrorExt, Result};
use sqlx::any::AnyRow;
use sqlx::Row;
use std::collections::HashMap;

use crate::Db;

/// How finely a reading is added up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grain {
    Minute,
    Hour,
    Day,
}

impl Grain {
    const ALL: [Grain; 3] = [Grain::Minute, Grain::Hour, Grain::Day];

    fn key(self) -> &'static str {
        match self {
            Grain::Minute => "m",
            Grain::Hour => "h",
            Grain::Day => "d",
        }
    }

    /// The start of the minute, hour or day `t` is in.
    pub fn floor(self, t: DateTime<Utc>) -> String {
        t.format(match self {
            Grain::Minute => "%Y-%m-%dT%H:%M:00Z",
            Grain::Hour => "%Y-%m-%dT%H:00:00Z",
            Grain::Day => "%Y-%m-%dT00:00:00Z",
        })
        .to_string()
    }

    /// How long readings are kept.
    fn kept(self) -> chrono::Duration {
        match self {
            Grain::Minute => chrono::Duration::hours(49),
            Grain::Hour => chrono::Duration::days(91),
            Grain::Day => chrono::Duration::days(731),
        }
    }
}

macro_rules! figures {
    ($(#[$doc:meta])* $name:ident: add $($add:ident),+; most $($most:ident),+; set $($set:ident),*) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
        pub struct $name {
            $(pub $add: i64,)+
            $(pub $most: i64,)+
            $(pub $set: i64,)*
        }
        impl $name {
            const ADD: &'static [&'static str] = &[$(stringify!($add)),+];
            const MOST: &'static [&'static str] = &[$(stringify!($most)),+];
            const SET: &'static [&'static str] = &[$(stringify!($set)),*];

            fn columns() -> Vec<&'static str> {
                [Self::ADD, Self::MOST, Self::SET].concat()
            }
            fn values(&self) -> Vec<i64> {
                vec![$(self.$add,)+ $(self.$most,)+ $(self.$set,)*]
            }
            fn of(row: &AnyRow) -> Self {
                Self {
                    $($add: row.get(stringify!($add)),)+
                    $($most: row.get(stringify!($most)),)+
                    $($set: row.get(stringify!($set)),)*
                }
            }
            /// Put a later stretch of time on top of this one.
            pub fn add(&mut self, o: &Self) {
                $(self.$add += o.$add;)+
                $(self.$most = self.$most.max(o.$most);)+
                $(if o.$set > 0 { self.$set = o.$set; })*
            }
        }
    };
}

figures! {
    /// One site over some stretch of time.
    Site: add requests, pages, bytes_in, bytes_out, refused, errors, answer_ms, wakes, wake_ms, crashes, up_secs, cpu_ms, memory_secs;
    most slowest_ms, memory_peak, files_peak;
    set
}

figures! {
    /// The server over some stretch of time.
    Server: add readings, cpu_sum, load_sum, memory_sum, net_in, net_out, running_sum;
    most cpu_peak, memory_peak, running_peak;
    set memory_total, disk_used, disk_total
}

impl Site {
    pub fn is_empty(&self) -> bool {
        self.requests == 0 && self.up_secs == 0 && self.crashes == 0 && self.wakes == 0
    }
    /// Average time to the first byte, in milliseconds.
    pub fn answer(&self) -> i64 {
        self.answer_ms / self.requests.max(1)
    }
    /// Average memory while it was running.
    pub fn memory(&self) -> i64 {
        self.memory_secs / self.up_secs.max(1)
    }
}

impl Server {
    fn mean(&self, sum: i64) -> i64 {
        sum / self.readings.max(1)
    }
    /// Percent of the whole server.
    pub fn cpu(&self) -> f64 {
        self.mean(self.cpu_sum) as f64 / 100.0
    }
    pub fn load(&self) -> f64 {
        self.mean(self.load_sum) as f64 / 100.0
    }
    pub fn memory(&self) -> i64 {
        self.mean(self.memory_sum)
    }
    pub fn running(&self) -> f64 {
        self.running_sum as f64 / self.readings.max(1) as f64
    }
}

async fn insert(tx: &mut sqlx::Transaction<'_, sqlx::Any>, table: &str, keys: &[(&str, &str)], columns: &[&str], values: &[i64], tail: &str) -> Result<()> {
    let names: Vec<&str> = keys.iter().map(|(k, _)| *k).chain(columns.iter().copied()).collect();
    let marks = vec!["?"; names.len()].join(", ");
    let sql = format!("INSERT INTO {table} ({}) VALUES ({marks}) {tail}", names.join(", "));
    let mut q = sqlx::query(&sql);
    for (_, v) in keys {
        q = q.bind(*v);
    }
    for v in values {
        q = q.bind(*v);
    }
    q.execute(&mut **tx).await.db_err()?;
    Ok(())
}

/// Add one minute of every site, and of the server, to what is there.
pub async fn record(pool: &Db, at: DateTime<Utc>, sites: &[(String, Site)], server: Option<&Server>) -> Result<()> {
    let mut tx = pool.begin().await.db_err()?;
    let site_tail = crate::dialect::add_up(&["tenant_id", "grain", "at"], Site::ADD, Site::MOST, Site::SET);
    let server_tail = crate::dialect::add_up(&["grain", "at"], Server::ADD, Server::MOST, Server::SET);
    for grain in Grain::ALL {
        let start = grain.floor(at);
        for (tenant, site) in sites.iter().filter(|(_, s)| !s.is_empty()) {
            let keys = [("tenant_id", tenant.as_str()), ("grain", grain.key()), ("at", start.as_str())];
            insert(&mut tx, "site_metrics", &keys, &Site::columns(), &site.values(), &site_tail).await?;
        }
        if let Some(server) = server {
            let keys = [("grain", grain.key()), ("at", start.as_str())];
            insert(&mut tx, "server_metrics", &keys, &Server::columns(), &server.values(), &server_tail).await?;
        }
    }
    tx.commit().await.db_err()
}

/// A stretch of time, and how finely to read it.
#[derive(Debug, Clone)]
pub struct Span {
    pub grain: Grain,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

impl Span {
    pub fn last(grain: Grain, long: chrono::Duration) -> Self {
        let to = Utc::now();
        Self { grain, from: to - long, to }
    }
    fn from_text(&self) -> String {
        self.grain.floor(self.from)
    }
    fn to_text(&self) -> String {
        self.to.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    }
}

/// How long a sleeping site took to answer again, on average over the last
/// month, in milliseconds. Nothing until one has been woken.
pub async fn wake_time(pool: &Db) -> Result<Option<i64>> {
    let from = Grain::Day.floor(Utc::now() - chrono::Duration::days(30));
    let row: (i64, i64) = sqlx::query_as(
        "SELECT CAST(COALESCE(SUM(wake_ms), 0) AS SIGNED), CAST(COALESCE(SUM(wakes), 0) AS SIGNED) FROM site_metrics WHERE grain = 'd' AND at >= ?",
    )
    .bind(from)
    .fetch_one(pool)
    .await
    .db_err()?;
    Ok((row.1 > 0).then(|| row.0 / row.1))
}

/// One site's readings, oldest first.
pub async fn site(pool: &Db, tenant_id: &str, span: &Span) -> Result<Vec<(String, Site)>> {
    let rows = sqlx::query(&format!(
        "SELECT at, {} FROM site_metrics WHERE tenant_id = ? AND grain = ? AND at >= ? AND at < ? ORDER BY at",
        Site::columns().join(", ")
    ))
    .bind(tenant_id)
    .bind(span.grain.key())
    .bind(span.from_text())
    .bind(span.to_text())
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(|r| (r.get("at"), Site::of(r))).collect())
}

fn sums() -> String {
    // MySQL adds up into a DECIMAL, which cannot be read through `Any`.
    let sum = |f: &'static str| move |c: &&str| format!("CAST({f}({c}) AS SIGNED) AS {c}");
    Site::ADD.iter().map(|c| sum("SUM")(c)).chain(Site::MOST.iter().map(|c| sum("MAX")(c))).collect::<Vec<_>>().join(", ")
}

/// Every site added up over the span, by site.
pub async fn by_site(pool: &Db, span: &Span) -> Result<HashMap<String, Site>> {
    let rows = sqlx::query(&format!(
        "SELECT tenant_id, {} FROM site_metrics WHERE grain = ? AND at >= ? AND at < ? GROUP BY tenant_id",
        sums()
    ))
    .bind(span.grain.key())
    .bind(span.from_text())
    .bind(span.to_text())
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(|r| (r.get("tenant_id"), Site::of(r))).collect())
}

/// All sites together over time.
pub async fn all_sites(pool: &Db, span: &Span) -> Result<Vec<(String, Site)>> {
    let rows = sqlx::query(&format!(
        "SELECT at, {} FROM site_metrics WHERE grain = ? AND at >= ? AND at < ? GROUP BY at ORDER BY at",
        sums()
    ))
    .bind(span.grain.key())
    .bind(span.from_text())
    .bind(span.to_text())
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(|r| (r.get("at"), Site::of(r))).collect())
}

pub async fn server(pool: &Db, span: &Span) -> Result<Vec<(String, Server)>> {
    let rows = sqlx::query(&format!(
        "SELECT at, {} FROM server_metrics WHERE grain = ? AND at >= ? AND at < ? ORDER BY at",
        Server::columns().join(", ")
    ))
    .bind(span.grain.key())
    .bind(span.from_text())
    .bind(span.to_text())
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(|r| (r.get("at"), Server::of(r))).collect())
}

/// Forget readings past their time.
pub async fn purge(pool: &Db) -> Result<()> {
    for grain in Grain::ALL {
        let before = grain.floor(Utc::now() - grain.kept());
        for table in ["site_metrics", "server_metrics"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE grain = ? AND at < ?"))
                .bind(grain.key())
                .bind(&before)
                .execute(pool)
                .await
                .db_err()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_minute_is_added_to_its_hour_and_its_day() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let account = crate::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let t = crate::tenants::create(&pool, &account.id, "alice", "Alice", "starter", "2026-01-01T00:00:00Z", 21000, 21010)
            .await
            .unwrap();
        let at = Utc::now() - chrono::Duration::minutes(3);
        let one = Site { requests: 10, answer_ms: 100, slowest_ms: 40, memory_secs: 6000, up_secs: 60, memory_peak: 120, ..Default::default() };
        let two = Site { requests: 5, answer_ms: 200, slowest_ms: 90, memory_secs: 3000, up_secs: 60, memory_peak: 90, errors: 1, ..Default::default() };
        let server = Server { readings: 4, cpu_sum: 4000, cpu_peak: 1500, disk_used: 10, disk_total: 100, ..Default::default() };
        // The same minute twice, as when a platform is restarted within it.
        record(&pool, at, &[(t.id.clone(), one)], Some(&server)).await.unwrap();
        record(&pool, at, &[(t.id.clone(), two)], Some(&Server { disk_used: 12, ..server.clone() })).await.unwrap();

        for grain in Grain::ALL {
            let span = Span::last(grain, chrono::Duration::days(1));
            let rows = site(&pool, &t.id, &span).await.unwrap();
            assert_eq!(rows.len(), 1, "{grain:?}");
            let s = &rows[0].1;
            assert_eq!((s.requests, s.errors, s.slowest_ms, s.memory_peak), (15, 1, 90, 120));
            assert_eq!((s.answer(), s.memory()), (20, 75));
            assert_eq!(by_site(&pool, &span).await.unwrap()[&t.id], *s);
            assert_eq!(all_sites(&pool, &span).await.unwrap()[0].1, *s);
            let m = &super::server(&pool, &span).await.unwrap()[0].1;
            assert_eq!((m.cpu(), m.disk_used, m.readings), (10.0, 12, 8));
        }
        // A site that did nothing leaves no row behind.
        record(&pool, at, &[(t.id.clone(), Site::default())], None).await.unwrap();
        purge(&pool).await.unwrap();
        assert_eq!(site(&pool, &t.id, &Span::last(Grain::Minute, chrono::Duration::hours(1))).await.unwrap().len(), 1);
        record(&pool, Utc::now() - chrono::Duration::days(100), &[(t.id.clone(), Site { requests: 1, ..Default::default() })], None).await.unwrap();
        purge(&pool).await.unwrap();
        let year = |g| Span::last(g, chrono::Duration::days(365));
        assert_eq!(site(&pool, &t.id, &year(Grain::Hour)).await.unwrap().len(), 1);
        assert_eq!(site(&pool, &t.id, &year(Grain::Day)).await.unwrap().len(), 2);
    }
}
