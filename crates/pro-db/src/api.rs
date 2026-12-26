//! Keys for the API, and the addresses told about what happens to a site.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result};
use serde_json::{json, Value};
use sqlx::any::AnyRow;
use sqlx::Row;

use crate::Db;

/// `(name, what it allows)`.
pub const RIGHTS: [(&str, &str); 5] = [
    ("read", "See sites, domains, backups and plans"),
    ("sites", "Create, restart and update sites"),
    ("backups", "Make and download backups"),
    ("domains", "Add, check and remove domains"),
    ("delete", "Delete sites"),
];

#[derive(Debug, Clone)]
pub struct Key {
    pub id: String,
    /// `None` reaches every site of the platform.
    pub account_id: Option<String>,
    pub tenant_id: Option<String>,
    pub made_by: String,
    pub name: String,
    pub rights: Vec<String>,
    pub hint: String,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
}

impl Key {
    pub fn may(&self, right: &str) -> bool {
        // Whoever may change something may see it.
        self.rights.iter().any(|r| r == right) || (right == "read" && !self.rights.is_empty())
    }
}

fn map(r: &AnyRow) -> Key {
    Key {
        id: r.get("id"),
        account_id: r.get("account_id"),
        tenant_id: r.get("tenant_id"),
        made_by: r.get("made_by"),
        name: r.get("name"),
        rights: r.get::<String, _>("rights").split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
        hint: r.get("hint"),
        created_at: r.get("created_at"),
        expires_at: r.get("expires_at"),
        last_used_at: r.get("last_used_at"),
    }
}

const COLS: &str = "id, account_id, tenant_id, made_by, name, rights, hint, created_at, expires_at, last_used_at";

/// Make one, and return what to send with a request. It is shown once.
pub async fn make_key(pool: &Db, account_id: Option<&str>, tenant_id: Option<&str>, made_by: &str, name: &str, rights: &[&str], days: Option<i64>) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ProError::BadRequest("Give the key a name of up to 100 letters.".into()));
    }
    let rights: Vec<&str> = RIGHTS.iter().map(|(r, _)| *r).filter(|r| rights.contains(r)).collect();
    if rights.is_empty() {
        return Err(ProError::BadRequest("Choose what the key may do.".into()));
    }
    if keys(pool, account_id).await?.len() >= 50 {
        return Err(ProError::BadRequest("There are 50 keys already. Remove one first.".into()));
    }
    let token = format!("vp_{}", ids::secret_token());
    sqlx::query(
        "INSERT INTO api_keys (id, account_id, tenant_id, made_by, name, rights, token_hash, hint, created_at, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(ids::object_id())
    .bind(account_id)
    .bind(tenant_id)
    .bind(made_by)
    .bind(name)
    .bind(rights.join(","))
    .bind(ids::sha256_hex(&token))
    .bind(&token[token.len() - 4..])
    .bind(now_iso())
    .bind(days.map(pro_core::days_from_now))
    .execute(pool)
    .await
    .db_err()?;
    Ok(token)
}

/// Those of one account, or with `None` the platform's own.
pub async fn keys(pool: &Db, account_id: Option<&str>) -> Result<Vec<Key>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM api_keys WHERE COALESCE(account_id, '') = ? ORDER BY created_at DESC, id DESC"))
        .bind(account_id.unwrap_or(""))
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn find_key(pool: &Db, token: &str) -> Result<Option<Key>> {
    let now = now_iso();
    let row = sqlx::query(&format!("SELECT {COLS} FROM api_keys WHERE token_hash = ? AND (expires_at IS NULL OR expires_at > ?)"))
        .bind(ids::sha256_hex(token))
        .bind(&now)
        .fetch_optional(pool)
        .await
        .db_err()?;
    let Some(key) = row.as_ref().map(map) else { return Ok(None) };
    // Written down once a minute at most: a script may ask many times a second.
    if key.last_used_at.as_deref().is_none_or(|at| at[..16.min(at.len())] != now[..16]) {
        sqlx::query("UPDATE api_keys SET last_used_at = ? WHERE id = ?").bind(&now).bind(&key.id).execute(pool).await.db_err()?;
    }
    Ok(Some(key))
}

pub async fn remove_key(pool: &Db, account_id: Option<&str>, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM api_keys WHERE id = ? AND COALESCE(account_id, '') = ?").bind(id).bind(account_id.unwrap_or("")).execute(pool).await.db_err()?;
    Ok(())
}

/// Keys somebody made for an account they are no longer in.
pub async fn remove_keys_of(pool: &Db, account_id: Option<&str>, made_by: &str) -> Result<()> {
    sqlx::query("DELETE FROM api_keys WHERE made_by = ? AND COALESCE(account_id, '') = ?").bind(made_by).bind(account_id.unwrap_or("")).execute(pool).await.db_err()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Webhooks
// ---------------------------------------------------------------------------

/// `(name, when)`.
pub const EVENTS: [(&str, &str); 13] = [
    ("site.created", "A site was made"),
    ("site.suspended", "A site was closed to visitors"),
    ("site.opened", "A site was opened again"),
    ("site.down", "A site stopped answering"),
    ("site.up", "A site answers again"),
    ("site.updated", "A site got a new version of Vuuut"),
    ("site.plan_changed", "A site moved to another plan"),
    ("site.deletion_scheduled", "A site will be deleted in 30 days"),
    ("site.deleted", "A site was deleted"),
    ("backup.finished", "A backup was made"),
    ("backup.failed", "A backup could not be made"),
    ("domain.connected", "A domain works"),
    ("domain.removed", "A domain was removed"),
];

/// Which entries of the history are events for the outside.
fn event_of(action: &str) -> Option<&'static str> {
    Some(match action {
        "tenant.created" => "site.created",
        "tenant.suspended" => "site.suspended",
        "tenant.unsuspended" => "site.opened",
        "tenant.plan_changed" => "site.plan_changed",
        "tenant.deletion_scheduled" => "site.deletion_scheduled",
        "tenant.deleted" => "site.deleted",
        "domain.verified" => "domain.connected",
        "domain.removed" => "domain.removed",
        _ => return None,
    })
}

/// The details that may go outside. The history also holds who did it and
/// what staff wrote.
const SAID: [&str; 6] = ["domain", "plan", "reason", "version", "backup", "size"];

#[derive(Debug, Clone)]
pub struct Hook {
    pub id: String,
    pub account_id: Option<String>,
    pub url: String,
    /// Sealed.
    pub secret: String,
    pub events: String,
    pub is_on: bool,
    pub failures: i64,
    pub created_at: String,
}

impl Hook {
    pub fn wants(&self, event: &str) -> bool {
        self.events == "*" || self.events.split(',').any(|e| e == event)
    }
}

fn hook(r: &AnyRow) -> Hook {
    Hook {
        id: r.get("id"),
        account_id: r.get("account_id"),
        url: r.get("url"),
        secret: r.get("secret"),
        events: r.get("events"),
        is_on: r.get::<i64, _>("is_on") != 0,
        failures: r.get("failures"),
        created_at: r.get("created_at"),
    }
}

const HOOK: &str = "id, account_id, url, secret, events, is_on, failures, created_at";

pub async fn add_hook(pool: &Db, id: &str, account_id: Option<&str>, url: &str, secret: &str, events: &str) -> Result<()> {
    if hooks(pool, account_id).await?.len() >= 20 {
        return Err(ProError::BadRequest("There are 20 addresses already. Remove one first.".into()));
    }
    sqlx::query("INSERT INTO hooks (id, account_id, url, secret, events, created_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(id)
        .bind(account_id)
        .bind(url)
        .bind(secret)
        .bind(events)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn hooks(pool: &Db, account_id: Option<&str>) -> Result<Vec<Hook>> {
    let rows = sqlx::query(&format!("SELECT {HOOK} FROM hooks WHERE COALESCE(account_id, '') = ? ORDER BY created_at, id")).bind(account_id.unwrap_or("")).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(hook).collect())
}

pub async fn get_hook(pool: &Db, id: &str) -> Result<Hook> {
    let row = sqlx::query(&format!("SELECT {HOOK} FROM hooks WHERE id = ?")).bind(id).fetch_optional(pool).await.db_err()?;
    row.as_ref().map(hook).ok_or_else(|| ProError::NotFound("No such address.".into()))
}

pub async fn switch_hook(pool: &Db, id: &str, on: bool) -> Result<()> {
    sqlx::query("UPDATE hooks SET is_on = ?, failures = 0 WHERE id = ?").bind(i64::from(on)).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn remove_hook(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM hooks WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct HookMessage {
    pub id: String,
    pub hook_id: String,
    pub event: String,
    pub body: String,
    pub state: String,
    pub attempts: i64,
    pub answer: String,
    pub created_at: String,
}

fn message(r: &AnyRow) -> HookMessage {
    HookMessage {
        id: r.get("id"),
        hook_id: r.get("hook_id"),
        event: r.get("event"),
        body: r.get("body"),
        state: r.get("state"),
        attempts: r.get("attempts"),
        answer: r.get("answer"),
        created_at: r.get("created_at"),
    }
}

const MESSAGE: &str = "id, hook_id, event, body, state, attempts, answer, created_at";

pub async fn hook_messages(pool: &Db, hook_id: &str, limit: i64) -> Result<Vec<HookMessage>> {
    let rows = sqlx::query(&format!("SELECT {MESSAGE} FROM hook_messages WHERE hook_id = ? ORDER BY created_at DESC, id DESC LIMIT ?")).bind(hook_id).bind(limit).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(message).collect())
}

pub async fn hook_message(pool: &Db, id: &str) -> Result<HookMessage> {
    let row = sqlx::query(&format!("SELECT {MESSAGE} FROM hook_messages WHERE id = ?")).bind(id).fetch_optional(pool).await.db_err()?;
    row.as_ref().map(message).ok_or_else(|| ProError::NotFound("No such message.".into()))
}

/// Hooks that fail this often in a row are switched off.
pub const GIVE_UP: i64 = 20;

/// Note how sending one went. `last` when it is not tried again.
pub async fn hook_result(pool: &Db, m: &HookMessage, sent: bool, answer: &str, last: bool) -> Result<()> {
    let state = if sent { "sent" } else if last { "failed" } else { "waiting" };
    sqlx::query("UPDATE hook_messages SET state = ?, attempts = attempts + 1, answer = ?, updated_at = ? WHERE id = ?")
        .bind(state)
        .bind(answer.chars().take(200).collect::<String>())
        .bind(now_iso())
        .bind(&m.id)
        .execute(pool)
        .await
        .db_err()?;
    if sent {
        sqlx::query("UPDATE hooks SET failures = 0 WHERE id = ?").bind(&m.hook_id).execute(pool).await.db_err()?;
    } else if last {
        sqlx::query("UPDATE hooks SET failures = failures + 1 WHERE id = ?").bind(&m.hook_id).execute(pool).await.db_err()?;
        sqlx::query("UPDATE hooks SET is_on = 0 WHERE id = ? AND failures >= ?").bind(&m.hook_id).bind(GIVE_UP).execute(pool).await.db_err()?;
    }
    Ok(())
}

/// Queue one message for one address.
pub async fn queue(pool: &Db, hook: &Hook, event: &str, body: &Value) -> Result<String> {
    let id = ids::object_id();
    let mut body = body.clone();
    body["id"] = json!(id);
    sqlx::query("INSERT INTO hook_messages (id, hook_id, event, body, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(&hook.id)
        .bind(event)
        .bind(serde_json::to_string(&body)?)
        .bind(now_iso())
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    crate::jobs::enqueue(pool, "send_hook", None, json!({"message": id})).await?;
    Ok(id)
}

/// Tell whoever asked for it that something happened to a site. Nobody's
/// action fails because this did.
pub async fn raise(pool: &Db, event: &str, tenant_id: &str, detail: &Value) {
    if let Err(e) = try_raise(pool, event, tenant_id, detail).await {
        tracing::warn!("could not queue the messages about {event}: {e}");
    }
}

async fn try_raise(pool: &Db, event: &str, tenant_id: &str, detail: &Value) -> Result<()> {
    let rows = sqlx::query(&format!(
        "SELECT {HOOK} FROM hooks WHERE is_on = 1 AND (account_id IS NULL OR account_id = (SELECT account_id FROM tenants WHERE id = ?))"
    ))
    .bind(tenant_id)
    .fetch_all(pool)
    .await
    .db_err()?;
    let hooks: Vec<Hook> = rows.iter().map(hook).filter(|h| h.wants(event)).collect();
    if hooks.is_empty() {
        return Ok(());
    }
    let site = crate::tenants::get(pool, tenant_id).await?;
    if site.is_staging() {
        return Ok(());
    }
    let domain = crate::domains::primary_for_tenant(pool, tenant_id).await?.map(|d| d.domain);
    let said: serde_json::Map<String, Value> = SAID.iter().filter_map(|k| Some((k.to_string(), detail.get(k).filter(|v| !v.is_null())?.clone()))).collect();
    let body = json!({
        "event": event,
        "at": now_iso(),
        "site": {"id": site.id, "name": site.name, "address": domain.unwrap_or(site.slug), "status": site.status.as_str(), "plan": site.plan_slug},
        "details": said,
    });
    for h in &hooks {
        queue(pool, h, event, &body).await?;
    }
    Ok(())
}

/// Called for every entry of the history.
pub(crate) async fn heard(pool: &Db, action: &str, tenant_id: Option<&str>, meta: &Value) {
    if let (Some(event), Some(tenant)) = (event_of(action), tenant_id) {
        raise(pool, event, tenant, meta).await;
    }
}

pub async fn purge(pool: &Db) -> Result<()> {
    sqlx::query("DELETE FROM hook_messages WHERE created_at < ?").bind(pro_core::days_from_now(-30)).execute(pool).await.db_err()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_key_reaches_its_account_until_it_ends() {
        let db = crate::open_in_memory().await.unwrap();
        let token = make_key(&db, Some("a"), None, "account:a", "Deploy", &["backups", "nonsense"], None).await.unwrap();
        let key = find_key(&db, &token).await.unwrap().unwrap();
        assert!(key.may("backups") && key.may("read") && !key.may("delete") && token.ends_with(&key.hint));
        assert!(find_key(&db, "vp_other").await.unwrap().is_none());
        let old = make_key(&db, Some("a"), None, "account:a", "Old", &["read"], Some(-1)).await.unwrap();
        assert!(find_key(&db, &old).await.unwrap().is_none());
        assert!(make_key(&db, Some("a"), None, "account:a", "None", &[], None).await.is_err());
        remove_key(&db, None, &key.id).await.unwrap();
        assert!(find_key(&db, &token).await.unwrap().is_some(), "not from another side");
        remove_key(&db, Some("a"), &key.id).await.unwrap();
        assert!(find_key(&db, &token).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_event_goes_to_those_who_asked_and_says_no_more_than_it_should() {
        let db = crate::open_in_memory().await.unwrap();
        let mut ids = Vec::new();
        for who in ["ada", "ben"] {
            let a = crate::accounts::create(&db, &format!("{who}@example.com"), who, "h").await.unwrap();
            let t = crate::tenants::create(&db, &a.id, who, who, "starter", &now_iso(), 21000, 21010).await.unwrap();
            add_hook(&db, who, Some(&a.id), "https://example.com/x", "s", "site.suspended").await.unwrap();
            ids.push(t.id);
        }
        add_hook(&db, "all", None, "https://example.com/all", "s", "*").await.unwrap();
        crate::audit::record(&db, "staff:1", "tenant.suspended", Some(&ids[0]), None, json!({"reason": "Late", "note": "private"})).await;
        crate::audit::record(&db, "staff:1", "tenant.created", Some(&ids[0]), None, json!({})).await;
        assert_eq!(hook_messages(&db, "ben", 9).await.unwrap().len(), 0);
        assert_eq!(hook_messages(&db, "all", 9).await.unwrap().len(), 2);
        let got = hook_messages(&db, "ada", 9).await.unwrap();
        assert_eq!(got.len(), 1);
        assert!(got[0].body.contains("Late") && !got[0].body.contains("private"));

        for _ in 0..GIVE_UP {
            hook_result(&db, &got[0], false, "500", true).await.unwrap();
        }
        assert!(!get_hook(&db, "ada").await.unwrap().is_on, "nobody is there");
        switch_hook(&db, "ada", true).await.unwrap();
        assert!(get_hook(&db, "ada").await.unwrap().is_on);
    }
}
