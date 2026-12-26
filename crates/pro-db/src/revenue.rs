//! What comes in every month, and every time that changed.
//!
//! Written down where subscriptions are, from what each was worth before and
//! after, so it does not matter which message or which button changed it.
//! Trials, sites given away and the owner's own are worth nothing here.
use pro_core::{ids, now_iso, DbErrorExt, Result, Subscription};

use crate::extras::SiteExtra;
use crate::Db;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Change {
    pub at: String,
    pub account_id: String,
    pub tenant_id: Option<String>,
    pub source_id: String,
    pub what: String,
    pub plan_slug: String,
    pub plan_before: String,
    pub amount_before: i64,
    pub amount_after: i64,
    pub currency: String,
}

struct Side<'a> {
    worth: i64,
    plan: &'a str,
}

async fn note(pool: &Db, id: &str, account: &str, tenant: Option<&str>, currency: Option<&str>, before: Side<'_>, after: Side<'_>) -> Result<()> {
    if before.worth == after.worth {
        return Ok(());
    }
    let what = match (before.worth, after.worth) {
        (0, _) => {
            let was: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM revenue_changes WHERE source_id = ?").bind(id).fetch_one(pool).await.db_err()?;
            if was > 0 { "back" } else { "new" }
        }
        (_, 0) => "lost",
        (b, a) if a > b => "up",
        _ => "down",
    };
    sqlx::query(
        "INSERT INTO revenue_changes (id, at, account_id, tenant_id, source_id, what, plan_slug, plan_before, amount_before, amount_after, currency) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(ids::object_id())
    .bind(now_iso())
    .bind(account)
    .bind(tenant)
    .bind(id)
    .bind(what)
    .bind(after.plan)
    .bind(before.plan)
    .bind(before.worth)
    .bind(after.worth)
    .bind(currency.unwrap_or("USD").to_uppercase())
    .execute(pool)
    .await
    .db_err()?;
    Ok(())
}

pub async fn subscription_changed(pool: &Db, before: Option<&Subscription>, after: &Subscription) -> Result<()> {
    note(
        pool, &after.id, &after.account_id, after.tenant_id.as_deref(), after.currency.as_deref(),
        Side { worth: before.map_or(0, Subscription::per_month), plan: before.map_or("", |b| &b.plan_slug) },
        Side { worth: after.per_month(), plan: &after.plan_slug },
    )
    .await
}

pub async fn extra_changed(pool: &Db, before: Option<&SiteExtra>, after: &SiteExtra) -> Result<()> {
    let slug = format!("{}{}", pro_core::extras::PREFIX, after.slug);
    note(
        pool, &after.id, &after.account_id, Some(&after.tenant_id), Some(&after.currency),
        Side { worth: before.map_or(0, SiteExtra::per_month), plan: if before.is_some() { &slug } else { "" } },
        Side { worth: after.per_month(), plan: &slug },
    )
    .await
}

/// Newest first.
pub async fn since(pool: &Db, from: &str) -> Result<Vec<Change>> {
    sqlx::query_as(
        "SELECT at, account_id, tenant_id, source_id, what, plan_slug, plan_before, amount_before, amount_after, currency \
         FROM revenue_changes WHERE at >= ? ORDER BY at DESC, id DESC",
    )
    .bind(from)
    .fetch_all(pool)
    .await
    .db_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscriptions::{upsert, Upsert};

    #[tokio::test]
    async fn every_change_in_what_somebody_pays_is_kept_and_a_trial_is_not_one() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let a = crate::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let step = async |status, plan, amount, every| {
            upsert(&pool, Upsert {
                account_id: &a.id, provider: "polar", provider_subscription_id: Some("s1"), status: Some(status), plan_slug: Some(plan),
                amount: Some(amount), currency: Some("usd"), billing_interval: Some(every), ..Default::default()
            }).await.unwrap();
        };
        step("trialing", "starter", 900, "month").await;
        step("active", "starter", 900, "month").await;
        step("active", "starter", 900, "month").await;
        step("past_due", "starter", 900, "month").await;
        step("active", "creator", 1500, "month").await;
        step("active", "creator-yearly", 13200, "year").await;
        step("canceled", "creator-yearly", 13200, "year").await;
        step("active", "creator-yearly", 13200, "year").await;
        upsert(&pool, Upsert { account_id: &a.id, provider: "manual", status: Some("active"), plan_slug: Some("business"), amount: Some(4900), ..Default::default() }).await.unwrap();
        let mut list = since(&pool, "").await.unwrap();
        list.reverse();
        let mut got: Vec<_> = list.iter().map(|c| (c.what.as_str(), c.amount_before, c.amount_after)).collect();
        // Within one second the order is not kept.
        got.sort();
        assert_eq!(got, [("back", 0, 1100), ("down", 1500, 1100), ("lost", 1100, 0), ("new", 0, 900), ("up", 900, 1500)]);
    }
}
