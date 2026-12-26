//! Which paid themes somebody may install and update, and why.
use pro_core::{ids, now_iso, DbErrorExt, Result};

use crate::Db;

#[derive(Debug, Clone, sqlx::FromRow, Default)]
pub struct ThemeRight {
    pub id: String,
    pub account_id: String,
    pub tenant_id: Option<String>,
    pub theme: String,
    /// plan | bought | given
    pub source: String,
    pub reference: String,
    pub created_at: String,
}

const COLS: &str = "id, account_id, tenant_id, theme, source, reference, created_at";

pub async fn for_account(pool: &Db, account_id: &str) -> Result<Vec<ThemeRight>> {
    sqlx::query_as(&format!("SELECT {COLS} FROM theme_rights WHERE account_id = ? ORDER BY created_at, id")).bind(account_id).fetch_all(pool).await.db_err()
}

/// `false` when they had it already.
pub async fn add(pool: &Db, account_id: &str, tenant_id: Option<&str>, theme: &str, source: &str, reference: &str) -> Result<bool> {
    let there = for_account(pool, account_id).await?;
    if there.iter().any(|r| r.theme == theme && r.source == source && r.tenant_id.as_deref() == tenant_id) {
        return Ok(false);
    }
    sqlx::query(&format!("INSERT INTO theme_rights ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?)"))
        .bind(ids::object_id())
        .bind(account_id)
        .bind(tenant_id)
        .bind(theme)
        .bind(source)
        .bind(reference)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(true)
}

pub async fn remove(pool: &Db, account_id: &str, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM theme_rights WHERE id = ? AND account_id = ?").bind(id).bind(account_id).execute(pool).await.db_err()?;
    Ok(())
}

/// The money for an order went back. How many themes that took away.
pub async fn take_back(pool: &Db, reference: &str) -> Result<u64> {
    if reference.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query("DELETE FROM theme_rights WHERE source = 'bought' AND reference = ?").bind(reference).execute(pool).await.db_err()?.rows_affected())
}
