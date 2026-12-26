//! The plans, once they are edited on the Plans screen, in every version
//! somebody may be on.
//!
//! Nothing is ever deleted: a price at a payment provider points at a version
//! for as long as somebody pays it.
use pro_core::{now_iso, DbErrorExt, Plan, Result};
use std::collections::HashSet;

use crate::Db;

/// What is sold today and what is not any more. `None` while the plans still
/// come from the config file.
pub async fn load(pool: &Db) -> Result<Option<(Vec<Plan>, Vec<Plan>)>> {
    let rows: Vec<(String, i64, i64)> = sqlx::query_as("SELECT body, version, is_current FROM plans ORDER BY slug, version").fetch_all(pool).await.db_err()?;
    if rows.is_empty() {
        return Ok(None);
    }
    let (mut now, mut old) = (Vec::new(), Vec::new());
    for (body, version, current) in rows {
        match serde_json::from_str::<Plan>(&body) {
            Ok(mut plan) => {
                plan.version = version;
                if current != 0 { now.push(plan) } else { old.push(plan) }
            }
            Err(e) => tracing::error!("a stored plan could not be read and is left out: {e}"),
        }
    }
    now.sort_by_key(|p| (p.sort_order, p.price_cents));
    Ok(Some((now, old)))
}

/// Move the plans of the config file in, before the first change to one.
pub async fn begin(pool: &Db, plans: &[Plan]) -> Result<()> {
    let there: HashSet<String> = sqlx::query_scalar::<_, String>("SELECT DISTINCT slug FROM plans").fetch_all(pool).await.db_err()?.into_iter().collect();
    if there.is_empty() {
        for p in plans {
            put(pool, p, "").await?;
        }
    }
    Ok(())
}

/// Write one version down and make it the one that is sold.
pub async fn put(pool: &Db, plan: &Plan, by: &str) -> Result<()> {
    let mut tx = pool.begin().await.db_err()?;
    sqlx::query("UPDATE plans SET is_current = 0 WHERE slug = ?").bind(&plan.slug).execute(&mut *tx).await.db_err()?;
    sqlx::query(&format!(
        "INSERT INTO plans (slug, version, is_current, body, created_at, created_by) VALUES (?, ?, 1, ?, ?, ?) {}",
        crate::dialect::upsert(&["slug", "version"], &["is_current", "body"])
    ))
    .bind(&plan.slug)
    .bind(plan.version)
    .bind(serde_json::to_string(plan)?)
    .bind(now_iso())
    .bind(by)
    .execute(&mut *tx)
    .await
    .db_err()?;
    tx.commit().await.db_err()
}

/// Change an earlier version in place, for those who are on it.
pub async fn rewrite(pool: &Db, plan: &Plan) -> Result<()> {
    sqlx::query("UPDATE plans SET body = ? WHERE slug = ? AND version = ?")
        .bind(serde_json::to_string(plan)?)
        .bind(&plan.slug)
        .bind(plan.version)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

/// Stop selling a plan. Those on it keep it.
pub async fn retire(pool: &Db, slug: &str) -> Result<()> {
    sqlx::query("UPDATE plans SET is_current = 0 WHERE slug = ?").bind(slug).execute(pool).await.db_err()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_edited_plan_leaves_its_earlier_version_behind() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        assert!(load(&pool).await.unwrap().is_none());
        let plans = pro_core::plans::default_plans();
        begin(&pool, &plans).await.unwrap();
        begin(&pool, &plans[..1]).await.unwrap();
        let next = Plan { version: 2, price_cents: 1_200, ..plans[0].clone() };
        put(&pool, &next, "staff:1").await.unwrap();
        retire(&pool, "business").await.unwrap();
        let (now, old) = load(&pool).await.unwrap().unwrap();
        assert_eq!(now.len(), 5);
        assert_eq!(now.iter().find(|p| p.slug == "starter").map(|p| (p.version, p.price_cents)), Some((2, 1_200)));
        assert_eq!(old.iter().map(|p| (p.slug.as_str(), p.version, p.price_cents)).collect::<Vec<_>>(), [("business", 1, 4_900), ("starter", 1, 900)]);
    }
}
