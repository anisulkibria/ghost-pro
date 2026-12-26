//! Putting an archive back over a site that is up: a restore, or a staging
//! copy going live.
//!
//! Nothing is overwritten. What is there is moved aside, what is in the
//! archive takes its place, the site is started, and only when it answers is
//! the old part thrown away. If anything goes wrong on the way, everything
//! moves back and the site is as it was.
use crate::{backup, config_file};
use pro_core::{Config, ProError, Result, Tenant};
use pro_supervisor::Supervisor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    Everything,
    /// Posts, members, orders and settings.
    Database,
    /// Uploads, themes and routes.
    Files,
    /// One theme's files, and the site wears it.
    Theme(String),
}

impl What {
    pub fn parse(key: &str, theme: &str) -> Option<Self> {
        Some(match key {
            "everything" => What::Everything,
            "database" => What::Database,
            "files" => What::Files,
            "theme" if crate::library::is_plain_name(theme) => What::Theme(theme.into()),
            _ => return None,
        })
    }

    fn has_database(&self) -> bool {
        matches!(self, What::Everything | What::Database)
    }
}

/// Folders of `content` that are neither uploads nor the site's own to move:
/// the database, and backups the site made of itself.
const NOT_FILES: [&str; 2] = ["data", "backups"];

/// What was moved, so that it can be moved back.
struct Moves {
    aside: PathBuf,
    done: Vec<(PathBuf, PathBuf)>,
}

impl Moves {
    async fn rename(&mut self, from: PathBuf, to: PathBuf) -> Result<()> {
        if let Some(parent) = to.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::rename(&from, &to).await?;
        self.done.push((from, to));
        Ok(())
    }

    /// Put `new` where `old` is. Either may be missing: a folder the archive
    /// does not have goes away, as it was not there then.
    async fn swap(&mut self, old: PathBuf, new: PathBuf, name: &str) -> Result<()> {
        if old.exists() {
            let aside = self.aside.join(name);
            self.rename(old.clone(), aside).await?;
        }
        if new.exists() {
            self.rename(new, old).await?;
        }
        Ok(())
    }

    async fn undo(&mut self) {
        while let Some((from, to)) = self.done.pop() {
            if let Err(e) = tokio::fs::rename(&to, &from).await {
                tracing::error!("could not move {} back to {}: {e}", to.display(), from.display());
            }
        }
    }
}

/// Put `what` of the archive over the site.
///
/// The site keeps its address, plan and sign-in to the database server: those
/// are this platform's, and may have changed since the archive was made.
pub async fn put_over(config: &Arc<Config>, supervisor: &Supervisor, tenant: &Tenant, archive: &Path, what: &What) -> Result<()> {
    let dir = config.tenant_dir(&tenant.id);
    let env = &config.tenants.env;
    let current = config_file::read(&dir, env).await?;
    let incoming = config.tenants_dir().join(format!(".incoming-{}", tenant.id));
    let aside = config.tenants_dir().join(format!(".before-{}", tenant.id));
    for left_over in [&incoming, &aside] {
        let _ = tokio::fs::remove_dir_all(left_over).await;
    }
    let unpacked = backup::unpack(archive, &incoming).await;
    // Nobody starts the site while half of it is somewhere else.
    let _hold = supervisor.hold(&tenant.id).await;
    let was_running = supervisor.is_running(&tenant.id);
    let mut moves = Moves { aside: aside.clone(), done: Vec::new() };
    let result: Result<()> = async {
        unpacked?;
        supervisor.stop(&tenant.id).await?;
        exchange(config, tenant, &current, &dir, &incoming, what, &mut moves).await?;
        pro_core::owner::settle(&dir, &dir);
        if let What::Theme(name) = what {
            supervisor.command(tenant, &["use-theme", "--theme", name], std::time::Duration::from_secs(120)).await?;
        }
        // Started whether or not it was running: this is how it is known to
        // work, and an older database is brought up to date by it.
        supervisor.ensure_running(tenant).await.map(|_| ())
    }
    .await;
    match &result {
        Ok(()) => {
            tracing::info!(tenant = %tenant.slug, "put back over the site: {what:?}");
        }
        Err(e) => {
            tracing::error!(tenant = %tenant.slug, "putting back failed, the site stays as it was: {e}");
            let _ = supervisor.stop(&tenant.id).await;
            moves.undo().await;
            // A MySQL site has its old rows in a dump beside the old files.
            let dump = aside.join(backup::SQL_DUMP);
            if dump.exists() {
                if let Err(e) = replace_mysql(config, tenant, &dir, &dump).await {
                    tracing::error!(tenant = %tenant.slug, "its database could not be put back: {e}. The dump is at {}", dump.display());
                    return result;
                }
            }
            let _ = config_file::write(&dir, env, &config_file::with_database(current, &dir, env).await).await;
            pro_core::owner::settle(&dir, &dir);
            if was_running {
                let _ = supervisor.ensure_running(tenant).await;
            }
        }
    }
    let _ = tokio::fs::remove_dir_all(&incoming).await;
    let _ = tokio::fs::remove_dir_all(&aside).await;
    result
}

async fn exchange(
    config: &Arc<Config>,
    tenant: &Tenant,
    current: &serde_json::Value,
    dir: &Path,
    incoming: &Path,
    what: &What,
    moves: &mut Moves,
) -> Result<()> {
    let (content, new) = (dir.join("content"), incoming.join("content"));
    if what.has_database() {
        let dump = incoming.join(backup::SQL_DUMP);
        let on_server = current["database"]["client"] == "mysql";
        match (dump.exists(), on_server) {
            (true, true) => {
                tokio::fs::create_dir_all(&moves.aside).await?;
                backup::dump_mysql(&current["database"]["connection"], &moves.aside.join(backup::SQL_DUMP)).await?;
                replace_mysql(config, tenant, dir, &dump).await?;
            }
            (false, false) => {
                let from = incoming.join(backup::db_path(incoming));
                if !from.exists() {
                    return Err(ProError::BadRequest("There is no database in that backup.".into()));
                }
                let file = current["database"]["connection"]["filename"].as_str().unwrap_or(backup::db_path(dir));
                // The journal belongs to the old file. Left there, it would
                // be applied to the new one.
                for end in ["-wal", "-shm"] {
                    moves.swap(dir.join(format!("{file}{end}")), PathBuf::from("/nonexistent"), &format!("db{end}")).await?;
                }
                moves.swap(dir.join(file), from, "db").await?;
            }
            _ => return Err(ProError::BadRequest("That backup keeps its database in another way than this site (SQLite against MySQL).".into())),
        }
    }
    match what {
        What::Everything | What::Files => {
            let mut names: Vec<String> = Vec::new();
            for folder in [&content, &new] {
                for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !NOT_FILES.contains(&name.as_str()) && !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
            for name in names {
                moves.swap(content.join(&name), new.join(&name), &format!("content/{name}")).await?;
            }
        }
        What::Theme(name) => {
            let from = new.join("themes").join(name);
            if !from.exists() {
                return Err(ProError::BadRequest(format!("The theme {name} is not in there.")));
            }
            moves.swap(content.join("themes").join(name), from, &format!("theme-{name}")).await?;
        }
        What::Database => {}
    }
    Ok(())
}

/// Empty a site's MySQL database and fill it from a dump. The site gets a new
/// password for it, which goes into its config.
async fn replace_mysql(config: &Arc<Config>, tenant: &Tenant, dir: &Path, dump: &Path) -> Result<()> {
    let store = config.tenant_store()?;
    crate::tenant_db::drop(&store, &tenant.id).await?;
    let creds = crate::tenant_db::create(&store, &tenant.id).await?;
    config_file::update(dir, &config.tenants.env, |body| {
        body["database"] = config_file::database_block(Some(&creds));
    })
    .await?;
    backup::load_mysql(&creds, dump).await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn site(base: &Path, name: &str) -> PathBuf {
        let dir = base.join(name);
        for (path, body) in [
            ("content/images/a.jpg", format!("{name} a")),
            ("content/themes/plain/index.hbs", format!("{name} theme")),
            ("content/backups/own.zip", format!("{name} own backup")),
            ("content/data/vuuut.db", format!("{name} database")),
            ("config.production.json", r#"{"url":"https://a","database":{"client":"sqlite3","connection":{"filename":"content/data/vuuut.db"}}}"#.into()),
        ] {
            tokio::fs::create_dir_all(dir.join(path).parent().unwrap()).await.unwrap();
            tokio::fs::write(dir.join(path), body).await.unwrap();
        }
        dir
    }

    fn read(dir: &Path, path: &str) -> String {
        std::fs::read_to_string(dir.join(path)).unwrap_or_default()
    }

    /// Every part goes where it belongs, nothing else moves, and undoing it
    /// leaves the site exactly as it was.
    #[tokio::test]
    async fn each_part_is_exchanged_and_can_be_put_back() {
        let base = std::env::temp_dir().join(format!("pro-put-{}", pro_core::ids::object_id()));
        let config: Arc<Config> = Arc::new(serde_json::from_value(serde_json::json!({"url": "http://p.localhost", "subdomainBase": "localhost"})).unwrap());
        let tenant = crate::build::tests_tenant();
        for (what, image, theme, database) in [
            (What::Everything, "then", "then", "then"),
            (What::Database, "now", "now", "then"),
            (What::Files, "then", "then", "now"),
            (What::Theme("plain".into()), "now", "then", "now"),
        ] {
            let _ = tokio::fs::remove_dir_all(&base).await;
            let (dir, incoming) = (site(&base, "now").await, site(&base, "then").await);
            tokio::fs::write(dir.join("content/images/new.jpg"), "new").await.unwrap();
            tokio::fs::write(dir.join("content/data/vuuut.db-wal"), "journal").await.unwrap();
            let current = config_file::read(&dir, "production").await.unwrap();
            let mut moves = Moves { aside: base.join("aside"), done: Vec::new() };
            exchange(&config, &tenant, &current, &dir, &incoming, &what, &mut moves).await.unwrap();
            assert_eq!(read(&dir, "content/images/a.jpg"), format!("{image} a"), "{what:?}");
            assert_eq!(read(&dir, "content/themes/plain/index.hbs"), format!("{theme} theme"), "{what:?}");
            assert_eq!(read(&dir, "content/data/vuuut.db"), format!("{database} database"), "{what:?}");
            assert_eq!(read(&dir, "content/backups/own.zip"), "now own backup", "{what:?}");
            assert_eq!(dir.join("content/images/new.jpg").exists(), image == "now", "{what:?}");
            assert_eq!(dir.join("content/data/vuuut.db-wal").exists(), database == "now", "{what:?}");

            moves.undo().await;
            for (path, want) in [("content/images/a.jpg", "now a"), ("content/images/new.jpg", "new"), ("content/data/vuuut.db", "now database"), ("content/data/vuuut.db-wal", "journal"), ("content/themes/plain/index.hbs", "now theme")] {
                assert_eq!(read(&dir, path), want, "{what:?} undone: {path}");
            }
        }
        let _ = tokio::fs::remove_dir_all(&base).await;
    }
}
