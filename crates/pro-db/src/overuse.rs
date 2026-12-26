//! How far each site is over an allowance, and what its owner was told.
use pro_core::{DbErrorExt, Result};
use std::collections::HashMap;

use crate::Db;

#[derive(Debug, Clone, Default, PartialEq, sqlx::FromRow)]
pub struct Overuse {
    pub tenant_id: String,
    pub what: String,
    pub period: String,
    pub used: i64,
    pub allowed: i64,
    pub level: i64,
    pub over_since: Option<String>,
}

const COLS: &str = "tenant_id, what, period, used, allowed, level, over_since";

pub async fn all(pool: &Db) -> Result<HashMap<(String, String), Overuse>> {
    let rows: Vec<Overuse> = sqlx::query_as(&format!("SELECT {COLS} FROM overuse")).fetch_all(pool).await.db_err()?;
    Ok(rows.into_iter().map(|o| ((o.tenant_id.clone(), o.what.clone()), o)).collect())
}

pub async fn for_tenant(pool: &Db, tenant_id: &str) -> Result<Vec<Overuse>> {
    sqlx::query_as(&format!("SELECT {COLS} FROM overuse WHERE tenant_id = ? ORDER BY what")).bind(tenant_id).fetch_all(pool).await.db_err()
}

pub async fn save(pool: &Db, o: &Overuse) -> Result<()> {
    sqlx::query(&format!(
        "INSERT INTO overuse ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?) {}",
        crate::dialect::upsert(&["tenant_id", "what"], &["period", "used", "allowed", "level", "over_since"])
    ))
    .bind(&o.tenant_id)
    .bind(&o.what)
    .bind(&o.period)
    .bind(o.used)
    .bind(o.allowed)
    .bind(o.level)
    .bind(&o.over_since)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}
