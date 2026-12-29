//! Building one of the owner's own sites, step by step.
//!
//! Each step is recorded as it finishes, in the site's own row, so the screen
//! can show how far it is and a second attempt starts at the step that
//! failed. Every step can be run twice without harm.
use crate::tenant_db::Credentials;
use crate::{config_file, library};
use pro_core::secret_box::SecretBox;
use pro_core::{Config, Plan, ProError, Result, Tenant, TenantStatus};
use pro_db::Db;
use pro_supervisor::Supervisor;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// What the site starts with.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    #[default]
    Empty,
    /// The theme's own demo.
    ThemeDemo,
    /// A copy of another site here, by its id.
    CopyOf(String),
    /// One of this platform's backups, by its id.
    Backup(String),
    /// A backup somebody uploaded, by its name in the uploads folder.
    Upload(String),
    /// A website somewhere else, read by the CMS's own importer.
    Bring(Bring),
}

/// Where to bring a site from. Its keys are kept apart, sealed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Bring {
    /// ghost | wordpress | substack | feed
    pub source: String,
    pub url: String,
    pub username: String,
    pub members: bool,
    pub images: bool,
}

impl Content {
    /// A whole site, with its own people: there is no admin account to make.
    pub fn is_whole_site(&self) -> bool {
        matches!(self, Content::CopyOf(_) | Content::Backup(_) | Content::Upload(_))
    }
}

/// Sample content an app can be filled with: `(key, label, command)`.
pub const SAMPLES: &[(&str, &str, &[&str])] = &[
    ("posts", "Posts and pages", &["seed-demo"]),
    ("booking", "Booking", &["seed-booking"]),
    ("events", "Events", &["seed-events"]),
    ("lms", "Courses", &["seed-lms"]),
    ("directory", "Directory", &["seed-directory"]),
    ("properties", "Real estate", &["seed-properties"]),
    ("jobs", "Job board", &["seed-jobs"]),
    ("forums", "Forums", &["seed-forums"]),
    ("community", "Social networking", &["seed-community"]),
    ("podcast", "Podcast", &["seed-podcast"]),
    ("portfolio", "Portfolio", &["seed-portfolio"]),
    ("docs", "Docs and helpdesk", &["seed-docs"]),
    ("support", "Live chat", &["seed-support"]),
    ("affiliates", "Affiliates", &["seed-affiliates"]),
    ("ims-school", "School", &["seed-ims", "--kind", "school"]),
    ("ims-university", "University", &["seed-ims", "--kind", "university"]),
];

/// What was asked for, and how far it has got. Kept as JSON in the site's row.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    pub content: Content,
    pub samples: Vec<String>,
    pub owner_name: String,
    pub owner_email: String,
    /// Sealed, and gone once the site has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// The key to bring a site across with: sealed, and gone afterwards.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// What the running step says about itself.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// What came across from another website, and what did not, in the words
    /// of the site that fetched it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub brought: String,
    /// Closed until it is paid for.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pay_first: bool,
    /// On a staging copy: what its site had when it was copied.
    #[serde(skip_serializing_if = "Value::is_null")]
    pub had: Value,
    /// What a customer said it is for; see `pro_web::first_run`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub purpose: String,
    /// For the strip on a demo.
    pub theme_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<i64>,
    /// The version of the theme it was built with.
    pub theme_version: String,
    /// Steps that are finished.
    pub done: Vec<String>,
    /// The one that is running, or that failed.
    pub now: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// A demo keeps a clean copy to go back to.
    pub keep_clean: bool,
}

/// The steps, in order, with what the screen calls them.
pub const STEPS: &[(&str, &str)] = &[
    ("files", "Copying the theme and files"),
    ("start", "Starting the site and making its database"),
    ("owner", "Creating the admin account"),
    ("content", "Adding the content"),
    ("bring", "Bringing your content across"),
    ("clean", "Keeping a clean copy"),
    ("open", "Opening the site"),
];

impl Setup {
    pub fn of(tenant: &Tenant) -> Self {
        serde_json::from_str(&tenant.setup).unwrap_or_default()
    }

    /// The steps this site goes through.
    pub fn steps(&self) -> impl Iterator<Item = &'static (&'static str, &'static str)> + '_ {
        STEPS.iter().filter(|(key, _)| match *key {
            "owner" => !self.content.is_whole_site(),
            "content" => self.content == Content::ThemeDemo || !self.samples.is_empty(),
            "bring" => matches!(self.content, Content::Bring(_)),
            "clean" => self.keep_clean,
            _ => true,
        })
    }

    pub fn is_done(&self, step: &str) -> bool {
        self.done.iter().any(|d| d == step)
    }

    /// Keep a password until the site has been given it.
    pub fn seal_password(&mut self, config: &Config, tenant_id: &str, password: &str) -> Result<()> {
        self.password = Some(SecretBox::load_or_create(&config.data_dir())?.seal(password, &format!("setup:{tenant_id}"))?);
        Ok(())
    }

    /// The same for the key of the site that is brought across.
    pub fn seal_key(&mut self, config: &Config, tenant_id: &str, key: &str) -> Result<()> {
        if !key.is_empty() {
            self.key = Some(SecretBox::load_or_create(&config.data_dir())?.seal(key, &format!("bring:{tenant_id}"))?);
        }
        Ok(())
    }

    fn open_key(&self, config: &Config, tenant_id: &str) -> String {
        self.key
            .as_deref()
            .and_then(|k| SecretBox::load_or_create(&config.data_dir()).ok()?.open(k, &format!("bring:{tenant_id}")))
            .unwrap_or_default()
    }

    fn open_password(&self, config: &Config, tenant_id: &str) -> Result<String> {
        self.password
            .as_deref()
            .and_then(|p| SecretBox::load_or_create(&config.data_dir()).ok()?.open(p, &format!("setup:{tenant_id}")))
            .ok_or_else(|| ProError::BadRequest("The admin password is missing. Delete this site and create it again.".into()))
    }
}

/// Everything a build works with.
pub struct Builder<'a> {
    pub db: &'a Db,
    pub config: &'a Arc<Config>,
    pub supervisor: &'a Supervisor,
    pub mail: pro_core::config::MailConfig,
    pub plan: Plan,
    /// What a demo is told about being one.
    pub demo: Option<Value>,
    /// The address of the site this is a staging copy of.
    pub staging_of: Option<String>,
    /// The backup or upload to build from, wherever it had to come from.
    pub archive: Option<PathBuf>,
}

/// Where uploaded backups wait until a site is made of them.
pub fn uploads(config: &Config) -> PathBuf {
    config.data_dir().join("uploads")
}

/// Where a demo's clean copy is.
pub fn clean_copy(config: &Config, tenant_id: &str) -> PathBuf {
    config.data_dir().join("clean").join(format!("{tenant_id}.zip"))
}

impl Builder<'_> {
    /// Build the site, or carry on where it stopped.
    pub async fn run(&self, tenant: &Tenant) -> Result<()> {
        let mut setup = Setup::of(tenant);
        setup.error.clear();
        let steps: Vec<_> = setup.steps().copied().collect();
        for (key, _) in steps {
            if setup.is_done(key) {
                continue;
            }
            setup.now = key.into();
            self.save(tenant, &setup).await?;
            if let Err(e) = self.step(key, tenant, &mut setup).await {
                tracing::error!(tenant = %tenant.slug, step = key, "building stopped: {e}");
                setup.error = e.public_message();
                if setup.error.is_empty() || !e.is_public() {
                    setup.error = e.to_string();
                }
                setup.error = setup.error.chars().take(600).collect();
                self.save(tenant, &setup).await?;
                let _ = self.supervisor.stop(&tenant.id).await;
                pro_db::tenants::set_status(self.db, &tenant.id, TenantStatus::Failed).await?;
                return Err(e);
            }
            setup.note.clear();
            setup.done.push(key.into());
        }
        setup.now.clear();
        self.save(tenant, &setup).await?;
        pro_db::tenants::set_status(self.db, &tenant.id, TenantStatus::Active).await
    }

    async fn save(&self, tenant: &Tenant, setup: &Setup) -> Result<()> {
        pro_db::tenants::set_setup(self.db, &tenant.id, &serde_json::to_string(setup)?).await
    }

    async fn step(&self, key: &str, tenant: &Tenant, setup: &mut Setup) -> Result<()> {
        let dir = self.config.tenant_dir(&tenant.id);
        match key {
            "files" => self.files(tenant, setup).await,
            "start" => self.supervisor.ensure_running(tenant).await.map(|_| ()),
            "owner" => {
                self.supervisor.ensure_running(tenant).await?;
                let password = setup.open_password(self.config, &tenant.id)?;
                crate::lifecycle::complete_setup(tenant.port, &setup.owner_name, &setup.owner_email, &password, &tenant.name)
                    .await?;
                setup.password = None;
                Ok(())
            }
            "content" => {
                // Loaded by the CMS's own commands, with the site stopped: a
                // running one keeps its settings in memory and would write
                // the old ones back.
                self.supervisor.stop(&tenant.id).await?;
                if setup.content == Content::ThemeDemo {
                    self.command(tenant, &["seed-theme-demo", "--theme", &tenant.theme]).await?;
                }
                for sample in &setup.samples {
                    if let Some((_, _, command)) = SAMPLES.iter().find(|(k, _, _)| k == sample) {
                        self.command(tenant, command).await?;
                    }
                }
                Ok(())
            }
            "bring" => self.bring(tenant, setup).await,
            "clean" => {
                self.supervisor.stop(&tenant.id).await?;
                let scratch = self.config.data_dir().join("tmp").join(format!("clean-{}", tenant.id));
                let database = crate::backup::copy_database(&dir, &self.config.tenants.env, &scratch).await?;
                let packed = crate::pack(&dir, &clean_copy(self.config, &tenant.id), database.clone()).await;
                if let Some(path) = database {
                    let _ = tokio::fs::remove_file(path).await;
                }
                packed?;
                pro_db::tenants::set_reset_at(self.db, &tenant.id).await
            }
            "open" => {
                let demo = self.demo.clone();
                config_file::update(&dir, &self.config.tenants.env, |body| config_file::set_demo(body, demo)).await?;
                self.supervisor.stop(&tenant.id).await?;
                self.supervisor.ensure_running(tenant).await.map(|_| ())
            }
            _ => Ok(()),
        }
    }

    async fn files(&self, tenant: &Tenant, setup: &mut Setup) -> Result<()> {
        let dir = self.config.tenant_dir(&tenant.id);
        self.supervisor.stop(&tenant.id).await?;
        let creds = match self.config.tenant_store()? {
            pro_core::TenantStore::SqliteFile => None,
            store => {
                // From the beginning: an attempt that stopped halfway leaves
                // half its tables, and a copy made again has the old ones.
                crate::tenant_db::drop(&store, &tenant.id).await?;
                Some(crate::tenant_db::create(&store, &tenant.id).await?)
            }
        };

        // A site that came as a file database stays one, wherever this
        // platform keeps the others.
        let mut creds = creds;
        match &setup.content {
            Content::CopyOf(source_id) => creds = self.copy_site(source_id, tenant, creds).await?,
            Content::Backup(_) | Content::Upload(_) => {
                let archive = self.archive.clone().ok_or_else(|| ProError::NotFound("The backup to build from is gone.".into()))?;
                creds = self.fill_from(&archive, tenant, creds).await?;
            }
            _ => {
                crate::lifecycle::create_tree(&dir).await?;
                if !tenant.is_own() {
                    crate::lifecycle::install_themes(self.config, self.supervisor, &dir).await?;
                }
            }
        }

        if !tenant.theme.is_empty() && !tenant.is_staging() {
            let theme = library::theme(self.config, &self.supervisor.binary(), &tenant.theme).await?;
            library::install(&theme, &dir).await?;
            setup.theme_version = theme.version;
        }

        let primary = pro_db::domains::primary_for_tenant(self.db, &tenant.id)
            .await?
            .ok_or_else(|| ProError::Internal("the site has no address".into()))?;
        self.mail.validate_managed()?;
        let body = config_file::build(
            &self.config.public_origin(&primary.domain),
            tenant.port,
            &self.plan,
            &tenant.period_start,
            &self.config.billing_url(),
            &self.mail,
            &config_file::database_block(creds.as_ref()),
        );
        let mut body = body;
        config_file::set_staging(&mut body, self.staging_of.as_deref());
        config_file::write(&dir, &self.config.tenants.env, &body).await?;
        // A staging copy wears what its site wears; that is in the database.
        if !tenant.theme.is_empty() && !tenant.is_staging() {
            // Also makes the database, so a fault in it shows up here with
            // the command's own words and not as a site that will not start.
            self.command(tenant, &["use-theme", "--theme", &tenant.theme]).await?;
        }
        Ok(())
    }

    /// Fill a new site with everything another one has.
    async fn copy_site(&self, source_id: &str, tenant: &Tenant, creds: Option<Credentials>) -> Result<Option<Credentials>> {
        let source = pro_db::tenants::get(self.db, source_id).await?;
        let from = self.config.tenant_dir(&source.id);
        if !from.exists() {
            return Err(ProError::NotFound(format!("{} has no files to copy.", source.name)));
        }
        let scratch = self.config.data_dir().join("tmp").join(format!("copy-{}", tenant.id));
        let archive = scratch.with_extension("zip");
        let database = crate::backup::copy_database(&from, &self.config.tenants.env, &scratch).await?;
        let copied = async {
            crate::pack(&from, &archive, database.clone()).await?;
            self.fill_from(&archive, tenant, creds).await
        }
        .await;
        let _ = tokio::fs::remove_file(&archive).await;
        if let Some(path) = database {
            let _ = tokio::fs::remove_file(path).await;
        }
        copied
    }

    /// Fill a new site from an archive. Answers with the database sign-in it
    /// uses, which is none for a site that is one file.
    async fn fill_from(&self, archive: &std::path::Path, tenant: &Tenant, creds: Option<Credentials>) -> Result<Option<Credentials>> {
        let to = self.config.tenant_dir(&tenant.id);
        if to.exists() {
            tokio::fs::remove_dir_all(&to).await?;
        }
        crate::lifecycle::create_tree(&to).await?;
        // Room for a site as large as the plan allows, or a very large one.
        let most = self.plan.max_storage_bytes.filter(|m| *m > 0).unwrap_or(1 << 40) as u64;
        crate::backup::unpack_content(archive, &to, most).await?;
        // Its own backups are the other site's past, not this one's.
        let _ = tokio::fs::remove_dir_all(to.join("content/backups")).await;
        let dump = to.join(crate::backup::SQL_DUMP);
        if dump.exists() {
            let Some(creds) = creds else {
                return Err(ProError::BadRequest("That site kept its database on a MySQL server, and sites here are kept in files. It cannot be moved here this way.".into()));
            };
            crate::backup::load_mysql(&creds, &dump).await?;
            tokio::fs::remove_file(&dump).await?;
            return Ok(Some(creds));
        }
        // The file had another name before the CMS was renamed.
        let found = to.join(crate::backup::db_path(&to));
        let expected = to.join("content/data/vuuut.db");
        if found != expected && found.exists() {
            tokio::fs::rename(&found, &expected).await?;
        }
        Ok(None)
    }

    /// Have the new site fetch another website's content, and wait for it.
    async fn bring(&self, tenant: &Tenant, setup: &mut Setup) -> Result<()> {
        let Content::Bring(from) = setup.content.clone() else { return Ok(()) };
        self.supervisor.ensure_running(tenant).await?;
        let secret = pro_core::secret_box::site_secret(&self.config.data_dir(), &tenant.id)?;
        let address = format!("http://127.0.0.1:{}/.vuuut/platform/import", tenant.port);
        let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().map_err(ProError::internal)?;
        let ask = |request: reqwest::RequestBuilder| {
            let request = request.header("x-vuuut-platform", &secret);
            async move {
                let response = request.send().await.map_err(|_| ProError::Unavailable("The new site did not answer.".into()))?;
                let ok = response.status().is_success();
                let body: Value = response.json().await.unwrap_or_default();
                match (ok, body["error"].as_str()) {
                    (true, _) => Ok(body),
                    (false, Some(why)) => Err(ProError::BadRequest(why.to_string())),
                    _ => Err(ProError::Unavailable("The new site could not bring anything across.".into())),
                }
            }
        };
        let key = setup.open_key(self.config, &tenant.id);
        ask(client.post(&address).json(&serde_json::json!({
            "source": from.source, "url": from.url, "username": from.username,
            "key": key, "password": key, "members": from.members, "images": from.images,
        })))
        .await?;
        let began = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let now = ask(client.get(&address)).await?["import"].clone();
            if now["running"].as_bool() == Some(false) {
                if now["ok"].as_bool() != Some(true) {
                    return Err(ProError::BadRequest(now["summary"].as_str().unwrap_or("It stopped without saying why.").to_string()));
                }
                setup.brought = now["summary"].as_str().unwrap_or("").chars().take(900).collect();
                tracing::info!(tenant = %tenant.slug, "{}", setup.brought);
                setup.key = None;
                return Ok(());
            }
            let step: String = now["step"].as_str().unwrap_or("").chars().take(200).collect();
            if step != setup.note {
                setup.note = step;
                self.save(tenant, setup).await?;
            }
            if began.elapsed() > Duration::from_secs(3 * 3600) {
                return Err(ProError::Unavailable("It took longer than three hours, so it was stopped.".into()));
            }
        }
    }

    async fn command(&self, tenant: &Tenant, args: &[&str]) -> Result<()> {
        self.supervisor.command(tenant, args, Duration::from_secs(600)).await
    }
}

/// Put a demo back to its clean copy. Everything since is gone, which is the
/// point. The site is running again afterwards if it was before.
pub async fn reset(db: &Db, config: &Arc<Config>, supervisor: &Supervisor, tenant: &Tenant) -> Result<()> {
    let clean = clean_copy(config, &tenant.id);
    if !clean.exists() {
        return Err(ProError::NotFound("This site has no clean copy to go back to.".into()));
    }
    let was_running = supervisor.is_running(&tenant.id);
    let dir = config.tenant_dir(&tenant.id);
    // Its address and settings may have changed since the copy was made.
    let current = config_file::read(&dir, &config.tenants.env).await?;
    let _hold = supervisor.hold(&tenant.id).await;
    supervisor.stop(&tenant.id).await?;

    let aside = config.tenants_dir().join(format!(".resetting-{}", tenant.id));
    let _ = tokio::fs::remove_dir_all(&aside).await;
    tokio::fs::rename(&dir, &aside).await?;
    let put_back: Result<()> = async {
        crate::unpack(&clean, &dir).await?;
        let mut body = current;
        let dump = dir.join(crate::backup::SQL_DUMP);
        if dump.exists() {
            let store = config.tenant_store()?;
            crate::tenant_db::drop(&store, &tenant.id).await?;
            let creds = crate::tenant_db::create(&store, &tenant.id).await?;
            crate::backup::load_mysql(&creds, &dump).await?;
            tokio::fs::remove_file(&dump).await?;
            body["database"] = config_file::database_block(Some(&creds));
        }
        config_file::write(&dir, &config.tenants.env, &body).await
    }
    .await;
    if let Err(e) = put_back {
        // Better the demo as visitors left it than none at all.
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::rename(&aside, &dir).await?;
        return Err(e);
    }
    tokio::fs::remove_dir_all(&aside).await?;
    pro_db::tenants::set_reset_at(db, &tenant.id).await?;
    if was_running {
        supervisor.ensure_running(tenant).await?;
    }
    tracing::info!(tenant = %tenant.slug, "put back to its clean copy");
    Ok(())
}

#[cfg(test)]
pub(crate) fn tests_tenant() -> Tenant {
    serde_json::from_value(serde_json::json!({
        "id": "t1", "slug": "t1", "name": "T", "account_id": "a", "plan_slug": "starter", "status": "active", "port": 1,
        "period_start": "", "created_at": "", "updated_at": "", "last_request_at": null, "suspended_at": null, "suspended_reason": null,
        "delete_after": null, "storage_bytes": 0, "notes": null, "billing_mode": "subscription", "purpose": null,
        "complimentary_until": null, "always_on": false, "noindex": false, "labels": "", "theme": "", "setup": "{}",
        "reset_at": null, "support_until": null, "next_wake_at": null, "storage_warned": 0, "staging_of": null
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_goes_only_through_the_steps_it_needs() {
        let keys = |s: &Setup| s.steps().map(|(k, _)| *k).collect::<Vec<_>>();
        assert_eq!(keys(&Setup::default()), ["files", "start", "owner", "open"]);
        let demo = Setup { content: Content::ThemeDemo, keep_clean: true, ..Default::default() };
        assert_eq!(keys(&demo), ["files", "start", "owner", "content", "clean", "open"]);
        let copy = Setup { content: Content::Upload("x".into()), ..Default::default() };
        assert_eq!(keys(&copy), ["files", "start", "open"], "its own people are in it");
        let brought = Setup { content: Content::Bring(Bring::default()), ..Default::default() };
        assert_eq!(keys(&brought), ["files", "start", "owner", "bring", "open"]);
    }

    #[test]
    fn a_setup_survives_its_row_and_an_unknown_one_is_empty() {
        let s = Setup { content: Content::CopyOf("abc".into()), done: vec!["files".into()], ..Default::default() };
        let back: Setup = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.content, Content::CopyOf("abc".into()));
        assert!(back.is_done("files") && !back.is_done("start"));
        assert_eq!(serde_json::from_str::<Setup>("{}").unwrap().content, Content::Empty);
    }
}
