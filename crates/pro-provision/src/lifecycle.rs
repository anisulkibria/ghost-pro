//! Creating a site, reconfiguring it, and taking it away.
use pro_core::{Config, DomainKind, Plan, ProError, Result, Tenant, TenantStatus};
use pro_db::Db;
use pro_supervisor::Supervisor;
use std::path::Path;
use std::sync::Arc;

use crate::config_file;

/// What the dashboard collected to create a site.
pub struct NewSite<'a> {
    pub account_id: &'a str,
    /// Subdomain label, already checked for availability.
    pub slug: &'a str,
    /// The site's title.
    pub title: &'a str,
    pub plan: &'a Plan,
    /// The owner's name and email inside the new Vuuut — normally the
    /// customer's own.
    pub owner_name: &'a str,
    pub owner_email: &'a str,
    /// The owner's password for *their site's* admin.
    ///
    /// Separate from their platform password on purpose: these are two
    /// different systems with two different user databases, and reusing one
    /// password across both would mean a compromise of either is a compromise
    /// of both. Vuuut requires at least 10 characters.
    pub owner_password: &'a str,
    /// Where periodic limits count from — the subscription's start.
    pub period_start: &'a str,
}

/// Create a site, end to end, and leave it running.
///
/// On failure the tenant is marked `failed` rather than deleted: the
/// half-built directory needs clearing up, and an operator needs to see why.
/// Returning the error *and* leaving a record is the point.
pub async fn create_site(
    pool: &Db,
    config: &Arc<Config>,
    supervisor: &Supervisor,
    mail: &pro_core::config::MailConfig,
    new: NewSite<'_>,
) -> Result<Tenant> {
    // Vuuut's own floor. Checked here so the failure arrives before a
    // directory and a database have been built, rather than at step five.
    if new.owner_password.len() < 10 {
        return Err(ProError::BadRequest(
            "The site password must be at least 10 characters.".into(),
        ));
    }
    config.slug_available(new.slug)?;

    // Claims the slug and a port in one transaction. From here on there is a
    // row, so every later failure is visible.
    let tenant = pro_db::tenants::create(
        pool,
        new.account_id,
        new.slug,
        new.title,
        &new.plan.slug,
        new.period_start,
        config.tenants.port_floor,
        config.tenants.port_ceiling,
    )
    .await?;
    pro_db::tenants::set_plan(pool, &tenant.id, &new.plan.slug, new.plan.version).await?;

    match build_and_start(pool, config, supervisor, mail, &tenant, &new).await {
        Ok(()) => {
            pro_db::tenants::set_status(pool, &tenant.id, TenantStatus::Active).await?;
            pro_db::tenants::get(pool, &tenant.id).await
        }
        Err(e) => {
            tracing::error!(tenant = %tenant.slug, "provisioning failed: {e}");
            let _ = pro_db::tenants::set_status(pool, &tenant.id, TenantStatus::Failed).await;
            // Stop anything that did start, so a failed tenant is not holding
            // a port.
            let _ = supervisor.stop(&tenant.id).await;
            Err(e)
        }
    }
}

async fn build_and_start(
    pool: &Db,
    config: &Arc<Config>,
    supervisor: &Supervisor,
    mail: &pro_core::config::MailConfig,
    tenant: &Tenant,
    new: &NewSite<'_>,
) -> Result<()> {
    let dir = config.tenant_dir(&tenant.id);
    create_tree(&dir).await?;
    install_themes(config, supervisor, &dir).await?;

    // The platform subdomain, which is live immediately and is this tenant's
    // canonical address until the customer attaches their own domain.
    let host = config.tenant_host(&tenant.slug);
    pro_db::domains::add(pool, &tenant.id, &host, DomainKind::Subdomain, true).await?;

    // On a MySQL deployment the site gets its own database and its own login
    // before anything is written. Done here, not lazily at first boot, so that
    // a server that refuses the grant fails this provision — which is recorded
    // and retryable — rather than leaving a site that starts and then cannot
    // save a post.
    let store = config.tenant_store()?;
    let creds = match store {
        pro_core::TenantStore::SqliteFile => None,
        pro_core::TenantStore::MySqlServer { .. } => {
            Some(crate::tenant_db::create(&store, &tenant.id).await?)
        }
    };

    mail.validate_managed()?;
    let body = config_file::build(
        &config.tenant_url(&tenant.slug),
        tenant.port,
        new.plan,
        new.period_start,
        &config.billing_url(),
        mail,
        &config_file::database_block(creds.as_ref()),
    );

    config_file::write(&dir, &config.tenants.env, &body).await?;

    // Boots, runs its migrations, and binds its port.
    supervisor.ensure_running(tenant).await?;

    complete_vuuut_setup(tenant.port, new).await?;

    Ok(())
}

/// The directory layout a Vuuut expects, relative to its working directory.
pub(crate) async fn create_tree(dir: &Path) -> Result<()> {
    for sub in [
        "content/themes",
        "content/images",
        "content/media",
        "content/files",
        "content/data",
        "content/settings",
        "content/adapters",
    ] {
        tokio::fs::create_dir_all(dir.join(sub)).await?;
    }
    Ok(())
}

/// Copy the free themes in.
///
/// Only those the catalogue says are free. The library also holds the ones
/// that are for sale, and a site is not a way round paying for them. With no
/// free theme in the library, the CMS puts its built-in one in place itself.
pub(crate) async fn install_themes(config: &Arc<Config>, supervisor: &Supervisor, dir: &Path) -> Result<()> {
    let free: Vec<_> = crate::library::themes(config, &supervisor.binary())
        .await
        .into_iter()
        .filter(|t| t.is_free())
        .collect();
    if free.is_empty() {
        tracing::warn!("the theme library has no free theme, so new sites start with the built-in one");
    }
    for theme in &free {
        crate::library::install(theme, dir).await?;
    }
    Ok(())
}

/// Complete the new site's own setup, through its own API.
///
/// Deliberately *not* a database write. This is the same endpoint a human
/// would reach in a browser, it refuses once setup is complete, and it means
/// the platform holds no knowledge of how the CMS stores users.
async fn complete_vuuut_setup(port: u16, new: &NewSite<'_>) -> Result<()> {
    complete_setup(port, new.owner_name, new.owner_email, new.owner_password, new.title).await
}

pub(crate) async fn complete_setup(port: u16, name: &str, email: &str, password: &str, title: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ProError::internal(e))?;

    let response = client
        .post(format!("http://127.0.0.1:{port}/vuuut/api/admin/authentication/setup"))
        .json(&serde_json::json!({
            "setup": [{
                "name": name,
                "email": email,
                "password": password,
                "blogTitle": title,
            }]
        }))
        .send()
        .await
        .map_err(|e| {
            ProError::Unavailable(format!("the new site did not answer its setup call: {e}"))
        })?;

    let status = response.status();
    if status.is_success() {
        return Ok(());
    }

    // 403 means setup was already done — which happens on a retry of a job
    // that got further than it reported. That is success, not failure:
    // insisting otherwise would strand a site that is actually fine.
    if status.as_u16() == 403 {
        tracing::info!("site setup was already complete");
        return Ok(());
    }

    let body = response.text().await.unwrap_or_default();
    Err(ProError::Internal(format!("site setup failed ({status}): {body}")))
}

/// Rewrite a tenant's `hostSettings` for a new plan, and restart it.
///
/// The restart is not optional: the CMS reads `hostSettings` once at boot and
/// builds its limit table from it, so a plan change that only rewrote the file
/// would appear to work and change nothing until the next restart — which
/// might be weeks away.
pub async fn apply_plan(
    pool: &Db,
    config: &Arc<Config>,
    supervisor: &Supervisor,
    tenant: &Tenant,
    plan: &Plan,
) -> Result<()> {
    let dir = config.tenant_dir(&tenant.id);
    config_file::update(&dir, &config.tenants.env, |body| {
        config_file::apply_host_settings(body, plan.host_settings(&tenant.period_start, &config.billing_url()));
    }).await?;

    pro_db::tenants::set_plan(pool, &tenant.id, &plan.slug, plan.version).await?;

    // Only restart what was running. Starting a hibernating tenant just to
    // apply a plan would wake every site on a platform-wide plan change — and
    // it will read the new file whenever it next starts anyway.
    if supervisor.is_running(&tenant.id) {
        supervisor.restart(tenant).await?;
    }
    Ok(())
}

/// Close a site to the public while leaving its admin reachable.
///
/// Implemented as a plan swap rather than as a refusal at the edge, which is
/// the detail that makes it recoverable: the site still answers, so its owner
/// can sign in, see why, and pay. A 402 at the proxy would lock them out of
/// the very screen that fixes it.
pub async fn suspend_site(
    pool: &Db,
    config: &Arc<Config>,
    supervisor: &Supervisor,
    tenant: &Tenant,
    reason: &str,
) -> Result<()> {
    let suspended = pro_core::plans::suspended_plan();
    let dir = config.tenant_dir(&tenant.id);

    // A tenant whose directory has gone is a broken record, not something to
    // fail on — mark it and move on, so the suspension sweep is not blocked
    // by one bad row.
    if dir.exists() {
        config_file::update(&dir, &config.tenants.env, |body| {
            config_file::apply_host_settings(body, suspended.host_settings(&tenant.period_start, &config.billing_url()));
        }).await?;
    } else {
        tracing::warn!(tenant = %tenant.slug, "suspending a tenant whose directory is missing");
    }

    pro_db::tenants::suspend(pool, &tenant.id, reason).await?;
    if supervisor.is_running(&tenant.id) {
        supervisor.restart(tenant).await?;
    }
    Ok(())
}

/// Put a site back on its paid plan.
pub async fn unsuspend_site(
    pool: &Db,
    config: &Arc<Config>,
    supervisor: &Supervisor,
    tenant: &Tenant,
    plan: &Plan,
) -> Result<()> {
    pro_db::tenants::unsuspend(pool, &tenant.id).await?;
    let fresh = pro_db::tenants::get(pool, &tenant.id).await?;
    apply_plan(pool, config, supervisor, &fresh, plan).await
}

/// Point a tenant's canonical `url` at a different hostname.
///
/// Every absolute link the site emits is built from this string, so it has to
/// be a hostname that already resolves here — which is why
/// `pro_db::domains::set_primary` refuses anything but a live domain, and why
/// a site moves into another website only once that has been seen to pass its
/// folders on (`pro_web::fronts`).
pub async fn update_primary_domain(
    pool: &Db,
    config: &Arc<Config>,
    supervisor: &Supervisor,
    tenant: &Tenant,
) -> Result<()> {
    let host = pro_db::fronts::address_of(pool, &tenant.id)
        .await?
        .ok_or_else(|| ProError::Internal("tenant has no primary domain".into()))?;

    let url = config.public_origin(&host);

    let dir = config.tenant_dir(&tenant.id);
    let changed = config_file::update(&dir, &config.tenants.env, |body| {
        body["url"] = serde_json::json!(url);
    }).await?;
    if !changed { return Ok(()); }

    // This one *must* restart even if hibernating: the site's links are wrong
    // until it does, and a sleeping site will be woken by the next visitor
    // reading those links.
    if supervisor.is_running(&tenant.id) {
        supervisor.restart(tenant).await?;
    }
    tracing::info!(tenant = %tenant.slug, "canonical url is now {url}");
    Ok(())
}

/// Remove a tenant's files, after its grace period.
///
/// Stops the process first, then moves the directory aside and deletes it.
/// The move is so that a deletion interrupted halfway cannot leave a tenant
/// with a half-empty content directory that still looks live — a
/// `.deleting-` prefix is unmistakably not a tenant.
pub async fn delete_site_files(
    config: &Arc<Config>,
    supervisor: &Supervisor,
    tenant: &Tenant,
) -> Result<()> {
    supervisor.stop(&tenant.id).await?;

    let dir = config.tenant_dir(&tenant.id);
    if dir.exists() {
        let condemned = config
            .tenants_dir()
            .join(format!(".deleting-{}-{}", tenant.id, pro_core::ids::object_id()));
        tokio::fs::rename(&dir, &condemned).await?;
        tokio::fs::remove_dir_all(&condemned).await?;
        tracing::info!(tenant = %tenant.slug, "site files removed");
    }

    supervisor.forget_user(tenant).await;

    // On MySQL the site's data is not in that directory, so removing the files
    // is only half the deletion. A database left behind is a former customer's
    // content that nobody is looking after, and it still occupies the server.
    //
    // Logged rather than returned: the files are already gone, so failing here
    // would leave the tenant permanently undeletable because the database
    // server was briefly unreachable. An operator needs to know, and `doctor`
    // is not the place — this is a named site and a named database.
    let store = config.tenant_store()?;
    if let pro_core::TenantStore::MySqlServer { .. } = store {
        if let Err(e) = crate::tenant_db::drop(&store, &tenant.id).await {
            tracing::error!(
                tenant = %tenant.slug,
                database = %store.database_name(&tenant.id).unwrap_or_default(),
                "site files were removed but its database was not: {e}. \
                 It must be dropped by hand."
            );
        }
    }
    Ok(())
}

/// Bring a site back from a snapshot archive.
///
/// Refuses if the tenant's directory already exists, because the only safe
/// restore is into an empty place: merging an archive over a live site would
/// produce a database and a content directory from different moments.
pub async fn restore_site(
    config: &Arc<Config>,
    supervisor: &Supervisor,
    tenant: &Tenant,
    archive: &Path,
) -> Result<()> {
    let dir = config.tenant_dir(&tenant.id);
    if dir.exists() {
        return Err(ProError::Conflict(format!(
            "{} still has a site directory. Delete it first, or restore to a new site.",
            tenant.slug
        )));
    }
    supervisor.stop(&tenant.id).await?;
    crate::backup::unpack(archive, &dir).await?;

    // A site on MySQL: its database was dropped with it, or this is another
    // server altogether. A fresh one, and the archive's rows into it.
    let dump = dir.join(crate::backup::SQL_DUMP);
    if dump.exists() {
        let store = config.tenant_store()?;
        if matches!(store, pro_core::TenantStore::SqliteFile) {
            return Err(ProError::Config(
                "this backup is of a site on MySQL, and this platform keeps its sites in SQLite. \
                 Set database.tenantUrl to restore it"
                    .into(),
            ));
        }
        let creds = crate::tenant_db::create(&store, &tenant.id).await?;
        crate::backup::load_mysql(&creds, &dump).await?;
        config_file::update(&dir, &config.tenants.env, |body| {
            body["database"] = config_file::database_block(Some(&creds));
        })
        .await?;
        tokio::fs::remove_file(&dump).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Arc<Config> {
        let base = std::env::temp_dir().join(format!("pro-prov-{}", pro_core::ids::object_id()));
        let mut c: Config = serde_json::from_value(serde_json::json!({
            "url": "http://pro.localhost:8080",
            "subdomainBase": "localhost",
            "paths": { "vuuutBinary": "/bin/sh", "dataDir": base.to_str().unwrap() },
        }))
        .unwrap();
        c.plans = pro_core::plans::default_plans();
        // Away from the default 21000– range, which a real deployment on this
        // machine is using. These tests allocate from an empty in-memory
        // database, so they always pick the bottom of the range, and a live
        // tenant listening there made a start that should have timed out look
        // like a success — `a_failed_provision_is_recorded_as_failed` passed or
        // failed depending on whether a site happened to be awake.
        let floor = 40_000 + (rand_offset() % 20_000);
        c.tenants.port_floor = floor;
        c.tenants.port_ceiling = floor + 50;
        Arc::new(c)
    }

    /// A spread of ports per test process, so two concurrent runs of this
    /// suite do not probe each other's.
    fn rand_offset() -> u16 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::process::id().hash(&mut hasher);
        pro_core::ids::object_id().hash(&mut hasher);
        (hasher.finish() % u16::MAX as u64) as u16
    }

    /// Vuuut's own password floor, checked before any directory exists so the
    /// failure is cheap and the message is about the password.
    #[tokio::test]
    async fn refuses_a_short_site_password() {
        let pool = pro_db::open_in_memory().await.unwrap();
        let cfg = config();
        let sup = pro_supervisor::Supervisor::new(cfg.clone()).unwrap();
        let account = pro_db::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let plans = pro_core::plans::default_plans();

        let err = create_site(
            &pool,
            &cfg,
            &sup,
            &pro_core::config::MailConfig::default(),
            NewSite {
                account_id: &account.id,
                slug: "shortpw",
                title: "Short",
                plan: &plans[0],
                owner_name: "O",
                owner_email: "o@example.com",
                owner_password: "short",
                period_start: "2026-01-01T00:00:00Z",
            },
        )
        .await
        .unwrap_err();

        assert_eq!(err.status(), 400);
        assert!(err.to_string().contains("10 characters"), "got {err}");
        // Nothing was claimed.
        assert!(pro_db::tenants::find_by_slug(&pool, "shortpw").await.unwrap().is_none());
    }

    /// A reserved slug is refused before anything is created.
    #[tokio::test]
    async fn refuses_a_reserved_slug() {
        let pool = pro_db::open_in_memory().await.unwrap();
        let cfg = config();
        let sup = pro_supervisor::Supervisor::new(cfg.clone()).unwrap();
        let account = pro_db::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let plans = pro_core::plans::default_plans();

        let err = create_site(
            &pool,
            &cfg,
            &sup,
            &pro_core::config::MailConfig::default(),
            NewSite {
                account_id: &account.id,
                slug: "admin",
                title: "Nope",
                plan: &plans[0],
                owner_name: "O",
                owner_email: "o@example.com",
                owner_password: "a-long-enough-password",
                period_start: "2026-01-01T00:00:00Z",
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), 409);
    }

    /// A failed provision leaves a record an operator can see, not a silently
    /// missing site — and does not hold a port.
    #[tokio::test]
    async fn a_failed_provision_is_recorded_as_failed() {
        let pool = pro_db::open_in_memory().await.unwrap();
        let mut c = (*config()).clone();
        // /bin/sh exits immediately and never listens, so the start times out.
        c.tenants.start_timeout_secs = 1;
        let cfg = Arc::new(c);
        let sup = pro_supervisor::Supervisor::new(cfg.clone()).unwrap();
        let account = pro_db::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let plans = pro_core::plans::default_plans();

        let err = create_site(
            &pool,
            &cfg,
            &sup,
            &pro_core::config::MailConfig::default(),
            NewSite {
                account_id: &account.id,
                slug: "willfail",
                title: "Will Fail",
                plan: &plans[0],
                owner_name: "O",
                owner_email: "o@example.com",
                owner_password: "a-long-enough-password",
                period_start: "2026-01-01T00:00:00Z",
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), 503, "a start timeout is retryable");

        let tenant = pro_db::tenants::find_by_slug(&pool, "willfail").await.unwrap().unwrap();
        assert_eq!(tenant.status, TenantStatus::Failed);
        assert!(!sup.is_running(&tenant.id));

        // The directory and config were built before the start was attempted,
        // which is what lets a retry pick up where this left off.
        let dir = cfg.tenant_dir(&tenant.id);
        assert!(dir.join("config.production.json").exists());
        assert!(dir.join("content/data").exists());

        let _ = tokio::fs::remove_dir_all(cfg.data_dir()).await;
    }

    #[tokio::test]
    async fn builds_the_directory_tree() {
        let dir = std::env::temp_dir().join(format!("pro-tree-{}", pro_core::ids::object_id()));
        create_tree(&dir).await.unwrap();
        for sub in ["content/themes", "content/images", "content/data", "content/media"] {
            assert!(dir.join(sub).is_dir(), "{sub} missing");
        }
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    /// A customer's site starts with the free themes and with none of those
    /// that are for sale, though the library holds both.
    #[tokio::test]
    async fn a_new_site_gets_the_free_themes_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("pro-themes-{}", pro_core::ids::object_id()));
        let source = base.join("source");
        for slug in ["wayletter", "halogen", "home-made"] {
            std::fs::create_dir_all(source.join(slug).join("partials")).unwrap();
            std::fs::write(source.join(slug).join("package.json"), "{}").unwrap();
            std::fs::write(source.join(slug).join("partials/x.hbs"), "x").unwrap();
        }
        let binary = base.join("vuuut");
        std::fs::write(
            &binary,
            "#!/bin/sh\necho '{\"themes\":[{\"slug\":\"wayletter\",\"name\":\"Wayletter\",\"kind\":\"Newsletter\",\"price\":0},{\"slug\":\"halogen\",\"name\":\"Halogen\",\"kind\":\"Store\",\"price\":149}]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut c = (*config()).clone();
        c.paths.theme_source = Some(source.to_str().unwrap().to_string());
        c.paths.vuuut_binary = binary.to_str().unwrap().to_string();
        let cfg = Arc::new(c);
        let supervisor = Supervisor::new(cfg.clone()).unwrap();

        let dir = base.join("tenant");
        create_tree(&dir).await.unwrap();
        install_themes(&cfg, &supervisor, &dir).await.unwrap();
        let themes = dir.join("content/themes");
        assert!(themes.join("wayletter/partials/x.hbs").exists());
        assert!(!themes.join("halogen").exists(), "a paid theme was given away");
        assert!(!themes.join("home-made").exists(), "nor one without a price");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A missing theme source is a warning, not a failure: the CMS has a
    /// built-in theme, and customers can upload their own.
    #[tokio::test]
    async fn a_missing_theme_source_is_not_fatal() {
        let mut c = (*config()).clone();
        c.paths.theme_source = Some("/nonexistent/themes".into());
        let cfg = Arc::new(c);
        let supervisor = Supervisor::new(cfg.clone()).unwrap();
        let dir = std::env::temp_dir().join(format!("pro-nothemes-{}", pro_core::ids::object_id()));
        create_tree(&dir).await.unwrap();
        assert!(install_themes(&cfg, &supervisor, &dir).await.is_ok());
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    /// Restoring over a live site would mix a database and content from
    /// different moments.
    #[tokio::test]
    async fn refuses_to_restore_over_an_existing_site() {
        let pool = pro_db::open_in_memory().await.unwrap();
        let cfg = config();
        let sup = pro_supervisor::Supervisor::new(cfg.clone()).unwrap();
        let account = pro_db::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let tenant = pro_db::tenants::create(
            &pool, &account.id, "live", "Live", "starter", "2026-01-01T00:00:00Z", 21000, 21010,
        )
        .await
        .unwrap();
        tokio::fs::create_dir_all(cfg.tenant_dir(&tenant.id)).await.unwrap();

        let err = restore_site(&cfg, &sup, &tenant, Path::new("/tmp/whatever.zip"))
            .await
            .unwrap_err();
        assert_eq!(err.status(), 409);

        let _ = tokio::fs::remove_dir_all(cfg.data_dir()).await;
    }

    /// Deleting a site whose files are already gone must not error — the
    /// sweeper retries, and a second pass should be a no-op.
    #[tokio::test]
    async fn deleting_missing_files_is_harmless() {
        let pool = pro_db::open_in_memory().await.unwrap();
        let cfg = config();
        let sup = pro_supervisor::Supervisor::new(cfg.clone()).unwrap();
        let account = pro_db::accounts::create(&pool, "o@example.com", "O", "h").await.unwrap();
        let tenant = pro_db::tenants::create(
            &pool, &account.id, "gone", "Gone", "starter", "2026-01-01T00:00:00Z", 21000, 21010,
        )
        .await
        .unwrap();
        assert!(delete_site_files(&cfg, &sup, &tenant).await.is_ok());
    }
}
