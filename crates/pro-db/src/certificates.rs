//! The certificates the edge serves with, and how each order is going.
use crate::Db;
use pro_core::{ids, now_iso, DbErrorExt, Result};
use sqlx::any::AnyRow;
use sqlx::Row;

pub const ISSUED: &str = "issued";
pub const UPLOADED: &str = "uploaded";

/// The longest chain MySQL can hand back through the `Any` driver.
pub const MAX_CHAIN: usize = 16_000;

#[derive(Debug, Clone)]
pub struct Certificate {
    pub id: String,
    pub hostname: String,
    pub source: String,
    pub status: String,
    pub chain_pem: String,
    pub key_sealed: String,
    pub names: String,
    pub issuer: String,
    pub not_before: Option<String>,
    pub not_after: Option<String>,
    pub attempts: i64,
    pub next_try_at: Option<String>,
    pub last_error: Option<String>,
    pub warned_at: Option<String>,
    pub updated_at: String,
}

impl Certificate {
    /// Whether there is a certificate here at all, as opposed to an order
    /// that has not succeeded yet.
    pub fn is_held(&self) -> bool {
        !self.chain_pem.is_empty()
    }

    /// Held, and not expired.
    pub fn is_valid(&self) -> bool {
        self.is_held() && !pro_core::has_passed(self.not_after.as_deref())
    }
}

const COLS: &str = "id, hostname, source, status, chain_pem, key_sealed, names, issuer, \
                    not_before, not_after, attempts, next_try_at, last_error, warned_at, updated_at";

fn map(row: &AnyRow) -> Certificate {
    Certificate {
        id: row.get("id"),
        hostname: row.get("hostname"),
        source: row.get("source"),
        status: row.get("status"),
        chain_pem: row.get("chain_pem"),
        key_sealed: row.get("key_sealed"),
        names: row.get("names"),
        issuer: row.get("issuer"),
        not_before: row.get("not_before"),
        not_after: row.get("not_after"),
        attempts: row.get("attempts"),
        next_try_at: row.get("next_try_at"),
        last_error: row.get("last_error"),
        warned_at: row.get("warned_at"),
        updated_at: row.get("updated_at"),
    }
}

pub async fn all(pool: &Db) -> Result<Vec<Certificate>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM certificates ORDER BY hostname, source"))
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn find(pool: &Db, hostname: &str, source: &str) -> Result<Option<Certificate>> {
    let row = sqlx::query(&format!(
        "SELECT {COLS} FROM certificates WHERE hostname = ? AND source = ?"
    ))
    .bind(hostname)
    .bind(source)
    .fetch_optional(pool)
    .await
    .db_err()?;
    Ok(row.as_ref().map(map))
}

/// A certificate ready to be saved.
pub struct Ready<'a> {
    pub hostname: &'a str,
    pub source: &'a str,
    pub chain_pem: &'a str,
    pub key_sealed: &'a str,
    pub names: &'a str,
    pub issuer: &'a str,
    pub not_before: &'a str,
    pub not_after: &'a str,
}

/// Make sure there is a row for this name, so an order has somewhere to
/// record how it went.
async fn ensure(pool: &Db, hostname: &str, source: &str) -> Result<()> {
    if find(pool, hostname, source).await?.is_some() {
        return Ok(());
    }
    let now = now_iso();
    let made = sqlx::query(
        "INSERT INTO certificates (id, hostname, source, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(ids::object_id())
    .bind(hostname)
    .bind(source)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await;
    match made {
        Ok(_) => Ok(()),
        // Somebody else made it in the meantime, which is just as good.
        Err(_) if find(pool, hostname, source).await?.is_some() => Ok(()),
        Err(e) => Err(e).db_err(),
    }
}

pub async fn save(pool: &Db, c: Ready<'_>) -> Result<()> {
    ensure(pool, c.hostname, c.source).await?;
    sqlx::query(
        "UPDATE certificates SET status = 'active', chain_pem = ?, key_sealed = ?, names = ?, \
         issuer = ?, not_before = ?, not_after = ?, attempts = 0, next_try_at = NULL, \
         last_error = NULL, warned_at = NULL, updated_at = ? WHERE hostname = ? AND source = ?",
    )
    .bind(c.chain_pem)
    .bind(c.key_sealed)
    .bind(c.names.chars().take(4000).collect::<String>())
    .bind(c.issuer.chars().take(255).collect::<String>())
    .bind(c.not_before)
    .bind(c.not_after)
    .bind(now_iso())
    .bind(c.hostname)
    .bind(c.source)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

/// Record that an order failed, and when to try again.
///
/// The authority limits how often a name may fail, so the wait grows quickly:
/// five minutes, half an hour, two hours, six, then once a day.
pub async fn failed(pool: &Db, hostname: &str, error: &str) -> Result<()> {
    ensure(pool, hostname, ISSUED).await?;
    let attempts = find(pool, hostname, ISSUED).await?.map(|c| c.attempts).unwrap_or(0);
    let minutes = match attempts {
        0 => 5,
        1 => 30,
        2 => 120,
        3 => 360,
        _ => 1440,
    };
    let next = (chrono::Utc::now() + chrono::Duration::minutes(minutes))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    sqlx::query(
        "UPDATE certificates SET status = 'failed', attempts = attempts + 1, next_try_at = ?, \
         last_error = ?, updated_at = ? WHERE hostname = ? AND source = 'issued'",
    )
    .bind(next)
    .bind(error.chars().take(1000).collect::<String>())
    .bind(now_iso())
    .bind(hostname)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

/// Order this name again now, whatever the wait was.
pub async fn retry_now(pool: &Db, hostname: &str) -> Result<()> {
    ensure(pool, hostname, ISSUED).await?;
    sqlx::query(
        "UPDATE certificates SET status = 'pending', next_try_at = NULL, updated_at = ? \
         WHERE hostname = ? AND source = 'issued'",
    )
    .bind(now_iso())
    .bind(hostname)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn mark_warned(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("UPDATE certificates SET warned_at = ? WHERE id = ?")
        .bind(now_iso())
        .bind(id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn remove(pool: &Db, hostname: &str, source: &str) -> Result<()> {
    sqlx::query("DELETE FROM certificates WHERE hostname = ? AND source = ?")
        .bind(hostname)
        .bind(source)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready<'a>(hostname: &'a str, not_after: &'a str) -> Ready<'a> {
        Ready {
            hostname,
            source: ISSUED,
            chain_pem: "chain",
            key_sealed: "sealed",
            names: hostname,
            issuer: "Let's Encrypt",
            not_before: "2026-01-01T00:00:00Z",
            not_after,
        }
    }

    #[tokio::test]
    async fn a_failed_renewal_keeps_the_certificate_and_waits_longer_each_time() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let later = pro_core::days_from_now(20);
        save(&pool, ready("a.example.com", &later)).await.unwrap();

        let mut last = String::new();
        for n in 1..=6 {
            failed(&pool, "a.example.com", "no DNS").await.unwrap();
            let c = find(&pool, "a.example.com", ISSUED).await.unwrap().unwrap();
            assert_eq!((c.status.as_str(), c.attempts), ("failed", n));
            assert!(c.is_valid(), "still served while it is valid");
            let next = c.next_try_at.unwrap();
            assert!(next >= last, "the wait never shrinks");
            last = next;
        }
        save(&pool, ready("a.example.com", &later)).await.unwrap();
        let c = find(&pool, "a.example.com", ISSUED).await.unwrap().unwrap();
        assert_eq!((c.status.as_str(), c.attempts, c.last_error), ("active", 0, None));
        assert_eq!(all(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn install_now_skips_the_wait() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        failed(&pool, "b.example.com", "no DNS").await.unwrap();
        retry_now(&pool, "b.example.com").await.unwrap();
        let c = find(&pool, "b.example.com", ISSUED).await.unwrap().unwrap();
        assert!(c.next_try_at.is_none() && c.status == "pending" && !c.is_held());
        // Also for a name nothing was ever ordered for.
        retry_now(&pool, "new.example.com").await.unwrap();
        assert!(find(&pool, "new.example.com", ISSUED).await.unwrap().is_some());
    }
}
