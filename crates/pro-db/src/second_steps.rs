//! What somebody signs in with besides a password: an authenticator app, its
//! recovery codes, and passkeys. For customers and staff alike.
use pro_core::{ids, now_iso, DbErrorExt, ProError, Result};
use sqlx::Row;

use crate::sessions::Subject;
use crate::Db;

pub struct App {
    /// Sealed.
    pub secret: String,
    pub confirmed: bool,
    pub last_step: i64,
    pub recovery: Vec<String>,
    pub since: String,
}

/// Begin with a new secret. It counts once a code from it has been typed.
pub async fn begin(pool: &Db, who: Subject, id: &str, sealed: &str) -> Result<()> {
    if app(pool, who, id).await?.is_some_and(|a| a.confirmed) {
        return Err(ProError::Conflict("Two-step sign-in is on already.".into()));
    }
    remove(pool, who, id).await?;
    sqlx::query("INSERT INTO second_steps (subject_type, subject_id, secret, recovery, created_at) VALUES (?, ?, ?, '[]', ?)")
        .bind(who.as_str())
        .bind(id)
        .bind(sealed)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn app(pool: &Db, who: Subject, id: &str) -> Result<Option<App>> {
    let row = sqlx::query("SELECT secret, confirmed_at, last_step, recovery, created_at FROM second_steps WHERE subject_type = ? AND subject_id = ?")
        .bind(who.as_str())
        .bind(id)
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.map(|r| App {
        secret: r.get("secret"),
        confirmed: r.get::<Option<String>, _>("confirmed_at").is_some(),
        last_step: r.get("last_step"),
        recovery: serde_json::from_str(&r.get::<String, _>("recovery")).unwrap_or_default(),
        since: r.get::<Option<String>, _>("confirmed_at").unwrap_or_else(|| r.get("created_at")),
    }))
}

pub async fn confirm(pool: &Db, who: Subject, id: &str, recovery: &[String]) -> Result<()> {
    sqlx::query("UPDATE second_steps SET confirmed_at = COALESCE(confirmed_at, ?), recovery = ? WHERE subject_type = ? AND subject_id = ?")
        .bind(now_iso())
        .bind(serde_json::to_string(recovery)?)
        .bind(who.as_str())
        .bind(id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

/// Note that the code of this half minute was used. `false` when another
/// request was quicker with the same one.
pub async fn spend_step(pool: &Db, who: Subject, id: &str, step: i64) -> Result<bool> {
    let done = sqlx::query("UPDATE second_steps SET last_step = ? WHERE subject_type = ? AND subject_id = ? AND last_step < ?")
        .bind(step)
        .bind(who.as_str())
        .bind(id)
        .bind(step)
        .execute(pool)
        .await
        .db_err()?;
    Ok(done.rows_affected() == 1)
}

/// Use up a recovery code, given its hash. The number that is left.
pub async fn spend_recovery(pool: &Db, who: Subject, id: &str, hash: &str) -> Result<Option<usize>> {
    let Some(app) = app(pool, who, id).await? else { return Ok(None) };
    let left: Vec<&String> = app.recovery.iter().filter(|h| *h != hash).collect();
    if left.len() == app.recovery.len() {
        return Ok(None);
    }
    let done = sqlx::query("UPDATE second_steps SET recovery = ? WHERE subject_type = ? AND subject_id = ? AND recovery = ?")
        .bind(serde_json::to_string(&left)?)
        .bind(who.as_str())
        .bind(id)
        .bind(serde_json::to_string(&app.recovery)?)
        .execute(pool)
        .await
        .db_err()?;
    Ok((done.rows_affected() == 1).then_some(left.len()))
}

pub async fn remove(pool: &Db, who: Subject, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM second_steps WHERE subject_type = ? AND subject_id = ?").bind(who.as_str()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// Everything besides the password, for somebody who lost it all.
pub async fn reset(pool: &Db, who: Subject, id: &str) -> Result<()> {
    remove(pool, who, id).await?;
    sqlx::query("DELETE FROM passkeys WHERE subject_type = ? AND subject_id = ?").bind(who.as_str()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub struct Passkey {
    pub id: String,
    pub subject_type: String,
    pub subject_id: String,
    pub credential_id: String,
    pub public_key: String,
    pub alg: i64,
    pub counter: i64,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

fn key(r: &sqlx::any::AnyRow) -> Passkey {
    Passkey {
        id: r.get("id"),
        subject_type: r.get("subject_type"),
        subject_id: r.get("subject_id"),
        credential_id: r.get("credential_id"),
        public_key: r.get("public_key"),
        alg: r.get("alg"),
        counter: r.get("counter"),
        name: r.get("name"),
        created_at: r.get("created_at"),
        last_used_at: r.get("last_used_at"),
    }
}

const KEY: &str = "id, subject_type, subject_id, credential_id, public_key, alg, counter, name, created_at, last_used_at";

pub async fn passkeys(pool: &Db, who: Subject, id: &str) -> Result<Vec<Passkey>> {
    let rows = sqlx::query(&format!("SELECT {KEY} FROM passkeys WHERE subject_type = ? AND subject_id = ? ORDER BY created_at"))
        .bind(who.as_str())
        .bind(id)
        .fetch_all(pool)
        .await
        .db_err()?;
    Ok(rows.iter().map(key).collect())
}

pub async fn add_passkey(pool: &Db, who: Subject, id: &str, credential: &str, public_key: &str, alg: i64, counter: i64, name: &str) -> Result<()> {
    if passkeys(pool, who, id).await?.len() >= 20 {
        return Err(ProError::BadRequest("That is a lot of passkeys. Remove one first.".into()));
    }
    let made = sqlx::query(
        "INSERT INTO passkeys (id, subject_type, subject_id, credential_id, credential_hash, public_key, alg, counter, name, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(ids::object_id())
    .bind(who.as_str())
    .bind(id)
    .bind(credential)
    .bind(ids::sha256_hex(credential))
    .bind(public_key)
    .bind(alg)
    .bind(counter)
    .bind(name)
    .bind(now_iso())
    .execute(pool)
    .await;
    match made {
        Err(e) if crate::unique::is_unique_violation(&e.to_string(), &["passkeys_credential", "passkeys.credential_hash"]) => {
            Err(ProError::Conflict("That passkey is in use already.".into()))
        }
        other => other.db_err().map(|_| ()),
    }
}

pub async fn find_passkey(pool: &Db, who: Subject, credential: &str) -> Result<Option<Passkey>> {
    let row = sqlx::query(&format!("SELECT {KEY} FROM passkeys WHERE credential_hash = ? AND subject_type = ?"))
        .bind(ids::sha256_hex(credential))
        .bind(who.as_str())
        .fetch_optional(pool)
        .await
        .db_err()?;
    Ok(row.as_ref().map(key))
}

pub async fn used_passkey(pool: &Db, id: &str, counter: i64) -> Result<()> {
    sqlx::query("UPDATE passkeys SET counter = ?, last_used_at = ? WHERE id = ?").bind(counter).bind(now_iso()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn remove_passkey(pool: &Db, who: Subject, subject_id: &str, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM passkeys WHERE id = ? AND subject_type = ? AND subject_id = ?")
        .bind(id)
        .bind(who.as_str())
        .bind(subject_id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

/// Who has a second step at all, for the list of staff.
pub async fn who_has(pool: &Db, who: Subject) -> Result<std::collections::HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT subject_id FROM second_steps WHERE subject_type = ? AND confirmed_at IS NOT NULL \
         UNION SELECT subject_id FROM passkeys WHERE subject_type = ?",
    )
    .bind(who.as_str())
    .bind(who.as_str())
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_code_and_a_recovery_code_work_once() {
        let db = crate::open_in_memory().await.unwrap();
        let who = Subject::Staff;
        begin(&db, who, "s1", "sealed").await.unwrap();
        assert!(!app(&db, who, "s1").await.unwrap().unwrap().confirmed);
        assert!(who_has(&db, who).await.unwrap().is_empty(), "not until it is confirmed");
        begin(&db, who, "s1", "another").await.unwrap();
        confirm(&db, who, "s1", &["a".into(), "b".into()]).await.unwrap();
        assert!(begin(&db, who, "s1", "third").await.is_err());
        assert!(app(&db, Subject::Account, "s1").await.unwrap().is_none(), "staff are not customers");

        assert!(spend_step(&db, who, "s1", 10).await.unwrap());
        assert!(!spend_step(&db, who, "s1", 10).await.unwrap());
        assert_eq!(spend_recovery(&db, who, "s1", "a").await.unwrap(), Some(1));
        assert_eq!(spend_recovery(&db, who, "s1", "a").await.unwrap(), None);

        add_passkey(&db, who, "s1", "cred", "key", -7, 0, "Laptop").await.unwrap();
        assert_eq!(add_passkey(&db, who, "s2", "cred", "key", -7, 0, "Laptop").await.unwrap_err().status(), 409);
        assert!(find_passkey(&db, Subject::Account, "cred").await.unwrap().is_none());
        assert_eq!(who_has(&db, who).await.unwrap().len(), 1);
        reset(&db, who, "s1").await.unwrap();
        assert!(who_has(&db, who).await.unwrap().is_empty());
    }
}
