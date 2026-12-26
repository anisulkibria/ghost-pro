//! Snapshot archives of a tenant's site.
//!
//! The rows here are an index over files in the backups directory — the file
//! is the backup, and a row without its file (or the reverse) is a bug this
//! module's callers avoid by always going through [`record`] and
//! [`take_pruned`] together, so a file is only ever removed alongside its row.
//!
//! A handful per tenant is kept, pruned oldest-first: unbounded backups fill a
//! disk, and the oldest copy of a site is rarely the one anybody wants.
use pro_core::{ProError, Result};
use crate::Db;

/// One archive, as the platform knows it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Backup {
    pub id: String,
    pub tenant_id: String,
    /// Absolute path of the zip on this machine, or empty once only the copy
    /// away from it is left.
    pub path: String,
    pub size_bytes: i64,
    /// Why it was taken: `manual`, `auto` (nightly) or `pre_delete`.
    pub reason: String,
    pub created_at: String,
    /// Its name in the bucket, once copied there.
    pub remote_key: Option<String>,
    pub remote_at: Option<String>,
    /// Why the last attempt to copy it did not work.
    pub remote_error: Option<String>,
}

impl Backup {
    pub fn is_here(&self) -> bool {
        !self.path.is_empty()
    }
    pub fn is_away(&self) -> bool {
        self.remote_at.is_some()
    }
}

const COLS: &str =
    "id, tenant_id, path, size_bytes, reason, created_at, remote_key, remote_at, remote_error";

/// A human label for a backup's `reason`, for the tables both panels show.
pub fn reason_label(reason: &str) -> &'static str {
    match reason {
        "manual" => "Manual",
        "auto" => "Automatic",
        "pre_delete" => "Before deletion",
        "pre_restore" => "Before a restore",
        "pre_push" => "Before staging went live",
        "pre_update" => "Before an update",
        "export" => "To take away",
        _ => "Backup",
    }
}

/// Record a finished archive.
pub async fn record(
    pool: &Db,
    tenant_id: &str,
    path: &str,
    size_bytes: i64,
    reason: &str,
) -> Result<Backup> {
    let id = pro_core::ids::object_id();
    sqlx::query(
        "INSERT INTO backups (id, tenant_id, path, size_bytes, reason, created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(tenant_id)
    .bind(path)
    .bind(size_bytes)
    .bind(reason)
    .bind(pro_core::now_iso())
    .execute(pool)
    .await
    .map_err(|e| ProError::Db(e.to_string()))?;

    get(pool, &id).await
}

/// A tenant's archives, newest first.
pub async fn list_for_tenant(
    pool: &Db,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<Backup>> {
    // `id` breaks the tie rather than SQLite's `rowid`, which MySQL has no
    // equivalent of. It only has to be *deterministic*: the tiebreak decides
    // the order of two snapshots taken in the same second, and `take_pruned`
    // orders identically, so whichever rows this call shows are exactly the
    // ones pruning keeps.
    sqlx::query_as(&format!(
        "SELECT {COLS} FROM backups WHERE tenant_id = ? ORDER BY created_at DESC, id DESC LIMIT {limit}"
    ))
    .bind(tenant_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ProError::Db(e.to_string()))
}

/// One archive by id — the lookup behind a download or restore.
pub async fn get(pool: &Db, id: &str) -> Result<Backup> {
    sqlx::query_as(&format!("SELECT {COLS} FROM backups WHERE id = ?"))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ProError::Db(e.to_string()))?
    .ok_or_else(|| ProError::NotFound("No such backup.".into()))
}

/// When this tenant was last backed up, if ever — the nightly pass skips
/// sites backed up more recently than its interval.
pub async fn last_backup_at(pool: &Db, tenant_id: &str) -> Result<Option<String>> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT created_at FROM backups WHERE tenant_id = ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ProError::Db(e.to_string()))?;
    Ok(row.map(|(at,)| at))
}

/// When each site was last backed up.
pub async fn last_per_site(pool: &Db) -> Result<std::collections::HashMap<String, String>> {
    let rows: Vec<(String, String)> =
        db(sqlx::query_as("SELECT tenant_id, MAX(created_at) FROM backups GROUP BY tenant_id").fetch_all(pool).await)?;
    Ok(rows.into_iter().collect())
}

/// For each site, when its newest backup was made and when the newest one with
/// a copy away from this server was.
pub async fn newest(pool: &Db) -> Result<std::collections::HashMap<String, (String, Option<String>)>> {
    let rows: Vec<(String, String, Option<String>)> = db(sqlx::query_as(
        "SELECT tenant_id, MAX(created_at), MAX(CASE WHEN remote_at IS NOT NULL THEN created_at END) \
         FROM backups WHERE reason <> 'export' GROUP BY tenant_id",
    )
    .fetch_all(pool)
    .await)?;
    Ok(rows.into_iter().map(|(id, here, away)| (id, (here, away))).collect())
}

/// The ones made by themselves just before something changes. Counted apart
/// from the nightly ones, or three restores in an afternoon would push out a
/// week of backups.
const SAFETY: &str = "('pre_restore', 'pre_push', 'pre_update', 'export')";

/// Drop the rows past `keep`, returning their `(id, path)` so the caller can
/// remove the files. The caller deletes the file *and* the row, or neither —
/// a row for a deleted file is a download that 404s; a file with no row is
/// unreachable and quietly eats disk forever.
pub async fn take_pruned(
    pool: &Db,
    tenant_id: &str,
    keep: i64,
    safety: bool,
) -> Result<Vec<(String, String)>> {
    // Ordered exactly as `list_for_tenant`, so "the rows past `keep`" means
    // the same thing in both — see the note there about the `id` tiebreak.
    // `skip_first` is "every row after the offset", which SQLite spells with a
    // negative limit and MySQL refuses.
    sqlx::query_as(&format!(
        "SELECT id, path FROM backups WHERE tenant_id = ? AND path <> '' AND reason {} {SAFETY} \
         ORDER BY created_at DESC, id DESC {}",
        if safety { "IN" } else { "NOT IN" },
        crate::dialect::skip_first()
    ))
    .bind(tenant_id)
    .bind(keep)
    .fetch_all(pool)
    .await
    .map_err(|e| ProError::Db(e.to_string()))
}

fn db<T>(r: std::result::Result<T, sqlx::Error>) -> Result<T> {
    r.map_err(|e| ProError::Db(e.to_string()))
}

/// The local file is gone and the copy away from here is not.
pub async fn forget_local(pool: &Db, id: &str) -> Result<()> {
    db(sqlx::query("UPDATE backups SET path = '' WHERE id = ?").bind(id).execute(pool).await).map(|_| ())
}

pub async fn copied(pool: &Db, id: &str, key: &str) -> Result<()> {
    db(sqlx::query("UPDATE backups SET remote_key = ?, remote_at = ?, remote_error = NULL WHERE id = ?")
        .bind(key)
        .bind(pro_core::now_iso())
        .bind(id)
        .execute(pool)
        .await)
    .map(|_| ())
}

pub async fn copy_failed(pool: &Db, id: &str, error: &str) -> Result<()> {
    db(sqlx::query("UPDATE backups SET remote_error = ? WHERE id = ?")
        .bind(error.chars().take(1000).collect::<String>())
        .bind(id)
        .execute(pool)
        .await)
    .map(|_| ())
}

/// A copy found in the bucket that this database had not heard of.
pub async fn record_away(pool: &Db, tenant_id: &str, key: &str) -> Result<String> {
    let backup = record(pool, tenant_id, "", 0, "auto").await?;
    copied(pool, &backup.id, key).await?;
    Ok(backup.id)
}

/// The copy away from here was deleted.
pub async fn forget_remote(pool: &Db, id: &str) -> Result<()> {
    db(sqlx::query("UPDATE backups SET remote_key = NULL, remote_at = NULL WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await)
    .map(|_| ())
}

/// Backups taken since `since` with no copy away from here yet.
pub async fn uncopied(pool: &Db, since: &str) -> Result<Vec<Backup>> {
    db(sqlx::query_as(&format!(
        "SELECT {COLS} FROM backups WHERE remote_at IS NULL AND path <> '' AND reason <> 'export' AND created_at >= ? \
         ORDER BY created_at"
    ))
    .bind(since)
    .fetch_all(pool)
    .await)
}

/// Copies older than `before` that may go. The newest copy of a site that
/// still exists stays however old it is: a site nobody backs up any more is
/// the one whose last copy matters.
pub async fn expired_copies(pool: &Db, before: &str) -> Result<Vec<Backup>> {
    let cols = COLS.split(", ").map(|c| format!("b.{c}")).collect::<Vec<_>>().join(", ");
    db(sqlx::query_as(&format!(
        "SELECT {cols} FROM backups b JOIN tenants t ON t.id = b.tenant_id \
         WHERE b.remote_at IS NOT NULL AND b.created_at < ? \
           AND (t.status = 'deleted' OR EXISTS (SELECT 1 FROM backups n \
             WHERE n.tenant_id = b.tenant_id AND n.remote_at IS NOT NULL AND n.created_at > b.created_at))"
    ))
    .bind(before)
    .fetch_all(pool)
    .await)
}

/// How the copies are going, for the owner: how many sites have one from the
/// last two days, out of how many there are, and the last thing that failed.
pub async fn copy_health(pool: &Db) -> Result<(i64, i64, Option<String>)> {
    let sites: i64 =
        db(sqlx::query_scalar("SELECT COUNT(*) FROM tenants WHERE status = 'active' AND staging_of IS NULL").fetch_one(pool).await)?;
    let safe: i64 = db(sqlx::query_scalar(
        "SELECT COUNT(DISTINCT b.tenant_id) FROM backups b JOIN tenants t ON t.id = b.tenant_id \
         WHERE t.status = 'active' AND t.staging_of IS NULL AND b.remote_at IS NOT NULL AND b.created_at >= ?",
    )
    .bind(pro_core::days_from_now(-2))
    .fetch_one(pool)
    .await)?;
    let error: Option<String> = db(sqlx::query_scalar(
        "SELECT remote_error FROM backups WHERE remote_at IS NULL AND remote_error IS NOT NULL \
         AND created_at >= ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(pro_core::days_from_now(-2))
    .fetch_optional(pool)
    .await)?;
    Ok((safe, sites, error))
}

// ---------------------------------------------------------------------------
// The platform's own
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PlatformBackup {
    pub id: String,
    pub path: String,
    pub size_bytes: i64,
    pub created_at: String,
    pub remote_key: Option<String>,
    pub remote_at: Option<String>,
    pub remote_error: Option<String>,
}

const PLATFORM_COLS: &str = "id, path, size_bytes, created_at, remote_key, remote_at, remote_error";

pub async fn record_platform(pool: &Db, path: &str, size_bytes: i64) -> Result<String> {
    let id = pro_core::ids::object_id();
    db(sqlx::query("INSERT INTO platform_backups (id, path, size_bytes, created_at) VALUES (?, ?, ?, ?)")
        .bind(&id)
        .bind(path)
        .bind(size_bytes)
        .bind(pro_core::now_iso())
        .execute(pool)
        .await)?;
    Ok(id)
}

/// Newest first.
pub async fn platform(pool: &Db) -> Result<Vec<PlatformBackup>> {
    db(sqlx::query_as(&format!(
        "SELECT {PLATFORM_COLS} FROM platform_backups ORDER BY created_at DESC, id DESC"
    ))
    .fetch_all(pool)
    .await)
}

pub async fn platform_copy(pool: &Db, id: &str, outcome: std::result::Result<&str, &str>) -> Result<()> {
    let (key, at, error) = match outcome {
        Ok(key) => (Some(key.to_string()), Some(pro_core::now_iso()), None),
        Err(e) => (None, None, Some(e.chars().take(1000).collect::<String>())),
    };
    db(sqlx::query("UPDATE platform_backups SET remote_key = ?, remote_at = ?, remote_error = ? WHERE id = ?")
        .bind(key)
        .bind(at)
        .bind(error)
        .bind(id)
        .execute(pool)
        .await)
    .map(|_| ())
}

pub async fn remove_platform(pool: &Db, id: &str) -> Result<()> {
    db(sqlx::query("DELETE FROM platform_backups WHERE id = ?").bind(id).execute(pool).await).map(|_| ())
}

/// Remove one row, once its file is gone.
pub async fn remove(pool: &Db, id: &str) -> Result<()> {
    sqlx::query("DELETE FROM backups WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| ProError::Db(e.to_string()))?;
    Ok(())
}

/// A backup that was put back over its site, or a staging copy that went live.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Restore {
    pub id: String,
    pub tenant_id: String,
    pub backup_id: String,
    pub safety_id: Option<String>,
    pub what: String,
    pub kind: String,
    pub status: String,
    pub problem: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

const RESTORE: &str = "id, tenant_id, backup_id, safety_id, what, kind, status, problem, created_at, finished_at";

pub async fn begin_restore(pool: &Db, tenant_id: &str, backup_id: &str, what: &str, kind: &str) -> Result<String> {
    let id = pro_core::ids::object_id();
    db(sqlx::query("INSERT INTO restores (id, tenant_id, backup_id, what, kind, created_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(tenant_id)
        .bind(backup_id)
        .bind(what)
        .bind(kind)
        .bind(pro_core::now_iso())
        .execute(pool)
        .await)?;
    Ok(id)
}

pub async fn set_safety(pool: &Db, id: &str, safety_id: &str) -> Result<()> {
    db(sqlx::query("UPDATE restores SET safety_id = ? WHERE id = ?").bind(safety_id).bind(id).execute(pool).await)?;
    Ok(())
}

pub async fn finish_restore(pool: &Db, id: &str, problem: Option<&str>) -> Result<()> {
    db(sqlx::query("UPDATE restores SET status = ?, problem = ?, finished_at = ? WHERE id = ?")
        .bind(if problem.is_some() { "failed" } else { "done" })
        .bind(problem.unwrap_or("").chars().take(900).collect::<String>())
        .bind(pro_core::now_iso())
        .bind(id)
        .execute(pool)
        .await)?;
    Ok(())
}

pub async fn get_restore(pool: &Db, id: &str) -> Result<Restore> {
    db(sqlx::query_as(&format!("SELECT {RESTORE} FROM restores WHERE id = ?")).bind(id).fetch_optional(pool).await)?
        .ok_or_else(|| ProError::NotFound("No such restore.".into()))
}

/// The last one, for the site's Backups tab.
pub async fn last_restore(pool: &Db, tenant_id: &str) -> Result<Option<Restore>> {
    db(sqlx::query_as(&format!("SELECT {RESTORE} FROM restores WHERE tenant_id = ? ORDER BY created_at DESC, id DESC LIMIT 1"))
        .bind(tenant_id)
        .fetch_optional(pool)
        .await)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> crate::Db {
        let pool = crate::open_in_memory().await.unwrap();
        sqlx::query("INSERT INTO accounts (id, email, name, password_hash, status, created_at) \
                     VALUES ('a1', 'a@example.com', 'A', 'x', 'active', '2026-01-01T00:00:00Z')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO tenants (id, slug, name, account_id, plan_slug, status, port, \
                     period_start, created_at, updated_at) \
                     VALUES ('t1', 'one', 'One', 'a1', 'starter', 'active', 21000, \
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    /// `record` stamps now; tests want controlled orderings, so the row's
    /// timestamp is set after the insert.
    async fn seed(pool: &Db, tenant: &str, reason: &str, at: &str) -> Backup {
        let backup = record(pool, tenant, &format!("/tmp/{tenant}-{at}.zip"), 100, reason)
            .await
            .unwrap();
        sqlx::query("UPDATE backups SET created_at = ? WHERE id = ?")
            .bind(at)
            .bind(&backup.id)
            .execute(pool)
            .await
            .unwrap();
        get(pool, &backup.id).await.unwrap()
    }

    #[tokio::test]
    async fn lists_newest_first_for_one_tenant_only() {
        let pool = pool().await;
        seed(&pool, "t1", "auto", "2026-01-01T00:00:00Z").await;
        seed(&pool, "t1", "manual", "2026-01-02T00:00:00Z").await;
        // Another tenant's archives must not appear.
        sqlx::query("INSERT INTO tenants (id, slug, name, account_id, plan_slug, status, port, \
                     period_start, created_at, updated_at) VALUES ('t2', 'two', 'Two', 'a1', \
                     'starter', 'active', 21001, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
                     '2026-01-01T00:00:00Z')")
            .execute(&pool)
            .await
            .unwrap();
        seed(&pool, "t2", "manual", "2026-01-03T00:00:00Z").await;

        let listed = list_for_tenant(&pool, "t1", 10).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed[0].created_at > listed[1].created_at, "newest first");
        assert!(listed.iter().all(|b| b.tenant_id == "t1"));
    }

    #[tokio::test]
    async fn pruning_keeps_the_newest() {
        let pool = pool().await;
        for day in 1..=6 {
            seed(&pool, "t1", "auto", &format!("2026-01-0{day}T00:00:00Z")).await;
        }

        let pruned = take_pruned(&pool, "t1", 5, false).await.unwrap();
        assert_eq!(pruned.len(), 1, "only the oldest falls out");
        assert!(pruned[0].1.ends_with("2026-01-01T00:00:00Z.zip"), "the oldest");

        remove(&pool, &pruned[0].0).await.unwrap();
        assert_eq!(list_for_tenant(&pool, "t1", 10).await.unwrap().len(), 5);
        assert_eq!(
            last_backup_at(&pool, "t1").await.unwrap().as_deref(),
            Some("2026-01-06T00:00:00Z")
        );
    }

    #[tokio::test]
    async fn get_reports_a_missing_archive() {
        let pool = pool().await;
        assert!(get(&pool, "nope").await.is_err());
        let one = seed(&pool, "t1", "manual", "2026-01-01T00:00:00Z").await;
        assert_eq!(get(&pool, &one.id).await.unwrap().path, one.path);
    }

    #[test]
    fn reason_labels_read_well() {
        assert_eq!(reason_label("pre_delete"), "Before deletion");
        assert_eq!(reason_label("anything-else"), "Backup");
    }

    #[tokio::test]
    async fn old_copies_go_and_the_last_one_stays() {
        let pool = pool().await;
        let old = seed(&pool, "t1", "auto", "2026-01-01T00:00:00Z").await;
        let newer = seed(&pool, "t1", "auto", "2026-02-01T00:00:00Z").await;
        for b in [&old, &newer] {
            copied(&pool, &b.id, &format!("sites/{}.vbk", b.id)).await.unwrap();
        }
        let ids = |rows: Vec<Backup>| rows.into_iter().map(|b| b.id).collect::<Vec<_>>();
        assert_eq!(ids(expired_copies(&pool, "2026-06-01T00:00:00Z").await.unwrap()), [old.id.clone()]);

        // A deleted site keeps nothing past its time.
        crate::tenants::mark_deleted(&pool, "t1").await.unwrap();
        assert_eq!(expired_copies(&pool, "2026-06-01T00:00:00Z").await.unwrap().len(), 2);

        // Once only the copy is left it is not pruned again as a local file.
        forget_local(&pool, &old.id).await.unwrap();
        assert_eq!(take_pruned(&pool, "t1", 0, false).await.unwrap().len(), 1);
        assert!(!get(&pool, &old.id).await.unwrap().is_here());
    }

    #[tokio::test]
    async fn uncopied_backups_are_found_again() {
        let pool = pool().await;
        let a = seed(&pool, "t1", "auto", "2026-02-01T00:00:00Z").await;
        copy_failed(&pool, &a.id, "no answer").await.unwrap();
        assert_eq!(uncopied(&pool, "2026-01-30T00:00:00Z").await.unwrap().len(), 1);
        copied(&pool, &a.id, "k").await.unwrap();
        assert!(uncopied(&pool, "2026-01-30T00:00:00Z").await.unwrap().is_empty());
        assert!(get(&pool, &a.id).await.unwrap().remote_error.is_none());
    }
}
