//! What each site's storage is made of, and what the site last said about
//! itself. One row per site, the latest only: `usage_samples` has the history.
use pro_core::{now_iso, DbErrorExt, Result};
use serde_json::Value;
use sqlx::any::AnyRow;
use sqlx::Row;
use std::collections::HashMap;

use crate::Db;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct File {
    pub path: String,
    pub bytes: i64,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Parts {
    pub images: i64,
    pub media: i64,
    pub files: i64,
    pub themes: i64,
    pub database: i64,
    pub backups: i64,
    pub other: i64,
    pub largest: Vec<File>,
    pub measured_at: String,
}

impl Parts {
    pub fn total(&self) -> i64 {
        self.images + self.media + self.files + self.themes + self.database + self.backups + self.other
    }
}

const COLS: &str = "tenant_id, images, media, files, themes, database_bytes, backups, other, largest, measured_at";

fn map(r: &AnyRow) -> Parts {
    Parts {
        images: r.get("images"),
        media: r.get("media"),
        files: r.get("files"),
        themes: r.get("themes"),
        database: r.get("database_bytes"),
        backups: r.get("backups"),
        other: r.get("other"),
        largest: serde_json::from_str(&r.get::<String, _>("largest")).unwrap_or_default(),
        measured_at: r.get("measured_at"),
    }
}

pub async fn save(pool: &Db, tenant_id: &str, p: &Parts) -> Result<()> {
    let set = ["images", "media", "files", "themes", "database_bytes", "backups", "other", "largest", "measured_at"];
    // A path can be long and the column is not; the last ones are the least.
    let mut largest = p.largest.clone();
    let mut text = serde_json::to_string(&largest).unwrap_or_default();
    while text.chars().count() > 7_000 {
        largest.pop();
        text = serde_json::to_string(&largest).unwrap_or_default();
    }
    sqlx::query(&format!(
        "INSERT INTO site_storage ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) {}",
        crate::dialect::upsert(&["tenant_id"], &set)
    ))
    .bind(tenant_id)
    .bind(p.images)
    .bind(p.media)
    .bind(p.files)
    .bind(p.themes)
    .bind(p.database)
    .bind(p.backups)
    .bind(p.other)
    .bind(text)
    .bind(now_iso())
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn get(pool: &Db, tenant_id: &str) -> Result<Option<Parts>> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM site_storage WHERE tenant_id = ?"))
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.as_ref().map(map))
}

/// Keep what a site said about itself: version, theme, counts, apps.
pub async fn save_report(pool: &Db, tenant_id: &str, report: &Value) -> Result<()> {
    sqlx::query(&format!(
        "INSERT INTO site_reports (tenant_id, report, reported_at) VALUES (?, ?, ?) {}",
        crate::dialect::upsert(&["tenant_id"], &["report", "reported_at"])
    ))
    .bind(tenant_id)
    .bind(report.to_string())
    .bind(now_iso())
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn report(pool: &Db, tenant_id: &str) -> Result<Option<(Value, String)>> {
    let row = sqlx::query("SELECT report, reported_at FROM site_reports WHERE tenant_id = ?")
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.map(|r| (serde_json::from_str(&r.get::<String, _>("report")).unwrap_or(Value::Null), r.get("reported_at"))))
}

/// Every site's last report, by site.
pub async fn reports(pool: &Db) -> Result<HashMap<String, Value>> {
    let rows = sqlx::query("SELECT tenant_id, report FROM site_reports").fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(|r| (r.get("tenant_id"), serde_json::from_str(&r.get::<String, _>("report")).unwrap_or(Value::Null))).collect())
}
