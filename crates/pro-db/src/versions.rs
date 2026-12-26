//! Builds that are kept, and their way to the sites.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result};
use std::collections::HashMap;

use crate::Db;

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Version {
    pub id: String,
    pub kind: String,
    pub number: String,
    pub commit_id: String,
    pub notes: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub is_current: i64,
    pub created_at: String,
}

impl Version {
    /// “7.0.0 (3a5a53e)”.
    pub fn label(&self) -> String {
        match self.commit_id.get(..7) {
            Some(short) => format!("{} ({short})", self.number),
            None => self.number.clone(),
        }
    }
}

const COLS: &str = "id, kind, number, commit_id, notes, size_bytes, sha256, is_current, created_at";
pub const CMS: &str = "cms";
pub const PLATFORM: &str = "platform";

pub async fn add(pool: &Db, v: &Version) -> Result<()> {
    sqlx::query("INSERT INTO versions (id, kind, number, commit_id, notes, size_bytes, sha256, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(&v.id)
        .bind(&v.kind)
        .bind(&v.number)
        .bind(v.commit_id.chars().take(64).collect::<String>())
        .bind(v.notes.chars().take(7_500).collect::<String>())
        .bind(v.size_bytes)
        .bind(&v.sha256)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

/// Newest first.
pub async fn list(pool: &Db, kind: &str) -> Result<Vec<Version>> {
    sqlx::query_as(&format!("SELECT {COLS} FROM versions WHERE kind = ? ORDER BY created_at DESC, id DESC"))
        .bind(kind)
        .fetch_all(pool)
        .await
        .db_err()
}

pub async fn get(pool: &Db, id: &str) -> Result<Version> {
    sqlx::query_as(&format!("SELECT {COLS} FROM versions WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await
        .db_err()?
        .ok_or_else(|| ProError::NotFound("No such version.".into()))
}

pub async fn by_sum(pool: &Db, kind: &str, sha256: &str) -> Result<Option<Version>> {
    sqlx::query_as(&format!("SELECT {COLS} FROM versions WHERE kind = ? AND sha256 = ?"))
        .bind(kind)
        .bind(sha256)
        .fetch_optional(pool)
        .await
        .db_err()
}

pub async fn remove(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM versions WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// The one new sites start with, or the platform runs.
pub async fn current(pool: &Db, kind: &str) -> Result<Option<Version>> {
    sqlx::query_as(&format!("SELECT {COLS} FROM versions WHERE kind = ? AND is_current = 1"))
        .bind(kind)
        .fetch_optional(pool)
        .await
        .db_err()
}

pub async fn set_current(pool: &Db, kind: &str, id: &str) -> Result<()> {
    sqlx::query("UPDATE versions SET is_current = CASE WHEN id = ? THEN 1 ELSE 0 END WHERE kind = ?")
        .bind(id)
        .bind(kind)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn set_site(pool: &Db, tenant_id: &str, version: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE tenants SET version_id = ? WHERE id = ?").bind(version).bind(tenant_id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn set_hour(pool: &Db, tenant_id: &str, hour: Option<i64>) -> Result<()> {
    sqlx::query("UPDATE tenants SET update_hour = ? WHERE id = ?").bind(hour).bind(tenant_id).execute(pool).await.db_err()?;
    Ok(())
}

/// How many sites run each version. The key is empty for the build the
/// config names.
pub async fn in_use(pool: &Db) -> Result<HashMap<String, i64>> {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT COALESCE(version_id, ''), COUNT(*) FROM tenants WHERE status <> 'deleted' GROUP BY COALESCE(version_id, '')")
            .fetch_all(pool)
            .await
            .db_err()?;
    Ok(rows.into_iter().collect())
}

// ---------------------------------------------------------------------------
// Rollouts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Rollout {
    pub id: String,
    pub version_id: String,
    pub state: String,
    pub stage: String,
    pub resume_at: Option<String>,
    pub urgent: i64,
    pub problem: String,
    pub created_by: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RolloutSite {
    pub tenant_id: String,
    pub stage: String,
    pub state: String,
    pub from_version: Option<String>,
    pub backup_id: Option<String>,
    pub detail: String,
    pub finished_at: Option<String>,
}

const ROLLOUT: &str = "id, version_id, state, stage, resume_at, urgent, problem, created_by, created_at, finished_at";

/// `sites` is `(tenant, stage)`, in the order they go.
pub async fn begin(pool: &Db, version_id: &str, by: &str, urgent: bool, sites: &[(String, &str)]) -> Result<String> {
    let id = ids::object_id();
    let mut tx = pool.begin().await.db_err()?;
    sqlx::query("INSERT INTO rollouts (id, version_id, urgent, created_by, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(version_id)
        .bind(i64::from(urgent))
        .bind(by)
        .bind(now_iso())
        .execute(&mut *tx)
        .await
        .db_err()?;
    for (tenant, stage) in sites {
        sqlx::query("INSERT INTO rollout_sites (rollout_id, tenant_id, stage) VALUES (?, ?, ?)")
            .bind(&id)
            .bind(tenant)
            .bind(*stage)
            .execute(&mut *tx)
            .await
            .db_err()?;
    }
    tx.commit().await.db_err()?;
    Ok(id)
}

/// The one that is not over.
pub async fn active(pool: &Db) -> Result<Option<Rollout>> {
    sqlx::query_as(&format!("SELECT {ROLLOUT} FROM rollouts WHERE state IN ('running', 'paused') ORDER BY created_at DESC LIMIT 1"))
        .fetch_optional(pool)
        .await
        .db_err()
}

pub async fn last(pool: &Db) -> Result<Option<Rollout>> {
    sqlx::query_as(&format!("SELECT {ROLLOUT} FROM rollouts ORDER BY created_at DESC, id DESC LIMIT 1"))
        .fetch_optional(pool)
        .await
        .db_err()
}

pub async fn sites(pool: &Db, rollout: &str) -> Result<Vec<RolloutSite>> {
    sqlx::query_as(
        "SELECT tenant_id, stage, state, from_version, backup_id, detail, finished_at FROM rollout_sites WHERE rollout_id = ? \
         ORDER BY CASE stage WHEN 'own' THEN 0 WHEN 'few' THEN 1 ELSE 2 END, tenant_id",
    )
    .bind(rollout)
    .fetch_all(pool)
    .await
    .db_err()
}

pub async fn set_state(pool: &Db, id: &str, state: &str, problem: &str) -> Result<()> {
    let over = matches!(state, "done" | "cancelled").then(now_iso);
    sqlx::query("UPDATE rollouts SET state = ?, problem = ?, finished_at = ? WHERE id = ?")
        .bind(state)
        .bind(problem.chars().take(900).collect::<String>())
        .bind(over)
        .bind(id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn set_stage(pool: &Db, id: &str, stage: &str, resume_at: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE rollouts SET stage = ?, resume_at = ? WHERE id = ?").bind(stage).bind(resume_at).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn set_urgent(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("UPDATE rollouts SET urgent = 1, resume_at = NULL WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// Note how far one site is. `from` and `backup` are kept once they are known.
pub async fn site_state(pool: &Db, rollout: &str, tenant: &str, state: &str, detail: &str, from: Option<&str>, backup: Option<&str>) -> Result<()> {
    let over = matches!(state, "done" | "failed" | "skipped").then(now_iso);
    sqlx::query(
        "UPDATE rollout_sites SET state = ?, detail = ?, from_version = COALESCE(?, from_version), backup_id = COALESCE(?, backup_id), \
         finished_at = ? WHERE rollout_id = ? AND tenant_id = ?",
    )
    .bind(state)
    .bind(detail.chars().take(900).collect::<String>())
    .bind(from)
    .bind(backup)
    .bind(over)
    .bind(rollout)
    .bind(tenant)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Signals
// ---------------------------------------------------------------------------

/// Tell the platform's other programs that something changed.
pub async fn raise(pool: &Db, name: &str) -> Result<()> {
    sqlx::query(&format!(
        "INSERT INTO signals (name, n) VALUES (?, 1) {}",
        crate::dialect::add_up(&["name"], &["n"], &[], &[])
    ))
    .bind(name)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn signals(pool: &Db) -> Result<HashMap<String, i64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT name, n FROM signals").fetch_all(pool).await.db_err()?;
    Ok(rows.into_iter().collect())
}
