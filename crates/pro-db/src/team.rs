//! The people a customer lets into their account, or into one site of it.
use pro_core::{ids, looks_like_email, now_iso, DbErrorExt, ProError, Result, TeamRole};
use sqlx::Row;

use crate::Db;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Member {
    pub id: String,
    pub account_id: String,
    /// `None` is the whole account.
    pub tenant_id: Option<String>,
    pub email: String,
    #[serde(skip)]
    pub member_id: Option<String>,
    pub role: TeamRole,
    pub created_at: String,
    pub accepted_at: Option<String>,
}

fn map(r: &sqlx::any::AnyRow) -> Member {
    Member {
        id: r.get("id"),
        account_id: r.get("account_id"),
        tenant_id: r.get("tenant_id"),
        email: r.get("email"),
        member_id: r.get("member_id"),
        // One that cannot be read may do the least.
        role: TeamRole::parse(&r.get::<String, _>("role")).unwrap_or(TeamRole::Viewer),
        created_at: r.get("created_at"),
        accepted_at: r.get("accepted_at"),
    }
}

const COLS: &str = "id, account_id, tenant_id, email, member_id, role, created_at, accepted_at";
/// Enough for an agency, and an end to it.
const MOST: usize = 100;

/// Ask somebody. The invitation itself is a token about the row's id.
pub async fn invite(pool: &Db, account_id: &str, tenant_id: Option<&str>, email: &str, role: TeamRole, by: &str) -> Result<Member> {
    let email = email.trim().to_lowercase();
    if !looks_like_email(&email) || email.len() > 255 {
        return Err(ProError::BadRequest("That does not look like an email address.".into()));
    }
    if tenant_id.is_some() && !matches!(role, TeamRole::Developer | TeamRole::Viewer) {
        return Err(ProError::BadRequest("Billing and owner are about the whole account. Choose every site.".into()));
    }
    let there = of_account(pool, account_id).await?;
    if there.iter().any(|m| m.email == email && (m.tenant_id.is_none() || m.tenant_id.as_deref() == tenant_id)) {
        return Err(ProError::Conflict(format!("{email} has been invited already.")));
    }
    if there.len() >= MOST {
        return Err(ProError::BadRequest(format!("A team has at most {MOST} people.")));
    }
    let id = ids::object_id();
    sqlx::query("INSERT INTO team (id, account_id, tenant_id, email, role, invited_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(account_id)
        .bind(tenant_id)
        .bind(&email)
        .bind(role.as_str())
        .bind(by)
        .bind(now_iso())
        .execute(pool)
        .await
        .db_err()?;
    get(pool, &id).await
}

pub async fn get(pool: &Db, id: &str) -> Result<Member> {
    let row = sqlx::query(&format!("SELECT {COLS} FROM team WHERE id = ?")).bind(id).fetch_optional(pool).await.db_err()?;
    row.as_ref().map(map).ok_or_else(|| ProError::NotFound("That invitation is no longer there.".into()))
}

pub async fn of_account(pool: &Db, account_id: &str) -> Result<Vec<Member>> {
    let rows = sqlx::query(&format!("SELECT {COLS} FROM team WHERE account_id = ? ORDER BY created_at, id")).bind(account_id).fetch_all(pool).await.db_err()?;
    Ok(rows.iter().map(map).collect())
}

/// Where somebody was let in, and said yes.
pub async fn of_member(pool: &Db, member_id: &str) -> Result<Vec<Member>> {
    let rows = sqlx::query(&format!(
        "SELECT {COLS} FROM team WHERE member_id = ? AND EXISTS (SELECT 1 FROM accounts a WHERE a.id = team.account_id AND a.status = 'active') ORDER BY created_at, id"
    ))
    .bind(member_id)
    .fetch_all(pool)
    .await
    .db_err()?;
    Ok(rows.iter().map(map).collect())
}

pub async fn accept(pool: &Db, id: &str, member_id: &str) -> Result<()> {
    sqlx::query("UPDATE team SET member_id = ?, accepted_at = ? WHERE id = ? AND member_id IS NULL")
        .bind(member_id)
        .bind(now_iso())
        .bind(id)
        .execute(pool)
        .await
        .db_err()?;
    Ok(())
}

pub async fn set_role(pool: &Db, id: &str, role: TeamRole) -> Result<()> {
    sqlx::query("UPDATE team SET role = ? WHERE id = ?").bind(role.as_str()).bind(id).execute(pool).await.db_err()?;
    Ok(())
}

pub async fn remove(pool: &Db, id: &str) -> Result<()> {
    crate::tokens::withdraw(pool, crate::tokens::TEAM_INVITE, "team", id).await?;
    sqlx::query("DELETE FROM team WHERE id = ?").bind(id).execute(pool).await.db_err()?;
    Ok(())
}

/// A site that changed hands takes nobody along.
pub async fn forget_site(pool: &Db, tenant_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM team WHERE tenant_id = ?").bind(tenant_id).execute(pool).await.db_err()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn somebody_is_invited_once_and_belongs_when_they_say_yes() {
        let db = crate::open_in_memory().await.unwrap();
        let a = crate::accounts::create(&db, "ada@example.com", "Ada", "h").await.unwrap();
        let b = crate::accounts::create(&db, "ben@example.com", "Ben", "h").await.unwrap();
        let m = invite(&db, &a.id, Some("site1"), "BEN@example.com", TeamRole::Developer, "").await.unwrap();
        assert_eq!(m.email, "ben@example.com");
        assert_eq!(invite(&db, &a.id, Some("site1"), "ben@example.com", TeamRole::Viewer, "").await.unwrap_err().status(), 409);
        invite(&db, &a.id, Some("site2"), "ben@example.com", TeamRole::Viewer, "").await.unwrap();
        assert!(invite(&db, &a.id, Some("site3"), "ben@example.com", TeamRole::Billing, "").await.is_err());

        assert!(of_member(&db, &b.id).await.unwrap().is_empty(), "an invitation opens nothing");
        accept(&db, &m.id, &b.id).await.unwrap();
        assert_eq!(of_member(&db, &b.id).await.unwrap().len(), 1);
        crate::accounts::set_status(&db, &a.id, "blocked").await.unwrap();
        assert!(of_member(&db, &b.id).await.unwrap().is_empty(), "nor does an account that is closed");
        crate::accounts::set_status(&db, &a.id, "active").await.unwrap();
        forget_site(&db, "site1").await.unwrap();
        assert!(of_member(&db, &b.id).await.unwrap().is_empty());
    }
}
