//! What was added to single sites on top of their plan.
//!
//! Apart from `subscriptions` on purpose: an extra that is not paid for ends
//! by itself, and must never count as what pays for the site.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result, Subscription};
use sqlx::any::AnyRow;
use sqlx::Row;
use std::collections::BTreeMap;

use crate::Db;

#[derive(Debug, Clone, Default)]
pub struct SiteExtra {
    pub id: String,
    pub tenant_id: String,
    pub account_id: String,
    pub slug: String,
    pub name: String,
    pub kind: String,
    pub adds: i64,
    pub provider: String,
    pub provider_subscription_id: Option<String>,
    pub provider_customer_id: Option<String>,
    pub status: String,
    pub amount: i64,
    pub currency: String,
    pub billing_interval: String,
    pub current_period_end: Option<String>,
    pub cancel_at_period_end: bool,
    pub past_due_since: Option<String>,
    pub created_at: String,
}

const COLS: &str = "id, tenant_id, account_id, slug, name, kind, adds, provider, provider_subscription_id, provider_customer_id, \
                    status, amount, currency, billing_interval, current_period_end, cancel_at_period_end, past_due_since, created_at";

fn map(r: &AnyRow) -> SiteExtra {
    SiteExtra {
        id: r.get("id"),
        tenant_id: r.get("tenant_id"),
        account_id: r.get("account_id"),
        slug: r.get("slug"),
        name: r.get("name"),
        kind: r.get("kind"),
        adds: r.get("adds"),
        provider: r.get("provider"),
        provider_subscription_id: r.get("provider_subscription_id"),
        provider_customer_id: r.get("provider_customer_id"),
        status: r.get("status"),
        amount: r.get("amount"),
        currency: r.get("currency"),
        billing_interval: r.get("billing_interval"),
        current_period_end: r.get("current_period_end"),
        cancel_at_period_end: r.get::<i64, _>("cancel_at_period_end") != 0,
        past_due_since: r.get("past_due_since"),
        created_at: r.get("created_at"),
    }
}

impl SiteExtra {
    pub fn is_on(&self) -> bool {
        matches!(self.status.as_str(), "trialing" | "active" | "past_due")
    }

    pub fn is_given(&self) -> bool {
        self.provider == "manual"
    }

    pub fn per_month(&self) -> i64 {
        if self.is_given() || !matches!(self.status.as_str(), "active" | "past_due") {
            return 0;
        }
        pro_core::plans::per_month(self.amount, &self.billing_interval)
    }

    /// As the payment providers want it, to cancel it or open its page.
    pub fn as_subscription(&self) -> Subscription {
        Subscription {
            id: self.id.clone(),
            account_id: self.account_id.clone(),
            tenant_id: Some(self.tenant_id.clone()),
            plan_slug: format!("{}{}", pro_core::extras::PREFIX, self.slug),
            provider: self.provider.clone(),
            provider_subscription_id: self.provider_subscription_id.clone(),
            provider_customer_id: self.provider_customer_id.clone(),
            provider_version: None,
            status: self.status.clone(),
            current_period_start: None,
            current_period_end: self.current_period_end.clone(),
            trial_ends_at: None,
            cancel_at_period_end: self.cancel_at_period_end,
            canceled_at: None,
            past_due_since: self.past_due_since.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.created_at.clone(),
            amount: Some(self.amount),
            currency: Some(self.currency.clone()),
            billing_interval: Some(self.billing_interval.clone()),
            coupon: None,
        }
    }
}

/// Write one down, or bring the row with its id up to date.
pub async fn save(pool: &Db, e: &SiteExtra) -> Result<SiteExtra> {
    let before = if e.id.is_empty() { None } else { Some(get(pool, &e.id).await?) };
    let now = now_iso();
    let id = if e.id.is_empty() { ids::object_id() } else { e.id.clone() };
    if before.is_some() {
        sqlx::query(
            "UPDATE site_extras SET slug = ?, name = ?, kind = ?, adds = ?, provider_customer_id = ?, status = ?, amount = ?, currency = ?, \
             billing_interval = ?, current_period_end = ?, cancel_at_period_end = ?, past_due_since = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&e.slug).bind(&e.name).bind(&e.kind).bind(e.adds).bind(&e.provider_customer_id).bind(&e.status).bind(e.amount)
        .bind(&e.currency).bind(&e.billing_interval).bind(&e.current_period_end).bind(i64::from(e.cancel_at_period_end))
        .bind(&e.past_due_since).bind(&now).bind(&id)
        .execute(pool)
        .await
        .db_err()?;
    } else {
        sqlx::query(&format!("INSERT INTO site_extras ({COLS}, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"))
            .bind(&id).bind(&e.tenant_id).bind(&e.account_id).bind(&e.slug).bind(&e.name).bind(&e.kind).bind(e.adds).bind(&e.provider)
            .bind(&e.provider_subscription_id).bind(&e.provider_customer_id).bind(&e.status).bind(e.amount).bind(&e.currency)
            .bind(&e.billing_interval).bind(&e.current_period_end).bind(i64::from(e.cancel_at_period_end)).bind(&e.past_due_since)
            .bind(&now).bind(&now)
            .execute(pool)
            .await
            .db_err()?;
    }
    let after = get(pool, &id).await?;
    crate::revenue::extra_changed(pool, before.as_ref(), &after).await?;
    Ok(after)
}

pub async fn get(pool: &Db, id: &str) -> Result<SiteExtra> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM site_extras WHERE id = ?")).bind(id).fetch_optional(pool).await.db_err()?;
    row.as_ref().map(map).ok_or_else(|| ProError::NotFound("No such extra.".into()))
}

pub async fn find_by_provider_id(pool: &Db, provider: &str, id: &str) -> Result<Option<SiteExtra>> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM site_extras WHERE provider = ? AND provider_subscription_id = ?"))
        .bind(provider)
        .bind(id)
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.as_ref().map(map))
}

async fn read(pool: &Db, filter: &str, id: &str) -> Result<Vec<SiteExtra>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM site_extras WHERE {filter} ORDER BY created_at")).bind(id).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn for_tenant(pool: &Db, id: &str) -> Result<Vec<SiteExtra>> {
    read(pool, "tenant_id = ?", id).await
}

pub async fn for_account(pool: &Db, id: &str) -> Result<Vec<SiteExtra>> {
    read(pool, "account_id = ?", id).await
}

/// A site goes to another account. What was given to it goes along, with the
/// themes chosen for it; what the old owner paid for ends.
pub async fn change_hands(pool: &Db, tenant_id: &str, account_id: &str) -> Result<()> {
    sqlx::query("UPDATE site_extras SET status = 'canceled', past_due_since = NULL, updated_at = ? WHERE tenant_id = ? AND provider <> 'manual'")
        .bind(now_iso())
        .bind(tenant_id)
        .execute(pool)
        .await
        .db_err()?;
    for sql in ["UPDATE site_extras SET account_id = ? WHERE tenant_id = ? AND provider = 'manual'", "UPDATE theme_rights SET account_id = ? WHERE tenant_id = ?"] {
        sqlx::query(sql).bind(account_id).bind(tenant_id).execute(pool).await.db_err()?;
    }
    Ok(())
}

pub async fn all(pool: &Db) -> Result<Vec<SiteExtra>> {
    read(pool, "status <> ?", "").await
}

/// Not paid for since longer than the grace period.
pub async fn past_due_beyond(pool: &Db, days: i64) -> Result<Vec<SiteExtra>> {
    read(pool, "status = 'past_due' AND past_due_since <= ?", &pro_core::days_from_now(-days)).await
}

/// Add up what a site has now and keep it on the site. `true` when that is
/// something else than before.
pub async fn add_up(pool: &Db, tenant_id: &str) -> Result<bool> {
    let mut sum: BTreeMap<String, i64> = BTreeMap::new();
    for e in for_tenant(pool, tenant_id).await?.iter().filter(|e| e.is_on() && e.adds > 0) {
        *sum.entry(e.kind.clone()).or_insert(0) += e.adds;
    }
    let text = if sum.is_empty() { None } else { Some(serde_json::to_string(&sum)?) };
    if crate::tenants::get(pool, tenant_id).await?.extras == text {
        return Ok(false);
    }
    crate::tenants::set_extras(pool, tenant_id, text.as_deref()).await?;
    Ok(true)
}
