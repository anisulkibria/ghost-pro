//! Requests for help, and the messages in them.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result};
use serde::Serialize;
use sqlx::Row;

use crate::Db;

/// Longer than anybody writes, and short enough for every database.
pub const LONGEST: usize = 10_000;

#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub id: String,
    pub number: i64,
    pub account_id: String,
    pub tenant_id: Option<String>,
    pub opened_by: String,
    pub subject: String,
    /// `open`, `waiting` or `closed`.
    pub state: String,
    pub assigned_to: Option<String>,
    pub facts: serde_json::Value,
    pub unread: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub author: String,
    pub name: String,
    pub body: String,
    pub internal: bool,
    pub created_at: String,
}

fn map(r: &sqlx::any::AnyRow) -> Request {
    Request {
        id: r.get("id"),
        number: r.get("number"),
        account_id: r.get("account_id"),
        tenant_id: r.get("tenant_id"),
        opened_by: r.get("opened_by"),
        subject: r.get("subject"),
        state: r.get("state"),
        assigned_to: r.get("assigned_to"),
        facts: serde_json::from_str(&r.get::<String, _>("facts")).unwrap_or_default(),
        unread: r.get::<i64, _>("unread") != 0,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}

const COLS: &str = "id, number, account_id, tenant_id, opened_by, subject, state, assigned_to, facts, unread, created_at, updated_at";

fn text(body: &str) -> Result<String> {
    let body = body.trim().replace("\r\n", "\n");
    if body.is_empty() {
        return Err(ProError::BadRequest("Write something first.".into()));
    }
    if body.chars().count() > LONGEST {
        return Err(ProError::BadRequest(format!("That is too long. Up to {LONGEST} letters fit.")));
    }
    Ok(body)
}

pub struct New<'a> {
    pub account_id: &'a str,
    pub tenant_id: Option<&'a str>,
    /// The account of whoever writes, who may be in somebody's team.
    pub by: &'a str,
    pub name: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    pub facts: &'a serde_json::Value,
}

pub async fn open(pool: &Db, n: New<'_>) -> Result<Request> {
    let subject = n.subject.trim();
    if subject.is_empty() || subject.chars().count() > 200 {
        return Err(ProError::BadRequest("Say in a few words what it is about.".into()));
    }
    let body = text(n.body)?;
    let mut facts = serde_json::to_string(n.facts)?;
    if facts.chars().count() > 7_500 {
        facts = "{}".into();
    }
    let id = ids::object_id();
    // Two at the same moment want the same number: the second takes the next.
    for tries in 0.. {
        let next: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(number), 1000) + 1 FROM help_requests").fetch_one(pool).await.db_err()?;
        let made = sqlx::query(
            "INSERT INTO help_requests (id, number, account_id, tenant_id, opened_by, subject, state, facts, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?)",
        )
        .bind(&id)
        .bind(next)
        .bind(n.account_id)
        .bind(n.tenant_id)
        .bind(n.by)
        .bind(subject)
        .bind(&facts)
        .bind(now_iso())
        .bind(now_iso())
        .execute(pool)
        .await;
        match made {
            Ok(_) => break,
            Err(e) if tries < 5 && crate::unique::is_unique_violation(&e.to_string(), &["help_requests_number", "help_requests.number"]) => {}
            Err(e) => return Err(ProError::Db(e.to_string())),
        }
    }
    write(pool, &id, &format!("account:{}", n.by), n.name, &body, false).await?;
    get(pool, &id).await
}

async fn write(pool: &Db, id: &str, author: &str, name: &str, body: &str, internal: bool) -> Result<()> {
    sqlx::query("INSERT INTO help_messages (id, request_id, author, name, body, internal, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(ids::object_id())
        .bind(id)
        .bind(author)
        .bind(name)
        .bind(body)
        .bind(i64::from(internal))
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn get(pool: &Db, id: &str) -> Result<Request> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM help_requests WHERE id = ?")).bind(id).fetch_optional(pool).await.db_err()?;
    row.as_ref().map(map).ok_or_else(|| ProError::NotFound("No such request.".into()))
}

pub async fn messages(pool: &Db, id: &str) -> Result<Vec<Message>> {
    let rows = sqlx::query("SELECT author, name, body, internal, created_at FROM help_messages WHERE request_id = ? ORDER BY created_at, id").bind(id).fetch_all(pool).await.db_err()?;
    Ok(rows
        .iter()
        .map(|r| Message { author: r.get("author"), name: r.get("name"), body: r.get("body"), internal: r.get::<i64, _>("internal") != 0, created_at: r.get("created_at") })
        .collect())
}

pub async fn of_account(pool: &Db, account_id: &str) -> Result<Vec<Request>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM help_requests WHERE account_id = ? ORDER BY updated_at DESC, id DESC LIMIT 200")).bind(account_id).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// `state` empty is every one. The ones waiting longest come first while they
/// are ours to answer, and the latest first otherwise.
pub async fn list(pool: &Db, state: &str, search: &str, limit: i64) -> Result<Vec<Request>> {
    let order = if state == "open" { "ASC" } else { "DESC" };
    let like = format!("%{}%", search.trim().trim_start_matches('#'));
    let rows = sqlx::query(&format!(
        "SELECT {COLS} FROM help_requests WHERE (? = '' OR state = ?) AND (? = '%%' OR subject LIKE ? OR number LIKE ? \
         OR account_id IN (SELECT id FROM accounts WHERE email LIKE ? OR name LIKE ?)) ORDER BY updated_at {order}, id {order} LIMIT ?"
    ))
    .bind(state)
    .bind(state)
    .bind(&like)
    .bind(&like)
    .bind(&like)
    .bind(&like)
    .bind(&like)
    .bind(limit)
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn counts(pool: &Db) -> Result<std::collections::HashMap<String, i64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT state, COUNT(*) FROM help_requests GROUP BY state").fetch_all(pool).await.db_err()?;
    Ok(rows.into_iter().collect())
}

pub async fn unread(pool: &Db, account_id: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM help_requests WHERE account_id = ? AND unread = 1").bind(account_id).fetch_one(pool).await.db_err()
}

/// From the customer. A request that was closed is open again.
pub async fn customer_says(pool: &Db, id: &str, by: &str, name: &str, body: &str) -> Result<()> {
    write(pool, id, &format!("account:{by}"), name, &text(body)?, false).await?;
    touch(pool, id, "open", false).await
}

/// From the staff: an answer, or a note for each other.
pub async fn staff_says(pool: &Db, id: &str, staff: &str, name: &str, body: &str, internal: bool) -> Result<()> {
    write(pool, id, &format!("staff:{staff}"), name, &text(body)?, internal).await?;
    if internal {
        return Ok(());
    }
    touch(pool, id, "waiting", true).await?;
    sqlx::query("UPDATE help_requests SET assigned_to = COALESCE(assigned_to, ?) WHERE id = ?").bind(staff).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

async fn touch(pool: &Db, id: &str, state: &str, unread: bool) -> Result<()> {
    sqlx::query("UPDATE help_requests SET state = ?, unread = ?, updated_at = ? WHERE id = ?").bind(state).bind(i64::from(unread)).bind(now_iso()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn set_state(pool: &Db, id: &str, state: &str) -> Result<()> {
    sqlx::query("UPDATE help_requests SET state = ?, updated_at = ? WHERE id = ?").bind(state).bind(now_iso()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn seen(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("UPDATE help_requests SET unread = 0 WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn assign(pool: &Db, id: &str, staff: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE help_requests SET assigned_to = ? WHERE id = ?").bind(staff).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// Close what was answered and not written in for `days`.
pub async fn close_quiet(pool: &Db, days: i64) -> Result<u64> {
    let done = sqlx::query("UPDATE help_requests SET state = 'closed' WHERE state = 'waiting' AND updated_at < ?").bind(pro_core::days_from_now(-days)).execute(pool).await.db_err()?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_request_goes_back_and_forth() {
        let db = crate::open_in_memory().await.unwrap();
        let a = crate::accounts::create(&db, "ada@example.com", "Ada", "h").await.unwrap();
        let new = |subject| New { account_id: &a.id, tenant_id: None, by: &a.id, name: "Ada", subject, body: "It is slow.", facts: &serde_json::Value::Null };
        let r = open(&db, new("Slow")).await.unwrap();
        let second = open(&db, new("Another")).await.unwrap();
        assert_eq!((r.number, second.number, r.state.as_str()), (1001, 1002, "open"));
        assert!(open(&db, new(" ")).await.is_err());

        staff_says(&db, &r.id, "s1", "Grace", "Looks like the theme", true).await.unwrap();
        assert_eq!((get(&db, &r.id).await.unwrap().state.as_str(), unread(&db, &a.id).await.unwrap()), ("open", 0), "a note is not an answer");
        staff_says(&db, &r.id, "s1", "Grace", "Try another theme.", false).await.unwrap();
        let now = get(&db, &r.id).await.unwrap();
        assert_eq!((now.state.as_str(), now.assigned_to.as_deref(), now.unread), ("waiting", Some("s1"), true));
        set_state(&db, &r.id, "closed").await.unwrap();
        customer_says(&db, &r.id, &a.id, "Ada", "Still slow").await.unwrap();
        assert_eq!(get(&db, &r.id).await.unwrap().state, "open");
        assert_eq!(messages(&db, &r.id).await.unwrap().len(), 4);

        assert_eq!(list(&db, "open", "ada@", 50).await.unwrap().len(), 2);
        assert_eq!(list(&db, "", "#1002", 50).await.unwrap().len(), 1);
        assert_eq!(list(&db, "closed", "", 50).await.unwrap().len(), 0);
    }
}
