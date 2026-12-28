//! Sites that stand in folders of somebody's other website.
//!
//! `example.com` is on another server, and passes `/blog` and `/store` on to a
//! site here. The key it proves itself with arrives here already sealed; this
//! module never sees it in the clear.
use pro_core::{now_iso, DbErrorExt, Result};
use serde_json::Value;
use sqlx::any::AnyRow;
use sqlx::Row;

use crate::Db;

#[derive(Clone, Debug, Default)]
pub struct Front {
    pub tenant_id: String,
    pub host: String,
    /// The site has moved there. Until then it is only being set up.
    pub is_live: bool,
    pub secret: String,
    pub key_hash: String,
    pub wanted: Value,
    pub folders: Value,
    pub was_at: Value,
    pub token: Option<String>,
    pub cloudflare: Value,
    pub report: Value,
    pub checked_at: Option<String>,
}

const COLUMNS: [&str; 14] = [
    "tenant_id", "host", "is_live", "secret", "key_hash", "wanted", "folders", "was_at", "token", "cloudflare", "report",
    "checked_at", "created_at", "updated_at",
];

fn map(row: &AnyRow) -> Front {
    let json = |k: &str| serde_json::from_str(&row.get::<String, _>(k)).unwrap_or_default();
    Front {
        tenant_id: row.get("tenant_id"),
        host: row.get("host"),
        is_live: row.get::<i64, _>("is_live") != 0,
        secret: row.get("secret"),
        key_hash: row.get("key_hash"),
        wanted: json("wanted"),
        folders: json("folders"),
        was_at: json("was_at"),
        token: row.get("token"),
        cloudflare: json("cloudflare"),
        report: json("report"),
        checked_at: row.get("checked_at"),
    }
}

pub async fn get(pool: &Db, tenant_id: &str) -> Result<Option<Front>> {
    let row = sqlx::query(&format!("SELECT {} FROM site_fronts WHERE tenant_id = ?", COLUMNS.join(", ")))
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.as_ref().map(map))
}

/// Keep all of it, whether it is new or not.
pub async fn save(pool: &Db, f: &Front) -> Result<()> {
    let now = now_iso();
    // Everything but when it was made.
    let changes: Vec<&str> = COLUMNS.into_iter().filter(|c| !matches!(*c, "tenant_id" | "created_at")).collect();
    sqlx::query(&format!(
        "INSERT INTO site_fronts ({}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) {}",
        COLUMNS.join(", "),
        crate::dialect::upsert(&["tenant_id"], &changes)
    ))
    .bind(&f.tenant_id)
    .bind(&f.host)
    .bind(i64::from(f.is_live))
    .bind(&f.secret)
    .bind(&f.key_hash)
    .bind(f.wanted.to_string())
    .bind(f.folders.to_string())
    .bind(f.was_at.to_string())
    .bind(&f.token)
    .bind(f.cloudflare.to_string())
    .bind(f.report.to_string())
    .bind(&f.checked_at)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn remove(pool: &Db, tenant_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM site_fronts WHERE tenant_id = ?").bind(tenant_id).execute(pool).await.db_err()?;
    Ok(())
}

/// The hostname visitors know a site by: the other website's while it stands
/// in one, and otherwise its primary domain.
pub async fn address_of(pool: &Db, tenant_id: &str) -> Result<Option<String>> {
    let host: Option<String> = sqlx::query_scalar("SELECT host FROM site_fronts WHERE tenant_id = ? AND is_live = 1")
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .db_err()?;
    match host {
        Some(host) => Ok(Some(host)),
        None => Ok(crate::domains::primary_for_tenant(pool, tenant_id).await?.map(|d| d.domain)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_site_goes_by_the_other_websites_name_only_once_it_is_live() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let account = crate::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let t = crate::tenants::create(&pool, &account.id, "alice", "Alice", "starter", "2026-01-01T00:00:00Z", 21000, 21010).await.unwrap();
        crate::domains::add(&pool, &t.id, "alice.sites.example.com", pro_core::DomainKind::Subdomain, true).await.unwrap();
        assert!(get(&pool, &t.id).await.unwrap().is_none());

        let mut f = Front {
            tenant_id: t.id.clone(),
            host: "www.example.org".into(),
            secret: "sealed".into(),
            key_hash: "hash".into(),
            wanted: serde_json::json!({"blog": "blog"}),
            ..Default::default()
        };
        save(&pool, &f).await.unwrap();
        assert_eq!(address_of(&pool, &t.id).await.unwrap().as_deref(), Some("alice.sites.example.com"));

        f.is_live = true;
        f.token = Some("sealed too".into());
        save(&pool, &f).await.unwrap();
        assert_eq!(address_of(&pool, &t.id).await.unwrap().as_deref(), Some("www.example.org"));
        let kept = get(&pool, &t.id).await.unwrap().unwrap();
        assert_eq!((kept.wanted["blog"].as_str(), kept.token.as_deref(), kept.checked_at), (Some("blog"), Some("sealed too"), None));

        remove(&pool, &t.id).await.unwrap();
        assert_eq!(address_of(&pool, &t.id).await.unwrap().as_deref(), Some("alice.sites.example.com"));
    }
}
