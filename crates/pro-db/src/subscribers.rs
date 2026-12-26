//! What staff keep about a subscriber: notes, labels, the emails they were
//! sent, and saved lists. And taking a person out of the database.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result};
use sqlx::Row;

use crate::Db;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Note {
    pub id: String,
    pub staff_id: String,
    pub body: String,
    pub created_at: String,
}

pub async fn add_note(pool: &Db, account_id: &str, staff_id: &str, body: &str) -> Result<()> {
    let body = body.trim();
    if body.is_empty() {
        return Err(ProError::BadRequest("Write the note first.".into()));
    }
    if body.chars().count() > 4_000 {
        return Err(ProError::BadRequest("A note can be 4,000 characters long.".into()));
    }
    sqlx::query("INSERT INTO account_notes (id, account_id, staff_id, body, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(ids::object_id())
        .bind(account_id)
        .bind(staff_id)
        .bind(body)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn notes(pool: &Db, account_id: &str) -> Result<Vec<Note>> {
    let rows = sqlx::query("SELECT id, staff_id, body, created_at FROM account_notes WHERE account_id = ? ORDER BY created_at DESC, id DESC")
        .bind(account_id)
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows
        .iter()
        .map(|r| Note { id: r.get("id"), staff_id: r.get("staff_id"), body: r.get("body"), created_at: r.get("created_at") })
        .collect())
}

pub async fn remove_note(pool: &Db, account_id: &str, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM account_notes WHERE id = ? AND account_id = ?").bind(id).bind(account_id).execute(pool).await.db_err()?;
    Ok(())
}

/// Labels as people type them, tidied: no blanks, no repeats.
pub async fn set_labels(pool: &Db, account_id: &str, labels: &str) -> Result<()> {
    let mut kept: Vec<&str> = Vec::new();
    for l in labels.split(',').map(str::trim).filter(|l| !l.is_empty()) {
        if !kept.iter().any(|k| k.eq_ignore_ascii_case(l)) {
            kept.push(l);
        }
    }
    let text = kept.join(", ");
    if text.chars().count() > 255 {
        return Err(ProError::BadRequest("That is too many labels.".into()));
    }
    sqlx::query("UPDATE accounts SET labels = ? WHERE id = ?").bind(text).bind(account_id).execute(pool).await.db_err()?;
    Ok(())
}

/// Everybody's labels, by account.
pub async fn labels(pool: &Db) -> Result<std::collections::HashMap<String, String>> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT id, labels FROM accounts WHERE labels <> ''").fetch_all(pool).await.db_err()?;
    Ok(rows.into_iter().collect())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SentEmail {
    pub address: String,
    pub subject: String,
    pub problem: String,
    pub created_at: String,
}

/// Remember that a customer was sent something. Nobody's action fails because
/// this did.
pub async fn sent(pool: &Db, address: &str, subject: &str, problem: &str) {
    let done = async {
        let Some(account) = crate::accounts::find_by_email(pool, address).await? else { return Ok(()) };
        let short = |s: &str, n: usize| s.chars().take(n).collect::<String>();
        sqlx::query("INSERT INTO sent_emails (id, account_id, address, subject, problem, created_at) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(ids::object_id())
            .bind(&account.id)
            .bind(short(address, 255))
            .bind(short(subject, 500))
            .bind(short(problem, 500))
            .bind(now_iso())
            .execute(pool)
            .await
            .db_err()?;
        Ok::<_, ProError>(())
    };
    if let Err(e) = done.await {
        tracing::warn!("could not write down an email: {e}");
    }
}

pub async fn emails(pool: &Db, account_id: &str, limit: i64) -> Result<Vec<SentEmail>> {
    let rows = sqlx::query("SELECT address, subject, problem, created_at FROM sent_emails WHERE account_id = ? ORDER BY created_at DESC, id DESC LIMIT ?")
        .bind(account_id)
        .bind(limit)
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows
        .iter()
        .map(|r| SentEmail { address: r.get("address"), subject: r.get("subject"), problem: r.get("problem"), created_at: r.get("created_at") })
        .collect())
}

pub async fn purge_emails(pool: &Db, days: i64) -> Result<()> {
    sqlx::query("DELETE FROM sent_emails WHERE created_at < ?").bind(pro_core::days_from_now(-days)).execute(pool).await.db_err()?;
    Ok(())
}

/// `(id, name, query)`.
pub async fn filters(pool: &Db) -> Result<Vec<(String, String, String)>> {
    sqlx::query_as("SELECT id, name, query FROM saved_filters ORDER BY name").fetch_all(pool).await.db_err()
}

pub async fn save_filter(pool: &Db, name: &str, query: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(ProError::BadRequest("Give the list a name of up to 60 characters.".into()));
    }
    if query.len() > 900 {
        return Err(ProError::BadRequest("That search is too long to save.".into()));
    }
    sqlx::query("INSERT INTO saved_filters (id, name, query, created_at) VALUES (?, ?, ?, ?)")
        .bind(ids::object_id())
        .bind(name)
        .bind(query)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn remove_filter(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM saved_filters WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// Accounts being closed whose last site has gone.
pub async fn ready_to_forget(pool: &Db) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT a.id FROM accounts a WHERE a.status = 'closing' \
         AND NOT EXISTS (SELECT 1 FROM tenants t WHERE t.account_id = a.id AND t.status <> 'deleted')",
    )
    .fetch_all(pool)
    .await
    .db_err()
}

/// Take the person out and keep the bookkeeping.
///
/// Payments have to be kept for the tax office, and they point at the account,
/// so the row stays without a name, an address or a way to sign in.
pub async fn forget(pool: &Db, account_id: &str) -> Result<()> {
    let mut tx = pool.begin().await.db_err()?;
    sqlx::query(
        "UPDATE accounts SET email = ?, name = '', password_hash = '', labels = '', status = 'deleted', \
         email_verified_at = NULL, billing_customer_id = NULL, billing_details = NULL, last_login_at = NULL WHERE id = ?",
    )
    .bind(format!("deleted-{account_id}@invalid"))
    .bind(account_id)
    .execute(&mut *tx)
    .await
    .db_err()?;
    for sql in [
        "DELETE FROM sessions WHERE subject_type = 'account' AND subject_id = ?",
        "DELETE FROM tokens WHERE subject_type = 'account' AND subject_id = ?",
        "DELETE FROM account_notes WHERE account_id = ?",
        "DELETE FROM sent_emails WHERE account_id = ?",
        "DELETE FROM theme_rights WHERE account_id = ?",
        "DELETE FROM second_steps WHERE subject_type = 'account' AND subject_id = ?",
        "DELETE FROM passkeys WHERE subject_type = 'account' AND subject_id = ?",
        "DELETE FROM team WHERE account_id = ?",
        "DELETE FROM team WHERE member_id = ?",
        "DELETE FROM api_keys WHERE account_id = ?",
        "DELETE FROM hooks WHERE account_id = ?",
        // Its messages go along.
        "DELETE FROM help_requests WHERE account_id = ?",
        "DELETE FROM notice_reads WHERE account_id = ?",
        "DELETE FROM notice_people WHERE account_id = ?",
        // The books stay, without a name.
        "UPDATE payments SET billed_to = NULL WHERE account_id = ?",
        // What happened stays; the details can hold names and addresses.
        "UPDATE audit_events SET meta = '{}' WHERE account_id = ?",
        // The provider's messages about them are found by the subscription,
        // and are cleared away after 60 days in any case.
    ] {
        sqlx::query(sql).bind(account_id).execute(&mut *tx).await.db_err()?;
    }
    tx.commit().await.db_err()
}
