//! Things the owner should know about, from the moment they start until they
//! are over.
use pro_core::{ids, now_iso, DbErrorExt, Result};
use sqlx::any::AnyRow;
use sqlx::Row;

use crate::Db;

#[derive(Debug, Clone)]
pub struct Alert {
    pub id: String,
    pub kind: String,
    pub tenant_id: String,
    pub message: String,
    pub hidden: bool,
    pub emailed_at: Option<String>,
    pub opened_at: String,
    pub closed_at: Option<String>,
}

/// Something that is wrong now.
#[derive(Debug, Clone, PartialEq)]
pub struct Trouble {
    pub kind: &'static str,
    /// Empty when it is about the server.
    pub tenant_id: String,
    pub message: String,
}

const COLS: &str = "id, kind, tenant_id, message, hidden, emailed_at, opened_at, closed_at";

fn map(r: &AnyRow) -> Alert {
    Alert {
        id: r.get("id"),
        kind: r.get("kind"),
        tenant_id: r.get("tenant_id"),
        message: r.get("message"),
        hidden: r.get::<i64, _>("hidden") != 0,
        emailed_at: r.get("emailed_at"),
        opened_at: r.get("opened_at"),
        closed_at: r.get("closed_at"),
    }
}

pub async fn open(pool: &Db) -> Result<Vec<Alert>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM alerts WHERE closed_at IS NULL ORDER BY opened_at DESC"))
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn recent(pool: &Db, limit: i64) -> Result<Vec<Alert>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM alerts ORDER BY opened_at DESC, id DESC LIMIT ?"))
        .bind(limit)
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// Make the open alerts match what is wrong now: new ones opened, known ones
/// updated, the rest closed.
pub async fn settle(pool: &Db, now: &[Trouble]) -> Result<()> {
    let known = open(pool).await?;
    let stamp = now_iso();
    for t in now {
        let message: String = t.message.chars().take(900).collect();
        match known.iter().find(|a| a.kind == t.kind && a.tenant_id == t.tenant_id) {
            Some(a) => {
                sqlx::query("UPDATE alerts SET message = ?, seen_at = ? WHERE id = ?")
                    .bind(message)
                    .bind(&stamp)
                    .bind(&a.id)
                    .execute(pool)
                    .await
                    .db_err()?;
            }
            None => {
                sqlx::query("INSERT INTO alerts (id, kind, tenant_id, message, opened_at, seen_at) VALUES (?, ?, ?, ?, ?, ?)")
                    .bind(ids::object_id())
                    .bind(t.kind)
                    .bind(&t.tenant_id)
                    .bind(message)
                    .bind(&stamp)
                    .bind(&stamp)
                    .execute(pool)
                    .await
                    .db_err()?;
            }
        }
    }
    for a in known.iter().filter(|a| !now.iter().any(|t| t.kind == a.kind && t.tenant_id == a.tenant_id)) {
        sqlx::query("UPDATE alerts SET closed_at = ? WHERE id = ?").bind(&stamp).bind(&a.id).execute(pool).await.db_err()?;
    }
    Ok(())
}

pub async fn mark_emailed(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("UPDATE alerts SET emailed_at = ? WHERE id = ?").bind(now_iso()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// Off the overview until it happens again.
pub async fn hide(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("UPDATE alerts SET hidden = 1 WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn purge(pool: &Db, days: i64) -> Result<()> {
    sqlx::query("DELETE FROM alerts WHERE closed_at IS NOT NULL AND closed_at < ?")
        .bind(pro_core::days_from_now(-days))
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_alert_opens_once_and_closes_by_itself() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let disk = |m: &str| Trouble { kind: "disk", tenant_id: String::new(), message: m.into() };
        settle(&pool, &[disk("85% full")]).await.unwrap();
        settle(&pool, &[disk("86% full")]).await.unwrap();
        let now = open(&pool).await.unwrap();
        assert_eq!((now.len(), now[0].message.as_str()), (1, "86% full"));
        hide(&pool, &now[0].id).await.unwrap();
        settle(&pool, &[]).await.unwrap();
        assert!(open(&pool).await.unwrap().is_empty());
        // Again later: a new one, not hidden.
        settle(&pool, &[disk("90% full")]).await.unwrap();
        assert!(!open(&pool).await.unwrap()[0].hidden);
        assert_eq!(recent(&pool, 10).await.unwrap().len(), 2);
    }
}
