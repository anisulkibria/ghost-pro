//! Money received and given back, as the payment providers said.
//!
//! A row per payment and a row per refund, keyed by the provider's own id, so
//! a message delivered twice changes nothing. Nothing is worked out from the
//! plan's price: what was charged can differ, by tax, a coupon or a change of
//! plan halfway through a month.
use pro_core::{ids, now_iso, DbErrorExt, Result};
use sqlx::any::AnyRow;
use sqlx::Row;
use std::collections::BTreeMap;

use crate::Db;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Payment {
    pub id: String,
    pub account_id: String,
    pub tenant_id: Option<String>,
    pub provider: String,
    pub provider_payment_id: String,
    pub provider_subscription_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub amount: i64,
    pub tax: i64,
    pub discount: i64,
    pub currency: String,
    pub invoice_number: Option<String>,
    pub invoice_url: Option<String>,
    pub paid_at: String,
    /// Our own, counting up. 0 on ones from before there were any.
    pub number: i64,
    /// Who it was made out to at the time, as JSON.
    pub billed_to: Option<String>,
}

impl Payment {
    pub fn is_refund(&self) -> bool {
        self.kind == "refund"
    }
    pub fn is_paid(&self) -> bool {
        self.status == "paid"
    }
}

/// What a provider's message said.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct New {
    pub provider_payment_id: String,
    pub provider_subscription_id: Option<String>,
    pub refund: bool,
    pub paid: bool,
    pub amount: i64,
    pub tax: i64,
    pub discount: i64,
    pub currency: String,
    pub invoice_number: Option<String>,
    pub invoice_url: Option<String>,
    pub paid_at: String,
}

const COLS: &str = "id, account_id, tenant_id, provider, provider_payment_id, provider_subscription_id, kind, status, \
                    amount, tax, discount, currency, invoice_number, invoice_url, paid_at, number, billed_to";

fn map(r: &AnyRow) -> Payment {
    Payment {
        id: r.get("id"),
        account_id: r.get("account_id"),
        tenant_id: r.get("tenant_id"),
        provider: r.get("provider"),
        provider_payment_id: r.get("provider_payment_id"),
        provider_subscription_id: r.get("provider_subscription_id"),
        kind: r.get("kind"),
        status: r.get("status"),
        amount: r.get("amount"),
        tax: r.get("tax"),
        discount: r.get("discount"),
        currency: r.get("currency"),
        invoice_number: r.get("invoice_number"),
        invoice_url: r.get("invoice_url"),
        paid_at: r.get("paid_at"),
        number: r.get("number"),
        billed_to: r.get("billed_to"),
    }
}

/// Write one down, or correct the one already there: a failed payment that
/// succeeded on the next try, a refund that grew.
pub async fn record(pool: &Db, provider: &str, account_id: &str, tenant_id: Option<&str>, new: &New) -> Result<()> {
    let kind = if new.refund { "refund" } else { "payment" };
    let status = if new.paid { "paid" } else { "failed" };
    let there: Option<(String, String)> =
        sqlx::query_as("SELECT id, status FROM payments WHERE provider = ? AND kind = ? AND provider_payment_id = ?")
            .bind(provider)
            .bind(kind)
            .bind(&new.provider_payment_id)
            .fetch_optional(pool)
            .await
            .db_err()?;
    if let Some((id, was)) = there {
        // Messages can arrive out of order: once paid, a late “failed” about
        // an earlier try does not undo it.
        if was == "paid" && !new.paid {
            return Ok(());
        }
        sqlx::query(
            "UPDATE payments SET status = ?, amount = ?, tax = ?, discount = ?, paid_at = ?, \
             invoice_number = COALESCE(?, invoice_number), invoice_url = COALESCE(?, invoice_url) WHERE id = ?",
        )
        .bind(status)
        .bind(new.amount)
        .bind(new.tax)
        .bind(new.discount)
        .bind(&new.paid_at)
        .bind(&new.invoice_number)
        .bind(&new.invoice_url)
        .bind(id)
        .execute(pool)
        .await
        .db_err()?;
        return Ok(());
    }
    let billed_to: Option<String> = sqlx::query_scalar("SELECT billing_details FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(pool)
        .await
        .db_err()?
        .flatten();
    // The number is taken in the statement itself, so two at once do not
    // read the same last one.
    let done = sqlx::query(&format!(
        "INSERT INTO payments ({COLS}, created_at) \
         SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, COALESCE(MAX(number), 0) + 1, ?, ? FROM payments"
    ))
    .bind(ids::object_id())
    .bind(account_id)
    .bind(tenant_id)
    .bind(provider)
    .bind(&new.provider_payment_id)
    .bind(&new.provider_subscription_id)
    .bind(kind)
    .bind(status)
    .bind(new.amount)
    .bind(new.tax)
    .bind(new.discount)
    .bind(new.currency.to_uppercase())
    .bind(&new.invoice_number)
    .bind(&new.invoice_url)
    .bind(&new.paid_at)
    .bind(billed_to)
    .bind(now_iso())
    .execute(pool)
    .await;
    match done {
        // Two copies of one message at the same moment.
        Err(e) if e.as_database_error().is_some_and(|d| d.is_unique_violation()) => Ok(()),
        other => other.map(|_| ()).db_err(),
    }
}

pub async fn for_account(pool: &Db, account_id: &str) -> Result<Vec<Payment>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM payments WHERE account_id = ? ORDER BY paid_at DESC, id DESC"))
        .bind(account_id)
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn get(pool: &Db, id: &str) -> Result<Payment> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM payments WHERE id = ?"))
        .bind(id)
        .fetch_optional(pool)
        .await
        .db_err()?
        .ok_or_else(|| pro_core::ProError::NotFound("No such payment.".into()))?;
    Ok(map(&row))
}

/// Everybody's, from one moment on.
pub async fn since(pool: &Db, from: &str) -> Result<Vec<Payment>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM payments WHERE paid_at >= ? ORDER BY paid_at DESC, id DESC"))
        .bind(from)
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// Received less given back, per currency, for every account.
pub async fn totals(pool: &Db) -> Result<BTreeMap<String, BTreeMap<String, i64>>> {
    let rows = sqlx::query(
        "SELECT account_id, currency, CAST(SUM(CASE WHEN kind = 'refund' THEN -amount ELSE amount END) AS SIGNED) AS net \
         FROM payments WHERE status = 'paid' GROUP BY account_id, currency",
    )
    .fetch_all(pool)
    .await
    .db_err()?;
    let mut out: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for r in &rows {
        out.entry(r.get("account_id")).or_default().insert(r.get("currency"), r.get("net"));
    }
    Ok(out)
}

/// The same for one account's payments, already read.
pub fn net(payments: &[Payment]) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for p in payments.iter().filter(|p| p.is_paid()) {
        *out.entry(p.currency.clone()).or_insert(0) += if p.is_refund() { -p.amount } else { p.amount };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_message_twice_counts_once_and_refunds_are_taken_off() {
        let pool = crate::pool::open_in_memory().await.unwrap();
        let a = crate::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let mut pay = New { provider_payment_id: "in_1".into(), amount: 1900, currency: "usd".into(), paid_at: now_iso(), ..Default::default() };
        // Failed, then paid; then a late copy of the failure.
        for paid in [false, true, true, false] {
            pay.paid = paid;
            record(&pool, "stripe", &a.id, None, &pay).await.unwrap();
        }
        let refund = New { refund: true, paid: true, amount: 500, ..pay.clone() };
        record(&pool, "stripe", &a.id, None, &refund).await.unwrap();
        record(&pool, "stripe", &a.id, None, &New { amount: 900, ..refund }).await.unwrap();
        let rows = for_account(&pool, &a.id).await.unwrap();
        assert_eq!(rows.len(), 2);
        let mut numbers: Vec<i64> = rows.iter().map(|p| p.number).collect();
        numbers.sort();
        assert_eq!(numbers, [1, 2]);
        assert_eq!(net(&rows)["USD"], 1000);
        assert_eq!(totals(&pool).await.unwrap()[&a.id]["USD"], 1000);
    }
}
