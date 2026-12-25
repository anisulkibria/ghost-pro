//! Copies of the backups, kept away from this server.
//!
//! A backup on the same disk as the site protects against a mistake and not
//! against the disk. So each one is encrypted and copied to a bucket the
//! owner has with another company, and the platform's own database, settings
//! and keys go with them. From those copies alone the whole platform can be
//! built again on an empty server (`vuuut-pro restore-platform`).
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use pro_core::settings::Offsite;
use pro_core::{ProError, Result, StaffRole};
use pro_db::backups::{self as rows, Backup};
use pro_provision::offsite::Bucket;
use std::path::{Path, PathBuf};

use crate::auth;
use crate::reply::{self, redirect_with};
use crate::state::AppState;
use crate::view::{self, esc, BannerKind, Flash};

/// The platform's own backups kept on this server.
const PLATFORM_KEEP: usize = 7;

pub fn bucket(o: &Offsite) -> Bucket {
    Bucket {
        endpoint: o.endpoint.trim().to_string(),
        bucket: o.bucket.trim().to_string(),
        region: if o.region.trim().is_empty() { "auto".into() } else { o.region.trim().to_string() },
        access_key: o.access_key.trim().to_string(),
        secret_key: o.secret_key.trim().to_string(),
    }
}

/// Copy one backup away. Run by the job queue, which tries again by itself.
pub async fn copy(state: &AppState, backup_id: &str) -> Result<()> {
    let Some(offsite) = state.live().offsite() else { return Ok(()) };
    let backup = match rows::get(&state.db, backup_id).await {
        Ok(b) => b,
        // Pruned while it waited.
        Err(ProError::NotFound(_)) => return Ok(()),
        Err(e) => return Err(e),
    };
    let file = PathBuf::from(&backup.path);
    if backup.is_away() || !backup.is_here() || !file.exists() {
        return Ok(());
    }
    let tenant = pro_db::tenants::get(&state.db, &backup.tenant_id).await?;
    let name = file.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| backup.id.clone());
    let key = format!("sites/{}-{}/{name}.vbk", tenant.slug, tenant.id);
    match bucket(&offsite).put_file(&key, &file, &offsite.password).await {
        Ok(size) => {
            rows::copied(&state.db, &backup.id, &key).await?;
            tracing::info!(tenant = %tenant.slug, "copied {} away from this server", pro_core::plans::bytes_display(size as i64));
            Ok(())
        }
        Err(e) => {
            rows::copy_failed(&state.db, &backup.id, &e.to_string()).await?;
            Err(e)
        }
    }
}

/// The backup as a file on this server, fetched back if it is not here any
/// more. The `bool` says it was fetched, and is the caller's to delete.
pub async fn local_file(state: &AppState, backup: &Backup) -> Result<(PathBuf, bool)> {
    let here = PathBuf::from(&backup.path);
    if backup.is_here() && here.exists() {
        return Ok((here, false));
    }
    let gone = || ProError::NotFound("That backup is no longer available.".into());
    let key = backup.remote_key.as_deref().ok_or_else(gone)?;
    let offsite = state.live().offsite_as_entered().ok_or_else(|| {
        ProError::Unavailable("This backup is kept away from this server, and that storage is not set up any more.".into())
    })?;
    let dest = state.config.data_dir().join("tmp").join(format!("{}-{}.zip", backup.id, pro_core::ids::object_id()));
    bucket(&offsite).get_file(key, &dest, &offsite.password).await?;
    Ok((dest, true))
}

/// Back up the platform itself: its database, its settings files, and the
/// keys without which neither the stored secrets nor the site secrets work.
pub async fn platform_backup(state: &AppState) -> Result<()> {
    let config = &state.config;
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let scratch = config.data_dir().join("tmp").join(format!("platform-{stamp}"));
    let target = config.db_target()?;
    let database = match target.sqlite_path() {
        Some(path) => {
            let into = scratch.with_extension("db");
            pro_provision::backup::vacuum_into(&path, &into).await?;
            into
        }
        None => {
            pro_provision::backup::dump_mysql(&mysql_parts(target.url())?, &scratch.with_extension("sql")).await?
        }
    };

    let mut files: Vec<(String, PathBuf)> = vec![(
        format!("database/{}", if target.sqlite_path().is_some() { "pro.db" } else { "pro.sql" }),
        database.clone(),
    )];
    for entry in std::fs::read_dir(&config.base_dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("pro.") && name.ends_with(".json") {
            files.push((format!("settings/{name}"), entry.path()));
        }
    }
    let key = config.data_dir().join(pro_core::secret_box::KEY_FILE);
    if key.exists() {
        files.push(("credentials.key".into(), key));
    }

    let archive = config.backup_dir().join("_platform").join(format!("platform-{stamp}.zip"));
    let made = pro_provision::backup::pack_files(files, &archive).await;
    let _ = tokio::fs::remove_file(&database).await;
    let size = made?;
    let id = rows::record_platform(&state.db, &archive.to_string_lossy(), size as i64).await?;

    let mut outcome = Ok(());
    if let Some(offsite) = state.live().offsite() {
        let key = format!("platform/platform-{stamp}.vbk");
        match bucket(&offsite).put_file(&key, &archive, &offsite.password).await {
            Ok(_) => rows::platform_copy(&state.db, &id, Ok(&key)).await?,
            Err(e) => {
                rows::platform_copy(&state.db, &id, Err(&e.to_string())).await?;
                outcome = Err(e);
            }
        }
    }

    for old in rows::platform(&state.db).await?.into_iter().skip(PLATFORM_KEEP) {
        let _ = tokio::fs::remove_file(&old.path).await;
        // The row goes with the copy, which has its own time to stay.
        if old.remote_key.is_none() {
            rows::remove_platform(&state.db, &old.id).await?;
        }
    }
    tracing::info!("backed up the platform itself ({})", pro_core::plans::bytes_display(size as i64));
    outcome
}

fn mysql_parts(url: &str) -> Result<serde_json::Value> {
    let bad = || ProError::Config("database.url is not a mysql:// address".into());
    let url = reqwest::Url::parse(url).map_err(|_| bad())?;
    let plain = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
    Ok(serde_json::json!({
        "host": url.host_str().ok_or_else(bad)?,
        "port": url.port().unwrap_or(3306),
        "user": plain(url.username()),
        "password": plain(url.password().unwrap_or("")),
        "database": url.path().trim_start_matches('/'),
    }))
}

/// Hourly: queue what has no copy yet, back up the platform once a day, and
/// clear out what is past its time.
pub async fn housekeeping(state: &AppState) -> Result<()> {
    let last = rows::platform(&state.db).await?.into_iter().next();
    let due = last.as_ref().and_then(|b| pro_core::parse_iso(&b.created_at)).is_none_or(|at| {
        // A copy that failed is tried again in the next pass, with a new one.
        let hours = if last.as_ref().is_some_and(|b| b.remote_error.is_some()) { 1 } else { 24 };
        (chrono::Utc::now() - at).num_hours() >= hours
    });
    if due {
        pro_db::jobs::enqueue_unique(&state.db, "backup_platform", None, serde_json::json!({})).await?;
    }

    // Copies fetched back for a restore or a download that never finished.
    let tmp = state.config.data_dir().join("tmp");
    for entry in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
        let old = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok());
        if old.is_some_and(|age| age.as_secs() > 24 * 3600) {
            let _ = std::fs::remove_file(entry.path());
        }
    }

    let Some(offsite) = state.live().offsite() else { return Ok(()) };
    for backup in rows::uncopied(&state.db, &pro_core::days_from_now(-3)).await? {
        pro_db::jobs::enqueue_unique(&state.db, "copy_backup", Some(&backup.tenant_id), serde_json::json!({"backup_id": backup.id})).await?;
    }

    let before = pro_core::days_from_now(-offsite.keep_days.max(1));
    let store = bucket(&offsite);
    for old in rows::expired_copies(&state.db, &before).await? {
        if let Some(key) = &old.remote_key {
            store.delete(key).await?;
        }
        if old.is_here() {
            rows::forget_remote(&state.db, &old.id).await?;
        } else {
            rows::remove(&state.db, &old.id).await?;
        }
    }
    for old in rows::platform(&state.db).await?.into_iter().skip(PLATFORM_KEEP) {
        if old.created_at < before {
            if let Some(key) = &old.remote_key {
                store.delete(key).await?;
            }
            rows::remove_platform(&state.db, &old.id).await?;
        }
    }
    Ok(())
}

/// What is wrong with the copies, for the owner's overview. `None` when they
/// are fine.
pub async fn trouble(state: &AppState) -> Result<Option<String>> {
    let live = state.live();
    if live.offsite_is_incomplete() {
        return Ok(Some("Copies of the backups are switched on, but their settings are not complete.".into()));
    }
    let (safe, sites, error) = rows::copy_health(&state.db).await?;
    if sites == 0 {
        return Ok(None);
    }
    if live.offsite().is_none() {
        return Ok(Some("The backups are only on this server. If its disk fails, the sites and their backups are lost together.".into()));
    }
    Ok(error.filter(|_| safe < sites).map(|e| {
        format!("{} of {sites} sites have a recent copy away from this server. The last problem: {e}", safe)
    }))
}

/// Below the form on Settings → Backups.
pub async fn settings_extra(state: &AppState) -> Result<String> {
    let live = state.live();
    let (safe, sites, error) = rows::copy_health(&state.db).await?;
    let platform = rows::platform(&state.db).await?;
    let mut out = view::section("How it is going");
    if live.offsite_is_incomplete() {
        out.push_str(&view::banner(BannerKind::Warn, "Something is missing above, so nothing is copied yet."));
    }
    let last = platform.first();
    let mut list = view::row(
        "archive",
        if safe == sites && live.offsite().is_some() { "green" } else { "amber" },
        &format!("{safe} of {sites} sites have a copy from the last two days"),
        &esc(&match (&error, live.offsite().is_some()) {
            (Some(e), _) => format!("Last problem: {e}"),
            (None, true) => "Every nightly and manual backup is copied within minutes.".into(),
            (None, false) => "Backups are only on this server.".into(),
        }),
        &view::action_button("/owner/settings/backups/check", "Test the connection", "outlined small", None),
    );
    list.push_str(&view::row(
        "shield",
        if last.is_some_and(|b| b.remote_at.is_some()) { "green" } else { "amber" },
        "The platform itself",
        &esc(&match last {
            None => "Its database, settings and keys have not been backed up yet.".to_string(),
            Some(b) => format!(
                "Database, settings and keys, backed up {}{}.",
                view::when(Some(&b.created_at)),
                match (&b.remote_at, &b.remote_error) {
                    (Some(_), _) => " and copied".to_string(),
                    (_, Some(e)) => format!(", but not copied: {e}"),
                    _ => ", on this server only".to_string(),
                }
            ),
        }),
        &view::action_button("/owner/settings/backups/platform", "Back up now", "outlined small", None),
    ));
    out.push_str(&view::rows(&list));
    out.push_str(
        r#"<p class="hint">To rebuild everything on an empty server, install Vuuut Pro there and run <code>vuuut-pro restore-platform</code>, then <code>vuuut-pro restore-sites</code>. You need the storage keys and the backup password.</p>"#,
    );
    Ok(out)
}

pub async fn check(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let back = "/owner/settings/backups";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        let offsite = state.live().offsite_as_entered().ok_or_else(|| {
            ProError::BadRequest("Fill in the address, the bucket, both keys and the password, and save them first.".into())
        })?;
        bucket(&offsite).check(&offsite.password, &state.config.data_dir().join("tmp")).await?;
        Ok(redirect_with(back, Flash::ok("It works: a test file was stored, read back, opened and deleted.")))
    }.await)
}

pub async fn platform_now(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let back = "/owner/settings/backups";
    let chrome = state.chrome(&headers);
    reply::or_redirect(back, &chrome, async {
        auth::require_same_origin(&headers, &state.config.host())?;
        auth::staff_with(&state, &headers, StaffRole::Owner).await?;
        pro_db::jobs::enqueue_unique(&state.db, "backup_platform", None, serde_json::json!({})).await?;
        Ok(redirect_with(back, Flash::ok("Backing up the platform. This takes a few seconds.")))
    }.await)
}

/// Rebuild the platform's folder from a copy: the last one in the bucket.
///
/// For an empty server. Refuses where there is a platform already, since the
/// copy is always older than what it would replace.
pub async fn restore_platform(offsite: &Offsite, dir: &Path) -> Result<String> {
    if dir.join("pro.json").exists() {
        return Err(ProError::Conflict(format!(
            "there is a platform in {} already. Run this in an empty folder",
            dir.display()
        )));
    }
    let store = bucket(offsite);
    let newest = store
        .list("platform/")
        .await?
        .pop()
        .ok_or_else(|| ProError::NotFound("there is no copy of a platform in that bucket".into()))?;
    let archive = dir.join("platform-restore.zip");
    store.get_file(&newest, &archive, &offsite.password).await?;
    let unpacked = dir.join("platform-restore");
    let result: Result<()> = async {
        pro_provision::unpack(&archive, &unpacked).await?;
        for entry in std::fs::read_dir(unpacked.join("settings"))?.flatten() {
            tokio::fs::copy(entry.path(), dir.join(entry.file_name())).await?;
        }
        let config = pro_core::Config::load(None)?;
        let place = |from: &str, to: PathBuf| {
            let from = unpacked.join(from);
            async move {
                if let Some(parent) = to.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                if from.exists() {
                    tokio::fs::copy(&from, &to).await?;
                }
                Ok::<_, ProError>(())
            }
        };
        place("credentials.key", config.data_dir().join(pro_core::secret_box::KEY_FILE)).await?;
        match config.db_target()?.sqlite_path() {
            Some(path) => place("database/pro.db", path).await?,
            None => {
                place("database/pro.sql", dir.join("pro.sql")).await?;
                return Err(ProError::Config(
                    "the platform's database is on MySQL: load pro.sql into it, then carry on".into(),
                ));
            }
        }
        Ok(())
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&unpacked).await;
    let _ = tokio::fs::remove_file(&archive).await;
    result.map(|()| newest)
}

/// When a copy was made, out of its name: `…/my-shop-20261225-114545.vbk`.
fn stamp_of(key: &str) -> String {
    let name = key.rsplit('/').next().unwrap_or("").trim_end_matches(".vbk");
    let mut parts = name.rsplitn(3, '-');
    let (time, day) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    format!("{day}{time}")
}

/// What [`restore_sites`] found.
#[derive(Debug, Default)]
pub struct Found {
    /// Sites that will be restored.
    pub queued: Vec<String>,
    /// Sites with nothing to restore from.
    pub lost: Vec<String>,
    /// Folders in the bucket of sites this platform does not know: made after
    /// its own last backup.
    pub unknown: Vec<String>,
}

/// Queue a restore for every site with no files here and a copy elsewhere.
///
/// The bucket is asked what it has, not only the database: a platform rebuilt
/// from its own copy has not heard of the site backups made since.
pub async fn restore_sites(db: &pro_db::Db, config: &pro_core::Config, offsite: Option<&Offsite>) -> Result<Found> {
    let mut found = Found::default();
    // One queued before the server was lost names an older copy.
    pro_db::jobs::cancel(db, "restore_tenant").await?;
    let stored = match offsite {
        Some(o) => bucket(o).list("sites/").await?,
        None => Vec::new(),
    };
    let tenants = pro_db::tenants::list(db, None, None, 100_000, 0).await?;
    let folder = |key: &str| key.split('/').nth(1).unwrap_or("").to_string();
    // The folder ends in the site's id; its name may have changed since.
    let id_of = |folder: &str| folder.rsplit('-').next().unwrap_or("").to_string();
    for name in stored.iter().map(|k| folder(k)) {
        if !tenants.iter().any(|t| t.id == id_of(&name)) && !found.unknown.contains(&name) {
            found.unknown.push(name);
        }
    }

    for tenant in tenants {
        if !tenant.status.is_routable() || config.tenant_dir(&tenant.id).exists() {
            continue;
        }
        let known = rows::list_for_tenant(db, &tenant.id, 1000).await?;
        // Named by date and time, so the last by name is the newest.
        let newest = stored
            .iter()
            .filter(|k| id_of(&folder(k)) == tenant.id)
            .max_by_key(|k| stamp_of(k));
        let backup_id = match newest {
            Some(key) => match known.iter().find(|b| b.remote_key.as_deref() == Some(key.as_str())) {
                Some(b) => Some(b.id.clone()),
                None => Some(rows::record_away(db, &tenant.id, key).await?),
            },
            None => known.iter().find(|b| b.is_here() && Path::new(&b.path).exists()).map(|b| b.id.clone()),
        };
        match backup_id {
            Some(id) => {
                pro_db::jobs::enqueue_unique(db, "restore_tenant", Some(&tenant.id), serde_json::json!({"backup_id": id})).await?;
                found.queued.push(tenant.slug);
            }
            None => found.lost.push(tenant.slug),
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_newest_copy_is_found_by_its_time_and_not_its_name() {
        // A renamed site: the older name sorts last.
        let newest = |keys: &[&str]| {
            keys.iter()
                .max_by_key(|k| super::stamp_of(k))
                .unwrap()
                .to_string()
        };
        assert_eq!(
            newest(&["sites/zoo-1a/zoo-20261225-114545.vbk", "sites/ant-1a/ant-20261226-010000.vbk"]),
            "sites/ant-1a/ant-20261226-010000.vbk"
        );
        assert_eq!(super::stamp_of("sites/my-shop-1a/my-shop-20261225-114545.vbk"), "20261225114545");
    }
}
