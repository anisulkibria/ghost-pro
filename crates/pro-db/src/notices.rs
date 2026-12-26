//! What the platform tells its customers: notices at the top of the
//! dashboard, the public status page, and which emails went out already.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result};
use serde::Serialize;
use sqlx::any::AnyRow;
use sqlx::Row;

use crate::Db;

#[derive(Debug, Clone, Default)]
pub struct Notice {
    pub id: String,
    pub title: String,
    pub body: String,
    /// `info` or `warning`.
    pub kind: String,
    /// A search of the Subscribers screen, or empty for everybody.
    pub audience: String,
    /// Empty, `asked` or `sent`.
    pub email: String,
    pub emailed: i64,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub created_by: String,
    pub created_at: String,
}

fn map(r: &AnyRow) -> Notice {
    Notice {
        id: r.get("id"),
        title: r.get("title"),
        body: r.get("body"),
        kind: r.get("kind"),
        audience: r.get("audience"),
        email: r.get("email"),
        emailed: r.get("emailed"),
        starts_at: r.get("starts_at"),
        ends_at: r.get("ends_at"),
        created_by: r.get("created_by"),
        created_at: r.get("created_at"),
    }
}

const COLS: &str = "id, title, body, kind, audience, email, emailed, starts_at, ends_at, created_by, created_at";

pub async fn add(pool: &Db, n: &Notice) -> Result<String> {
    if n.title.trim().is_empty() || n.title.chars().count() > 200 {
        return Err(ProError::BadRequest("Give the notice a title of up to 200 letters.".into()));
    }
    if n.body.chars().count() > 5_000 {
        return Err(ProError::BadRequest("The text is too long. Up to 5,000 letters fit.".into()));
    }
    let id = ids::object_id();
    sqlx::query(&format!("INSERT INTO notices ({COLS}) VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?)"))
        .bind(&id)
        .bind(n.title.trim())
        .bind(n.body.trim())
        .bind(&n.kind)
        .bind(&n.audience)
        .bind(&n.email)
        .bind(&n.starts_at)
        .bind(&n.ends_at)
        .bind(&n.created_by)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(id)
}

pub async fn get(pool: &Db, id: &str) -> Result<Notice> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM notices WHERE id = ?")).bind(id).fetch_optional(pool).await.db_err()?;
    row.as_ref().map(map).ok_or_else(|| ProError::NotFound("No such notice.".into()))
}

pub async fn all(pool: &Db) -> Result<Vec<Notice>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM notices ORDER BY starts_at DESC, id DESC LIMIT 200")).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// The ones up now that this customer has not put away.
pub async fn showing(pool: &Db, account_id: &str) -> Result<Vec<Notice>> {
    let now = now_iso();
    let rows = sqlx::query(&format!(
        "SELECT {COLS} FROM notices WHERE starts_at <= ? AND (ends_at IS NULL OR ends_at > ?) \
         AND (audience = '' OR EXISTS (SELECT 1 FROM notice_people p WHERE p.notice_id = notices.id AND p.account_id = ?)) \
         AND NOT EXISTS (SELECT 1 FROM notice_reads r WHERE r.notice_id = notices.id AND r.account_id = ?) ORDER BY starts_at DESC"
    ))
    .bind(&now)
    .bind(&now)
    .bind(account_id)
    .bind(account_id)
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// Who it is for, when it is not for everybody: the ones who were in the list
/// when it was written.
pub async fn set_people(pool: &Db, id: &str, accounts: &[&str]) -> Result<()> {
    let mut tx = pool.begin().await.db_err()?;
    for a in accounts {
        sqlx::query("INSERT INTO notice_people (notice_id, account_id) VALUES (?, ?)").bind(id).bind(a).execute(&mut *tx).await.db_err()?;
    }
    tx.commit().await.db_err()
}

pub async fn people(pool: &Db, id: &str) -> Result<Vec<String>> {
    sqlx::query_scalar("SELECT account_id FROM notice_people WHERE notice_id = ?").bind(id).fetch_all(pool).await.db_err()
}

pub async fn put_away(pool: &Db, id: &str, account_id: &str) -> Result<()> {
    let sql = format!("INSERT INTO notice_reads (notice_id, account_id) VALUES (?, ?) {}", crate::dialect::upsert(&["notice_id", "account_id"], &["account_id"]));
    sqlx::query(&sql).bind(id).bind(account_id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn end(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("UPDATE notices SET ends_at = ? WHERE id = ?").bind(now_iso()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn remove(pool: &Db, id: &str) -> Result<()> {
    for sql in ["DELETE FROM notice_people WHERE notice_id = ?", "DELETE FROM notice_reads WHERE notice_id = ?", "DELETE FROM notices WHERE id = ?"] {
        sqlx::query(sql).bind(id).execute(pool).await.db_err()?;
    }
    Ok(())
}

/// Those that started, and whose email is still to go out.
pub async fn to_email(pool: &Db) -> Result<Vec<Notice>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM notices WHERE email = 'asked' AND starts_at <= ?")).bind(now_iso()).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn emailed(pool: &Db, id: &str, count: i64, done: bool) -> Result<()> {
    sqlx::query("UPDATE notices SET emailed = ?, email = ? WHERE id = ?").bind(count).bind(if done { "sent" } else { "asked" }).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The status page
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct Incident {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub state: String,
    pub impact: String,
    pub parts: Vec<String>,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub updated_at: String,
    pub updates: Vec<Update>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Update {
    pub state: String,
    pub body: String,
    pub created_at: String,
}

impl Incident {
    pub fn is_open(&self) -> bool {
        self.state != "solved"
    }
    /// Planned work that has not begun.
    pub fn is_ahead(&self) -> bool {
        self.kind == "planned" && self.state == "planned" && self.starts_at > now_iso()
    }
}

const INCIDENT: &str = "id, title, kind, state, impact, parts, starts_at, ends_at, updated_at";

async fn with_updates(pool: &Db, rows: Vec<AnyRow>) -> Result<Vec<Incident>> {
    let mut out = Vec::new();
    for r in &rows {
        let id: String = r.get("id");
        let updates = sqlx::query("SELECT state, body, created_at FROM incident_updates WHERE incident_id = ? ORDER BY created_at DESC, id DESC").bind(&id).fetch_all(pool).await.db_err()?;
        out.push(Incident {
            title: r.get("title"),
            kind: r.get("kind"),
            state: r.get("state"),
            impact: r.get("impact"),
            parts: serde_json::from_str(&r.get::<String, _>("parts")).unwrap_or_default(),
            starts_at: r.get("starts_at"),
            ends_at: r.get("ends_at"),
            updated_at: r.get("updated_at"),
            updates: updates.iter().map(|u| Update { state: u.get("state"), body: u.get("body"), created_at: u.get("created_at") }).collect(),
            id,
        });
    }
    Ok(out)
}

pub async fn begin_incident(pool: &Db, i: &Incident, body: &str) -> Result<String> {
    if i.title.trim().is_empty() || i.title.chars().count() > 200 {
        return Err(ProError::BadRequest("Give it a title of up to 200 letters.".into()));
    }
    let id = ids::object_id();
    sqlx::query("INSERT INTO incidents (id, title, kind, state, impact, parts, starts_at, ends_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(i.title.trim())
        .bind(&i.kind)
        .bind(&i.state)
        .bind(&i.impact)
        .bind(serde_json::to_string(&i.parts)?)
        .bind(&i.starts_at)
        .bind(&i.ends_at)
        .bind(now_iso())
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    say(pool, &id, &i.state, body).await?;
    Ok(id)
}

/// The next message about it. “solved” ends it.
pub async fn say(pool: &Db, id: &str, state: &str, body: &str) -> Result<()> {
    if body.trim().is_empty() || body.chars().count() > 5_000 {
        return Err(ProError::BadRequest("Write what is going on, in up to 5,000 letters.".into()));
    }
    sqlx::query("INSERT INTO incident_updates (id, incident_id, state, body, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(ids::object_id())
        .bind(id)
        .bind(state)
        .bind(body.trim())
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    let sql = if state == "solved" { "UPDATE incidents SET state = ?, updated_at = ?, ends_at = ? WHERE id = ?" } else { "UPDATE incidents SET state = ?, updated_at = ? WHERE id = ?" };
    let mut q = sqlx::query(sql).bind(state).bind(now_iso());
    if state == "solved" {
        q = q.bind(now_iso());
    }
    q.bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn incident(pool: &Db, id: &str) -> Result<Incident> {
    let rows = sqlx::query(&format!("SELECT {INCIDENT} FROM incidents WHERE id = ?")).bind(id).fetch_all(pool).await.db_err()?;
    with_updates(pool, rows).await?.pop().ok_or_else(|| ProError::NotFound("No such entry.".into()))
}

pub async fn incidents(pool: &Db, days: i64) -> Result<Vec<Incident>> {
    let rows = sqlx::query(&format!("SELECT {INCIDENT} FROM incidents WHERE state <> 'solved' OR starts_at > ? ORDER BY starts_at DESC, id DESC"))
        .bind(pro_core::days_from_now(-days))
        .fetch_all(pool)
        .await
        .db_err()?;
    with_updates(pool, rows).await
}

pub async fn remove_incident(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM incidents WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Emails that go once
// ---------------------------------------------------------------------------

/// Whether this is the first time, and note it. Asked before sending: an email
/// that is lost is better than one that comes every hour.
pub async fn first_time(pool: &Db, subject_id: &str, what: &str) -> Result<bool> {
    let made = sqlx::query("INSERT INTO told (subject_id, what, created_at) VALUES (?, ?, ?)").bind(subject_id).bind(what).bind(now_iso()).execute(pool).await;
    match made {
        Ok(_) => Ok(true),
        Err(e) if crate::unique::is_unique_violation(&e.to_string(), &["PRIMARY", "told.subject_id"]) => Ok(false),
        Err(e) => Err(ProError::Db(e.to_string())),
    }
}

pub async fn was_told(pool: &Db, subject_id: &str, what: &str) -> Result<bool> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM told WHERE subject_id = ? AND what = ?").bind(subject_id).bind(what).fetch_one(pool).await.db_err()?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_notice_is_seen_until_it_is_put_away() {
        let db = crate::open_in_memory().await.unwrap();
        let new = Notice { title: "Hello".into(), kind: "info".into(), email: "asked".into(), starts_at: now_iso(), ..Default::default() };
        let id = add(&db, &new).await.unwrap();
        add(&db, &Notice { title: "Later".into(), starts_at: pro_core::days_from_now(1), ..new.clone() }).await.unwrap();
        assert_eq!(showing(&db, "a").await.unwrap().len(), 1);
        assert_eq!(to_email(&db).await.unwrap().len(), 1);
        let some = add(&db, &Notice { title: "Some".into(), audience: "show=late".into(), ..new.clone() }).await.unwrap();
        set_people(&db, &some, &["c"]).await.unwrap();
        assert_eq!((showing(&db, "a").await.unwrap().len(), showing(&db, "c").await.unwrap().len()), (1, 2));
        remove(&db, &some).await.unwrap();
        put_away(&db, &id, "a").await.unwrap();
        put_away(&db, &id, "a").await.unwrap();
        assert!(showing(&db, "a").await.unwrap().is_empty());
        assert_eq!(showing(&db, "b").await.unwrap().len(), 1);
        assert!(first_time(&db, "a", "welcome").await.unwrap() && !first_time(&db, "a", "welcome").await.unwrap());
    }

    #[tokio::test]
    async fn an_incident_ends_when_it_is_solved() {
        let db = crate::open_in_memory().await.unwrap();
        let i = Incident { title: "Slow".into(), kind: "problem".into(), state: "looking".into(), parts: vec!["sites".into()], starts_at: now_iso(), ..Default::default() };
        let id = begin_incident(&db, &i, "We are looking.").await.unwrap();
        assert!(incident(&db, &id).await.unwrap().is_open());
        say(&db, &id, "solved", "Fixed.").await.unwrap();
        let now = incident(&db, &id).await.unwrap();
        assert!(!now.is_open() && now.ends_at.is_some() && now.updates.len() == 2 && now.parts == ["sites"]);
        remove_incident(&db, &id).await.unwrap();
        assert!(incidents(&db, 90).await.unwrap().is_empty());
    }
}
