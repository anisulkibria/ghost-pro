//! Codes that take something off the price.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result};
use std::collections::{BTreeMap, HashMap};

use crate::Db;

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Coupon {
    pub id: String,
    pub code: String,
    pub percent: Option<i64>,
    pub amount: Option<i64>,
    pub currency: String,
    pub lasts: String,
    pub months: Option<i64>,
    pub max_uses: Option<i64>,
    pub ends_at: Option<String>,
    pub plans: Option<String>,
    pub provider_ids: String,
    pub is_on: i64,
    pub note: String,
    pub created_at: String,
}

const COLS: &str = "id, code, percent, amount, currency, lasts, months, max_uses, ends_at, plans, provider_ids, is_on, note, created_at";

impl Coupon {
    /// “20% off for 3 months”.
    pub fn text(&self) -> String {
        let off = match (self.percent, self.amount) {
            (Some(p), _) => format!("{p}% off"),
            (_, Some(a)) => format!("{} off", pro_core::plans::price_display(a, &self.currency)),
            _ => "Nothing off".into(),
        };
        match (self.lasts.as_str(), self.months) {
            ("forever", _) => format!("{off} for as long as the subscription runs"),
            ("months", Some(1)) => format!("{off} for a month"),
            ("months", Some(n)) => format!("{off} for {n} months"),
            _ => format!("{off} the first payment"),
        }
    }

    pub fn plan_slugs(&self) -> Vec<String> {
        self.plans.as_deref().and_then(|p| serde_json::from_str(p).ok()).unwrap_or_default()
    }

    /// What it is called at a provider, once it was made there.
    pub fn id_at(&self, provider: &str) -> Option<String> {
        serde_json::from_str::<BTreeMap<String, String>>(&self.provider_ids).ok()?.remove(provider)
    }

    /// Why it cannot be used for this plan now, in words for the customer.
    pub fn refusal(&self, plan: &str, used: i64) -> Option<&'static str> {
        let plans = self.plan_slugs();
        if self.is_on == 0 || pro_core::has_passed(self.ends_at.as_deref()) {
            Some("That coupon is no longer valid.")
        } else if self.max_uses.is_some_and(|m| used >= m) {
            Some("That coupon has been used up.")
        } else if !plans.is_empty() && !plans.iter().any(|p| p == plan) {
            Some("That coupon is for another plan.")
        } else {
            None
        }
    }
}

/// Codes are typed by people, so case and spaces do not count.
pub fn tidy(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase()
}

pub async fn add(pool: &Db, c: &Coupon) -> Result<String> {
    let id = ids::object_id();
    sqlx::query(&format!("INSERT INTO coupons ({COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)"))
        .bind(&id).bind(tidy(&c.code)).bind(c.percent).bind(c.amount).bind(&c.currency).bind(&c.lasts).bind(c.months).bind(c.max_uses)
        .bind(&c.ends_at).bind(&c.plans).bind(&c.provider_ids).bind(&c.note).bind(now_iso())
        .execute(pool)
        .await
        .map_err(|e| match e.as_database_error() {
            Some(d) if d.is_unique_violation() => ProError::Conflict("There is already a coupon with that code.".into()),
            _ => ProError::Db(e.to_string()),
        })?;
    Ok(id)
}

pub async fn list(pool: &Db) -> Result<Vec<Coupon>> {
    sqlx::query_as(&format!("SELECT {COLS} FROM coupons ORDER BY created_at DESC, id DESC")).fetch_all(pool).await.db_err()
}

pub async fn get(pool: &Db, id: &str) -> Result<Coupon> {
    sqlx::query_as(&format!("SELECT {COLS} FROM coupons WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await
        .db_err()?
        .ok_or_else(|| ProError::NotFound("No such coupon.".into()))
}

pub async fn find(pool: &Db, code: &str) -> Result<Option<Coupon>> {
    sqlx::query_as(&format!("SELECT {COLS} FROM coupons WHERE code = ?")).bind(tidy(code)).fetch_optional(pool).await.db_err()
}

pub async fn set_on(pool: &Db, id: &str, on: bool) -> Result<()> {
    sqlx::query("UPDATE coupons SET is_on = ? WHERE id = ?").bind(i64::from(on)).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// Remember what it is called at a provider.
pub async fn set_id_at(pool: &Db, c: &Coupon, provider: &str, id: &str) -> Result<()> {
    let mut all: BTreeMap<String, String> = serde_json::from_str(&c.provider_ids).unwrap_or_default();
    all.insert(provider.into(), id.into());
    sqlx::query("UPDATE coupons SET provider_ids = ? WHERE id = ?").bind(serde_json::to_string(&all)?).bind(&c.id).execute(pool).await.db_err()?;
    Ok(())
}

/// How often each code was used: the subscriptions that came of it.
pub async fn uses(pool: &Db) -> Result<HashMap<String, i64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT coupon, COUNT(*) FROM subscriptions WHERE coupon IS NOT NULL GROUP BY coupon").fetch_all(pool).await.db_err()?;
    Ok(rows.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_coupon_is_found_as_typed_and_refused_when_it_should_be() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let c = Coupon { code: "spring 20".into(), percent: Some(20), currency: "USD".into(), lasts: "months".into(), months: Some(3), provider_ids: "{}".into(), max_uses: Some(2), plans: Some(r#"["creator"]"#.into()), ..Default::default() };
        let id = add(&pool, &c).await.unwrap();
        assert!(matches!(add(&pool, &c).await, Err(ProError::Conflict(_))));
        let c = find(&pool, " Spring20").await.unwrap().unwrap();
        assert_eq!(c.text(), "20% off for 3 months");
        assert!(c.refusal("creator", 1).is_none());
        assert!(c.refusal("creator", 2).is_some() && c.refusal("starter", 0).is_some());
        set_id_at(&pool, &c, "polar", "d1").await.unwrap();
        set_on(&pool, &id, false).await.unwrap();
        let c = get(&pool, &id).await.unwrap();
        assert_eq!(c.id_at("polar").as_deref(), Some("d1"));
        assert!(c.refusal("creator", 0).is_some());
    }
}
