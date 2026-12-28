//! Small per-site records behind the site's tabs: what the edge does before the
//! site is asked, and how healthy the site was.
use pro_core::{now_iso, DbErrorExt, Result};
use serde_json::Value;
use sqlx::Row;
use std::collections::HashMap;

use crate::Db;

pub async fn rules(pool: &Db, tenant_id: &str) -> Result<Option<Value>> {
    let text: Option<String> =
        sqlx::query_scalar("SELECT rules FROM site_rules WHERE tenant_id = ?").bind(tenant_id).fetch_optional(pool).await.db_err()?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
}

pub async fn save_rules(pool: &Db, tenant_id: &str, rules: &Value) -> Result<()> {
    sqlx::query(&format!(
        "INSERT INTO site_rules (tenant_id, rules, updated_at) VALUES (?, ?, ?) {}",
        crate::dialect::upsert(&["tenant_id"], &["rules", "updated_at"])
    ))
    .bind(tenant_id)
    .bind(rules.to_string())
    .bind(now_iso())
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn save_health(pool: &Db, tenant_id: &str, report: &Value) -> Result<()> {
    sqlx::query(&format!(
        "INSERT INTO site_health (tenant_id, report, checked_at) VALUES (?, ?, ?) {}",
        crate::dialect::upsert(&["tenant_id"], &["report", "checked_at"])
    ))
    .bind(tenant_id)
    .bind(report.to_string())
    .bind(now_iso())
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn health(pool: &Db, tenant_id: &str) -> Result<Option<(Value, String)>> {
    let row = sqlx::query("SELECT report, checked_at FROM site_health WHERE tenant_id = ?")
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.map(|r| (serde_json::from_str(&r.get::<String, _>("report")).unwrap_or(Value::Null), r.get("checked_at"))))
}

/// When each site's health was last looked at.
pub async fn health_checked(pool: &Db) -> Result<HashMap<String, String>> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT tenant_id, checked_at FROM site_health").fetch_all(pool).await.db_err()?;
    Ok(rows.into_iter().collect())
}

/// Whether a site answered just now.
pub async fn count_check(pool: &Db, tenant_id: &str, ok: bool) -> Result<()> {
    let day = now_iso().chars().take(10).collect::<String>();
    sqlx::query(&format!(
        "INSERT INTO site_uptime (tenant_id, day, checks, failed) VALUES (?, ?, 1, ?) {}",
        crate::dialect::add_up(&["tenant_id", "day"], &["checks", "failed"], &[], &[])
    ))
    .bind(tenant_id)
    .bind(day)
    .bind(i64::from(!ok))
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

/// `day -> (checks, failed)` since a day.
pub async fn uptime(pool: &Db, tenant_id: &str, days: i64) -> Result<HashMap<String, (i64, i64)>> {
    let from = pro_core::days_from_now(-days).chars().take(10).collect::<String>();
    let rows: Vec<(String, i64, i64)> = sqlx::query_as("SELECT day, checks, failed FROM site_uptime WHERE tenant_id = ? AND day > ?")
        .bind(tenant_id)
        .bind(from)
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.into_iter().map(|(d, c, f)| (d, (c, f))).collect())
}

/// The site is gone.
pub async fn forget(pool: &Db, tenant_id: &str) -> Result<()> {
    for table in ["site_rules", "site_health", "site_uptime", "site_fronts"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE tenant_id = ?")).bind(tenant_id).execute(pool).await.db_err()?;
    }
    Ok(())
}

pub async fn purge(pool: &Db) -> Result<()> {
    let before = pro_core::days_from_now(-400).chars().take(10).collect::<String>();
    sqlx::query("DELETE FROM site_uptime WHERE day < ?").bind(before).execute(pool).await.db_err()?;
    sqlx::query("DELETE FROM restores WHERE created_at < ?").bind(pro_core::days_from_now(-400)).execute(pool).await.db_err()?;
    Ok(())
}
