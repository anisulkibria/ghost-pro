//! Tenant snapshots.
//!
//! A tenant is one directory, so a backup is one archive — the database, the
//! uploads, the themes and the config, all from the same moment. That is the
//! payoff of the one-directory-per-tenant layout: there is no cross-referencing
//! to get wrong, and a restore on another machine is a copy and a start.
//!
//! The database is copied through SQLite's own backup path rather than by
//! reading the file, because a live SQLite database with WAL enabled is not a
//! single file: a plain copy of `vuuut.db` while the tenant is writing can
//! miss committed transactions that are still in `vuuut.db-wal`, producing an
//! archive that restores to a slightly older — or internally inconsistent —
//! database.
use pro_core::{ProError, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The tenant's SQLite file, relative to its directory: `vuuut.db`, or
/// `ghost.db` on a tenant created before the CMS renamed its database file.
pub fn db_path(tenant_dir: &Path) -> &'static str {
    const CURRENT: &str = "content/data/vuuut.db";
    const OLDER: &str = "content/data/ghost.db";
    if !tenant_dir.join(CURRENT).exists() && tenant_dir.join(OLDER).exists() { OLDER } else { CURRENT }
}

/// `?` on a zip call.
///
/// `zip`'s error type lives outside `pro-core`, which has no archive
/// dependency, so it is folded in here rather than given a `From` impl there.
/// A malformed archive is a bad request (an operator supplied it); a failure
/// while *writing* one is internal. Reading is the only case a caller can
/// cause, so that distinction is made at the two call sites that matter and
/// this is the generic fallback.
/// Where the database is in an archive of a site that keeps it on a server.
pub const SQL_DUMP: &str = "database.sql";

trait ZipExt<T> {
    fn zip_err(self) -> Result<T>;
}

impl<T> ZipExt<T> for zip::result::ZipResult<T> {
    fn zip_err(self) -> Result<T> {
        self.map_err(|e| ProError::Internal(format!("archive: {e}")))
    }
}

/// Paths inside a tenant directory that are never worth archiving.
///
/// The WAL and shared-memory files are deliberately excluded: the database is
/// archived as a consistent snapshot instead, and including a stale WAL
/// alongside it is how a restore ends up with a database that disagrees with
/// its own journal.
fn is_excluded(rel: &Path) -> bool {
    let s = rel.to_string_lossy();
    s.ends_with("-wal")
        || s.ends_with("-shm")
        || s.ends_with(".tmp")
        || s == ".vuuut.pid"
        || s.starts_with(".config.")
        // A nested archive would make each backup contain the last.
        || s.starts_with("backups/")
}

/// Write a snapshot of `tenant_dir` to `dest`.
///
/// `db_snapshot` is a consistent copy of the tenant's database, taken by
/// [`snapshot_database`]; it replaces whatever is on disk at
/// the tenant's database path (see [`db_path`]) inside the archive.
pub async fn pack(tenant_dir: &Path, dest: &Path, db_snapshot: Option<PathBuf>) -> Result<u64> {
    pack_with(tenant_dir, dest, db_snapshot, None).await
}

/// A site to take away: its content, a config for a server of one's own, and
/// a page that says what to do with it.
pub async fn pack_to_take_away(tenant_dir: &Path, dest: &Path, db_snapshot: Option<PathBuf>, url: &str) -> Result<u64> {
    let config = serde_json::to_vec_pretty(&crate::config_file::for_own_server(url))?;
    let on_mysql = db_snapshot.as_ref().is_some_and(|p| p.extension().is_some_and(|x| x == "sql"));
    let readme = read_me(url, on_mysql).into_bytes();
    pack_with(tenant_dir, dest, db_snapshot, Some(vec![("config.production.json", config), ("README.txt", readme)])).await
}

fn read_me(url: &str, on_mysql: bool) -> String {
    let name = url.split("://").nth(1).unwrap_or(url).split(['/', ':']).next().unwrap_or("example.com");
    let database = if on_mysql {
        "\nThe database is in database.sql, as this site kept it on a MySQL server. Make an\n\
         empty database, load the file into it, and put its address into\n\
         config.production.json:\n\n  \
         mysql -u USER -p DATABASE < database.sql\n\n  \
         \"database\": { \"client\": \"mysql\", \"connection\": { \"host\": \"127.0.0.1\",\n  \
         \"user\": \"USER\", \"password\": \"...\", \"database\": \"DATABASE\" } }\n"
    } else {
        ""
    };
    format!(
        "This is all of {url}: posts, members, settings, uploads and themes.\n\
         It runs on any server with Vuuut.\n\n\
         1. Install the vuuut program on the server. The guide is at\n   \
         https://vuuut.com/docs/\n\n\
         2. Unpack this archive into a folder of its own, and give it to the account\n   \
         that will run the site:\n\n     \
         sudo mkdir -p /var/www/{name}\n     \
         sudo unzip site.zip -d /var/www/{name}\n     \
         sudo useradd --system --shell /usr/sbin/nologin vuuut\n     \
         sudo chown -R vuuut:vuuut /var/www/{name}\n\n\
         3. Point the domain {name} at the server.\n\n\
         4. Check, install the service and start it:\n\n     \
         cd /var/www/{name}\n     \
         sudo -u vuuut VUUUT_ENV=production vuuut doctor\n     \
         sudo VUUUT_ENV=production vuuut systemd --user vuuut --write\n     \
         sudo systemctl enable --now vuuut\n\n\
         Everybody signs in with the email and password they have now, at\n\
         {url}/vuuut/\n{database}\n\
         To try it on your own computer first, change \"url\" in config.production.json to\n\
         http://localhost:1971, remove \"ssl\", and run in this folder:\n\n  \
         VUUUT_ENV=production vuuut\n\n\
         Email is set to send directly. Add your own mail server in the site's admin under\n\
         Settings, Email.\n"
    )
}

type Extra = Vec<(&'static str, Vec<u8>)>;

async fn pack_with(tenant_dir: &Path, dest: &Path, db_snapshot: Option<PathBuf>, instead: Option<Extra>) -> Result<u64> {
    let tenant_dir = tenant_dir.to_path_buf();
    let dest = dest.to_path_buf();
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    // Zipping a directory tree is blocking, CPU-bound work; on the async
    // runtime it would stall every other task on its thread.
    tokio::task::spawn_blocking(move || pack_blocking(&tenant_dir, &dest, db_snapshot.as_deref(), instead.as_ref()))
        .await
        .map_err(|e| ProError::internal(format!("backup task failed: {e}")))?
}

fn pack_blocking(tenant_dir: &Path, dest: &Path, db_snapshot: Option<&Path>, instead: Option<&Extra>) -> Result<u64> {
    let file = std::fs::File::create(dest)?;
    let mut zip = zip::ZipWriter::new(file);
    let options: zip::write::FileOptions<'_, ()> =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    let db_path = db_path(tenant_dir);

    for entry in walkdir::WalkDir::new(tenant_dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let Ok(rel) = entry.path().strip_prefix(tenant_dir) else { continue };
        if rel.as_os_str().is_empty() || is_excluded(rel) {
            continue;
        }
        let name = rel.to_string_lossy().replace('\\', "/");
        // To take away: only the content, and none of the site's own backups,
        // which are older copies of the same.
        if instead.is_some() && (!name.starts_with("content") || name.starts_with("content/backups")) {
            continue;
        }

        if entry.file_type().is_dir() {
            zip.add_directory(format!("{name}/"), options).zip_err()?;
        } else if entry.file_type().is_file() {
            // The live database file is replaced by the consistent snapshot.
            if db_snapshot.is_some() && name == db_path {
                continue;
            }
            zip.start_file(&name, options).zip_err()?;
            if rel.components().count() == 1 && name.starts_with("config.") && name.ends_with(".json") {
                let mut bytes = std::fs::read(entry.path())?;
                let mut config: serde_json::Value = serde_json::from_slice(&bytes)?;
                let managed = config.get_mut("hostSettings").and_then(serde_json::Value::as_object_mut)
                    .map(|host| {let mail=host.remove("managedMail").is_some(); let click=host.contains_key("click"); if click {host.insert("click".into(),serde_json::json!({"disabled":true}));} mail || click}).unwrap_or(false);
                // This block is inherited from the platform too; tenant-owned mail
                // lives in the tenant DB, never in this generated config.
                let inherited = config.as_object_mut().and_then(|c| c.remove("mail")).is_some();
                if managed || inherited { bytes = serde_json::to_vec_pretty(&config)?; }
                zip.write_all(&bytes)?;
            } else {
                // Copied, not read whole: a site can hold a film.
                std::io::copy(&mut std::fs::File::open(entry.path())?, &mut zip)?;
            }
        }
        // Symlinks are skipped rather than followed, so an archive cannot
        // reach outside the tenant's tree.
    }

    if let Some(snapshot) = db_snapshot {
        if snapshot.exists() {
            let name = if snapshot.extension().is_some_and(|x| x == "sql") { SQL_DUMP } else { db_path };
            zip.start_file(name, options.large_file(true)).zip_err()?;
            std::io::copy(&mut std::fs::File::open(snapshot)?, &mut zip)?;
        }
    }

    for (name, bytes) in instead.into_iter().flatten() {
        zip.start_file(*name, options).zip_err()?;
        zip.write_all(bytes)?;
    }

    let out = zip.finish().zip_err()?;
    Ok(out.metadata()?.len())
}

/// Copy a SQLite database that is in use to a file of its own.
///
/// `VACUUM INTO` rather than a file copy: a write in the middle of a copy
/// leaves a file that opens and is wrong.
pub async fn vacuum_into(db: &Path, into: &Path) -> Result<()> {
    if let Some(parent) = into.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    use sqlx::sqlite::SqliteConnectOptions;
    use std::str::FromStr;
    let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", db.display()))
        .map_err(|e| ProError::Db(e.to_string()))?
        // Read-only: a backup must never be able to modify the live site.
        .read_only(true);

    let pool = sqlx::SqlitePool::connect_with(opts)
        .await
        .map_err(|e| ProError::Db(format!("opening {} for backup: {e}", db.display())))?;

    let result = sqlx::query(&format!("VACUUM INTO '{}'", into.display().to_string().replace('\'', "''")))
        .execute(&pool)
        .await;
    pool.close().await;
    result.map_err(|e| ProError::Db(format!("snapshotting {}: {e}", db.display())))?;

    Ok(())
}

/// Put a few named files into an archive only this account can read. For the
/// platform's own backup, which has its keys in it.
pub async fn pack_files(files: Vec<(String, PathBuf)>, dest: &Path) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let dest = dest.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut zip = zip::ZipWriter::new(open.open(&dest)?);
        let options: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true);
        for (name, path) in files {
            zip.start_file(name, options).zip_err()?;
            std::io::copy(&mut std::fs::File::open(path)?, &mut zip)?;
        }
        Ok(zip.finish().zip_err()?.metadata()?.len())
    })
    .await
    .map_err(ProError::internal)?
}

/// Read an archive back from start to end. Every entry carries a checksum, so
/// this finds a file that was written badly now, and not on the day it is
/// needed.
pub async fn verify(archive: &Path) -> Result<()> {
    let archive = archive.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let bad = |e: String| ProError::Internal(format!("the backup cannot be read back: {e}"));
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive)?).map_err(|e| bad(e.to_string()))?;
        let mut has_database = false;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| bad(e.to_string()))?;
            let name = entry.name().to_string();
            has_database |= name == SQL_DUMP || (name.starts_with("content/data/") && name.ends_with(".db"));
            std::io::copy(&mut entry, &mut std::io::sink()).map_err(|e| bad(format!("{name}: {e}")))?;
        }
        if has_database { Ok(()) } else { Err(bad("it has no database in it".into())) }
    })
    .await
    .map_err(ProError::internal)?
}

/// A copy of a site's database on a MySQL server, as SQL.
///
/// With MySQL's own tool: it knows every type and every quoting rule of the
/// server it came with. `--single-transaction` reads the tables as they were
/// at one moment without stopping anybody writing to them.
pub async fn dump_mysql(connection: &serde_json::Value, into: &Path) -> Result<PathBuf> {
    let text = |k: &str| connection[k].as_str().unwrap_or_default().to_string();
    if let Some(parent) = into.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let out = tokio::process::Command::new("mysqldump")
        .args(["--single-transaction", "--skip-lock-tables", "--no-tablespaces", "--routines", "--triggers"])
        // About the server's own replication, and asking for it needs rights a
        // site does not have. “loose” as MariaDB's mysqldump does not know it.
        .arg("--loose-set-gtid-purged=OFF")
        .arg(format!("--host={}", text("host")))
        .arg(format!("--port={}", connection["port"].as_u64().unwrap_or(3306)))
        .arg(format!("--user={}", text("user")))
        .arg(format!("--result-file={}", into.display()))
        .arg(text("database"))
        // In the environment, where it is not on show in the process list.
        .env("MYSQL_PWD", text("password"))
        .output()
        .await
        .map_err(|e| ProError::Config(format!("mysqldump is needed to back up sites on MySQL: {e}")))?;
    if !out.status.success() {
        let _ = tokio::fs::remove_file(into).await;
        return Err(ProError::Db(format!(
            "mysqldump failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let raw = into.with_extension("raw.sql");
    tokio::fs::rename(into, &raw).await?;
    let made = make_loadable(&raw, into).await;
    let _ = tokio::fs::remove_file(&raw).await;
    made?;
    Ok(into.to_path_buf())
}

/// A line of a dump, made so that it loads.
///
/// Two things in it do not. It names the user each trigger was made by, who is
/// the site the dump came from, and a server refuses to make something in
/// another user's name. And a trigger that is a single statement is written
/// with the semicolon it was made with, which the server that wrote it then
/// calls a mistake.
///
/// Only lines that start as such a statement are looked at: whatever somebody
/// wrote in a post is inside an INSERT.
fn loadable(line: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let statement = [&b"/*!50003 CREATE"[..], b"/*!50013 DEFINER", b"/*!50020 CREATE", b"CREATE DEFINER"];
    if !statement.iter().any(|s| line.starts_with(s)) {
        return line.into();
    }
    let mut out = line.to_vec();
    if let Some(start) = out.windows(9).position(|w| w == b"DEFINER=`") {
        // `user`@`host`: up to and including the fourth backtick.
        if let Some(end) = out.iter().enumerate().skip(start).filter(|(_, b)| **b == b'`').map(|(n, _)| n).nth(3) {
            out.drain(start..=end);
        }
    }
    let mistake = b"; */;;";
    let ends = out.trim_ascii_end().len();
    if out[..ends].ends_with(mistake) {
        out.remove(ends - mistake.len());
    }
    out.into()
}

/// Write a dump again with [`loadable`] done to every line.
async fn make_loadable(dump: &Path, to: &Path) -> Result<()> {
    let (dump, to) = (dump.to_path_buf(), to.to_path_buf());
    tokio::task::spawn_blocking(move || {
        use std::io::{BufRead, Write};
        let mut from = std::io::BufReader::new(std::fs::File::open(dump)?);
        let mut out = std::io::BufWriter::new(std::fs::File::create(to)?);
        let mut line = Vec::new();
        while from.read_until(b'\n', &mut line)? > 0 {
            out.write_all(&loadable(&line))?;
            line.clear();
        }
        out.flush()?;
        Ok(())
    })
    .await
    .map_err(ProError::internal)?
}

/// Put a dump back into a site's database.
pub async fn load_mysql(creds: &crate::tenant_db::Credentials, dump: &Path) -> Result<()> {
    // Dumps made before they were put right on the way out are still around.
    let ready = dump.with_extension("load.sql");
    make_loadable(dump, &ready).await?;
    let loaded = run_mysql(creds, &ready).await;
    let _ = tokio::fs::remove_file(&ready).await;
    loaded
}

async fn run_mysql(creds: &crate::tenant_db::Credentials, dump: &Path) -> Result<()> {
    let out = tokio::process::Command::new("mysql")
        // Without this the client obeys commands of its own inside the file,
        // and one of them runs a program on this server.
        .arg("--binary-mode")
        .arg(format!("--host={}", creds.host))
        .arg(format!("--port={}", creds.port))
        .arg(format!("--user={}", creds.user))
        .arg(&creds.database)
        .env("MYSQL_PWD", &creds.password)
        .stdin(std::fs::File::open(dump)?)
        .output()
        .await
        .map_err(|e| ProError::Config(format!("the mysql client is needed to restore sites on MySQL: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(ProError::Db(format!("restoring the database failed: {}", String::from_utf8_lossy(&out.stderr).trim())))
    }
}

/// Copy a site's database to a file of its own, wherever it is kept.
///
/// `scratch` is without an extension: the kind of copy decides it.
pub async fn copy_database(tenant_dir: &Path, env: &str, scratch: &Path) -> Result<Option<PathBuf>> {
    let config = crate::config_file::read(tenant_dir, env).await.unwrap_or_default();
    if config["database"]["client"] == "mysql" {
        return dump_mysql(&config["database"]["connection"], &scratch.with_extension("sql")).await.map(Some);
    }
    snapshot_database(tenant_dir, &scratch.with_extension("db")).await
}

/// Take a consistent copy of a tenant's database.
///
/// Uses `VACUUM INTO`, which writes a complete, self-contained database while
/// readers and writers continue — the right tool here precisely because it
/// does not require stopping the tenant. The result has no WAL of its own, so
/// it restores cleanly.
pub async fn snapshot_database(tenant_dir: &Path, into: &Path) -> Result<Option<PathBuf>> {
    let db = tenant_dir.join(db_path(tenant_dir));
    if !db.exists() {
        return Ok(None);
    }
    if let Some(parent) = into.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // VACUUM INTO refuses to overwrite.
    if into.exists() {
        tokio::fs::remove_file(into).await?;
    }

    vacuum_into(&db, into).await?;
    Ok(Some(into.to_path_buf()))
}

/// What an archive somebody uploaded turns out to be.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Inside {
    /// Unpacked.
    pub bytes: u64,
    pub files: usize,
    /// Its database is SQL for a MySQL server.
    pub is_sql: bool,
    /// The address it had.
    pub url: String,
}

/// The most files an uploaded archive may have.
const MOST_FILES: usize = 200_000;

/// Look into an archive before believing it. It came from a stranger.
pub async fn look_inside(archive: &Path) -> Result<Inside> {
    let archive = archive.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let not = |why: &str| ProError::BadRequest(format!("This is not a backup of a Vuuut site: {why}."));
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive)?).map_err(|_| not("it is not a zip file"))?;
        if zip.len() > MOST_FILES {
            return Err(not("it has too many files"));
        }
        let mut inside = Inside { files: zip.len(), ..Default::default() };
        let mut has_database = false;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|_| not("a part of it cannot be read"))?;
            let name = entry.name().to_string();
            if entry.enclosed_name().is_none() {
                return Err(not("it has a file with an unsafe path"));
            }
            inside.bytes = inside.bytes.saturating_add(entry.size());
            if name.starts_with("content/data/") && name.ends_with(".db") {
                let mut head = [0u8; 16];
                use std::io::Read;
                has_database = entry.read_exact(&mut head).is_ok() && &head == b"SQLite format 3\0";
            } else if name == SQL_DUMP {
                (has_database, inside.is_sql) = (true, true);
            } else if name.starts_with("config.") && name.ends_with(".json") && entry.size() < 1_000_000 {
                let config: serde_json::Value = serde_json::from_reader(&mut entry).unwrap_or_default();
                inside.url = config["url"].as_str().unwrap_or("").chars().take(200).collect();
            }
        }
        if has_database { Ok(inside) } else { Err(not("there is no database in it")) }
    })
    .await
    .map_err(ProError::internal)?
}

/// Unpack an archive of a site, but only the site: its content and its
/// database. Whatever else is in it stays there, and so does everything past
/// `most` bytes, however small the archive claimed to be.
pub async fn unpack_content(archive: &Path, dest: &Path, most: u64) -> Result<()> {
    let (archive, dest) = (archive.to_path_buf(), dest.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive)?)
            .map_err(|e| ProError::BadRequest(format!("not a readable archive: {e}")))?;
        let mut left = most;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).zip_err()?;
            let Some(rel) = entry.enclosed_name() else {
                return Err(ProError::BadRequest("The archive has a file with an unsafe path.".into()));
            };
            if entry.is_dir() || !(rel.starts_with("content") || rel == Path::new(SQL_DUMP)) {
                continue;
            }
            let target = dest.join(&rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            use std::io::Read;
            let written = std::io::copy(&mut (&mut entry).take(left + 1), &mut std::fs::File::create(&target)?)?;
            if written > left {
                return Err(ProError::BadRequest("The site in this archive is larger than the plan allows.".into()));
            }
            left -= written;
        }
        Ok(())
    })
    .await
    .map_err(ProError::internal)?
}

/// Extract an archive into `dest`.
///
/// Every entry's path is checked before it is written. A zip file is attacker
/// -supplied data as soon as an operator can restore one that came from
/// somewhere else, and an entry named `../../etc/cron.d/x` would otherwise be
/// written exactly there. This is the Zip Slip check, and it is the reason
/// this function does not just call a library helper.
pub async fn unpack(archive: &Path, dest: &Path) -> Result<()> {
    let archive = archive.to_path_buf();
    let dest = dest.to_path_buf();
    tokio::fs::create_dir_all(&dest).await?;
    tokio::task::spawn_blocking(move || unpack_blocking(&archive, &dest))
        .await
        .map_err(|e| ProError::internal(format!("restore task failed: {e}")))?
}

fn unpack_blocking(archive: &Path, dest: &Path) -> Result<()> {
    let file = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| ProError::BadRequest(format!("not a readable archive: {e}")))?;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).zip_err()?;

        // `enclosed_name` returns None for anything that would escape the
        // destination — absolute paths, `..` components, Windows drive
        // prefixes. Refusing the whole restore is right: a archive containing
        // such an entry is not one to partially trust.
        let Some(rel) = entry.enclosed_name() else {
            return Err(ProError::BadRequest(format!(
                "archive contains an unsafe path ({}) and was not restored",
                entry.name()
            )));
        };
        let target = dest.join(&rel);

        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&target)?;
        std::io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_loads_whoever_made_its_triggers() {
        let said = |l: &str| String::from_utf8(loadable(l.as_bytes()).into_owned()).unwrap();
        assert_eq!(
            said("/*!50003 CREATE*/ /*!50017 DEFINER=`vuuut_a`@`%`*/ /*!50003 TRIGGER `t` BEFORE INSERT ON `x` FOR EACH ROW BEGIN\n"),
            "/*!50003 CREATE*/ /*!50017 */ /*!50003 TRIGGER `t` BEFORE INSERT ON `x` FOR EACH ROW BEGIN\n"
        );
        assert_eq!(said("CREATE DEFINER=`a`@`%` PROCEDURE `p`()\n"), "CREATE  PROCEDURE `p`()\n");
        assert_eq!(
            said("/*!50003 CREATE*/ /*!50017 DEFINER=`a`@`%`*/ /*!50003 TRIGGER `s` BEFORE INSERT ON `l` FOR EACH ROW SET NEW.s = 1; */;;\n"),
            "/*!50003 CREATE*/ /*!50017 */ /*!50003 TRIGGER `s` BEFORE INSERT ON `l` FOR EACH ROW SET NEW.s = 1 */;;\n"
        );
        let post = "INSERT INTO `posts` VALUES ('CREATE DEFINER=`a`@`%`');\n";
        assert_eq!(said(post), post, "what people wrote is left alone");
    }

    async fn sample_tenant() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pro-bk-{}", pro_core::ids::object_id()));
        tokio::fs::create_dir_all(dir.join("content/data")).await.unwrap();
        tokio::fs::create_dir_all(dir.join("content/images/2026/01")).await.unwrap();
        tokio::fs::write(dir.join("config.production.json"), r#"{"url":"https://a.example"}"#)
            .await
            .unwrap();
        tokio::fs::write(dir.join("content/images/2026/01/pic.jpg"), vec![7u8; 500])
            .await
            .unwrap();
        tokio::fs::write(dir.join("content/data/vuuut.db"), vec![1u8; 100]).await.unwrap();
        // Journal files that must not be archived.
        tokio::fs::write(dir.join("content/data/vuuut.db-wal"), vec![2u8; 50]).await.unwrap();
        tokio::fs::write(dir.join("content/data/vuuut.db-shm"), vec![3u8; 50]).await.unwrap();
        dir
    }

    fn names(archive: &Path) -> Vec<String> {
        let f = std::fs::File::open(archive).unwrap();
        let mut zip = zip::ZipArchive::new(f).unwrap();
        (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().to_string())
            .filter(|n| !n.ends_with('/'))
            .collect()
    }

    #[tokio::test]
    async fn packs_a_tenant_and_restores_it() {
        let dir = sample_tenant().await;
        let archive = dir.with_extension("zip");

        let size = pack(&dir, &archive, None).await.unwrap();
        assert!(size > 0);

        let restored = dir.with_file_name("restored");
        unpack(&archive, &restored).await.unwrap();

        assert_eq!(
            tokio::fs::read_to_string(restored.join("config.production.json")).await.unwrap(),
            r#"{"url":"https://a.example"}"#
        );
        assert_eq!(
            tokio::fs::read(restored.join("content/images/2026/01/pic.jpg")).await.unwrap().len(),
            500
        );

        tokio::fs::remove_dir_all(&dir).await.unwrap();
        tokio::fs::remove_dir_all(&restored).await.unwrap();
        tokio::fs::remove_file(&archive).await.unwrap();
    }

    /// A stale WAL beside a snapshot is how a restore ends up with a database
    /// that disagrees with its own journal.
    #[tokio::test]
    async fn excludes_journal_files() {
        let dir = sample_tenant().await;
        let archive = dir.with_extension("zip");
        pack(&dir, &archive, None).await.unwrap();

        let entries = names(&archive);
        assert!(entries.iter().any(|n| n == "content/data/vuuut.db"));
        assert!(!entries.iter().any(|n| n.ends_with("-wal")), "got {entries:?}");
        assert!(!entries.iter().any(|n| n.ends_with("-shm")));

        tokio::fs::remove_dir_all(&dir).await.unwrap();
        tokio::fs::remove_file(&archive).await.unwrap();
    }

    /// Backups must not nest, or each one contains the last.
    #[tokio::test]
    async fn excludes_nested_backups() {
        let dir = sample_tenant().await;
        tokio::fs::create_dir_all(dir.join("backups")).await.unwrap();
        tokio::fs::write(dir.join("backups/old.zip"), vec![0u8; 10]).await.unwrap();

        let archive = dir.with_extension("zip");
        pack(&dir, &archive, None).await.unwrap();
        assert!(!names(&archive).iter().any(|n| n.starts_with("backups/")));

        tokio::fs::remove_dir_all(&dir).await.unwrap();
        tokio::fs::remove_file(&archive).await.unwrap();
    }

    /// The database snapshot replaces the live file, so the archive holds one
    /// consistent copy rather than two disagreeing ones.
    #[tokio::test]
    async fn a_snapshot_replaces_the_live_database() {
        let dir = sample_tenant().await;
        let snapshot = dir.with_file_name("snap.db");
        tokio::fs::write(&snapshot, vec![9u8; 777]).await.unwrap();

        let archive = dir.with_extension("zip");
        pack(&dir, &archive, Some(snapshot.clone())).await.unwrap();

        let restored = dir.with_file_name("restored2");
        unpack(&archive, &restored).await.unwrap();
        let db = tokio::fs::read(restored.join("content/data/vuuut.db")).await.unwrap();
        assert_eq!(db.len(), 777, "the snapshot, not the live file");
        assert_eq!(db[0], 9);

        tokio::fs::remove_dir_all(&dir).await.unwrap();
        tokio::fs::remove_dir_all(&restored).await.unwrap();
        tokio::fs::remove_file(&archive).await.unwrap();
        tokio::fs::remove_file(&snapshot).await.unwrap();
    }

    /// VACUUM INTO against a real database, which is what makes a snapshot
    /// consistent without stopping the tenant.
    #[tokio::test]
    async fn snapshots_a_live_database_consistently() {
        let dir = std::env::temp_dir().join(format!("pro-vac-{}", pro_core::ids::object_id()));
        tokio::fs::create_dir_all(dir.join("content/data")).await.unwrap();
        let db_path = dir.join("content/data/vuuut.db");

        // Build a real database with WAL on, as a tenant's would be.
        use sqlx::sqlite::SqliteConnectOptions;
        use std::str::FromStr;
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))
            .unwrap()
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
        sqlx::query("CREATE TABLE posts (id TEXT PRIMARY KEY, title TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO posts VALUES ('1', 'Hello')").execute(&pool).await.unwrap();

        // Snapshot while the pool is still open — the realistic case.
        let into = dir.join("snapshot.db");
        let taken = snapshot_database(&dir, &into).await.unwrap().expect("a database exists");
        assert!(taken.exists());

        // The snapshot is a complete database holding the committed row.
        let check = sqlx::SqlitePool::connect(&format!("sqlite://{}", into.display()))
            .await
            .unwrap();
        let title: String = sqlx::query_scalar("SELECT title FROM posts WHERE id = '1'")
            .fetch_one(&check)
            .await
            .unwrap();
        assert_eq!(title, "Hello");

        check.close().await;
        pool.close().await;
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    async fn no_database_means_no_snapshot() {
        let dir = std::env::temp_dir().join(format!("pro-nodb-{}", pro_core::ids::object_id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        assert!(snapshot_database(&dir, &dir.join("s.db")).await.unwrap().is_none());
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    /// Zip Slip: an archive entry that climbs out of the destination must be
    /// refused outright, not written.
    #[tokio::test]
    async fn refuses_an_archive_that_escapes_its_destination() {
        let base = std::env::temp_dir().join(format!("pro-slip-{}", pro_core::ids::object_id()));
        tokio::fs::create_dir_all(&base).await.unwrap();
        let archive = base.join("evil.zip");

        {
            let f = std::fs::File::create(&archive).unwrap();
            let mut zip = zip::ZipWriter::new(f);
            let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();
            // Written with the raw name so the traversal survives into the file.
            zip.start_file("../../escaped.txt", opts).unwrap();
            zip.write_all(b"pwned").unwrap();
            zip.finish().unwrap();
        }

        let dest = base.join("dest");
        let err = unpack(&archive, &dest).await.unwrap_err();
        assert_eq!(err.status(), 400);
        assert!(err.to_string().contains("unsafe path"), "got {err}");
        assert!(!base.join("escaped.txt").exists(), "nothing was written outside");

        tokio::fs::remove_dir_all(&base).await.unwrap();
    }

    #[tokio::test]
    async fn refuses_a_file_that_is_not_an_archive() {
        let base = std::env::temp_dir().join(format!("pro-bad-{}", pro_core::ids::object_id()));
        tokio::fs::create_dir_all(&base).await.unwrap();
        let not_zip = base.join("not.zip");
        tokio::fs::write(&not_zip, b"this is not a zip file").await.unwrap();

        let err = unpack(&not_zip, &base.join("dest")).await.unwrap_err();
        assert_eq!(err.status(), 400);
        tokio::fs::remove_dir_all(&base).await.unwrap();
    }

    #[tokio::test]
    async fn downloadable_backups_omit_platform_mail_credentials() {
        let dir = sample_tenant().await;
        let config = serde_json::json!({"url":"https://a.example", "mail":{"options":{"auth":{"pass":"inherited-secret"}}}, "hostSettings":{"limits":{"staff":{"max":2}}, "managedMail":{"ses_smtp_pass":"platform-secret", "mailgun_api_key":"platform-key"}, "click":{"integrationKey":"native-website-secret"}}});
        tokio::fs::write(dir.join("config.production.json"), config.to_string()).await.unwrap();
        let archive = dir.with_extension("zip");
        pack(&dir, &archive, None).await.unwrap();
        let restored = dir.with_extension("restored");
        unpack(&archive, &restored).await.unwrap();
        let raw = tokio::fs::read_to_string(restored.join("config.production.json")).await.unwrap();
        assert!(!raw.contains("platform-secret"));
        assert!(!raw.contains("native-website-secret"));
        assert!(!raw.contains("platform-key"));
        assert!(!raw.contains("inherited-secret"));
        let config: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(config["hostSettings"]["limits"]["staff"]["max"], 2);
        tokio::fs::remove_dir_all(dir).await.unwrap();
        tokio::fs::remove_dir_all(restored).await.unwrap();
        tokio::fs::remove_file(archive).await.unwrap();
    }


    #[tokio::test]
    async fn a_site_to_take_away_has_nothing_of_ours_in_it() {
        let dir = sample_tenant().await;
        tokio::fs::write(dir.join("config.production.json"), r#"{"url":"https://a.example","mail":{"options":{"auth":{"pass":"ours"}}},"hostSettings":{"limits":{}}}"#).await.unwrap();
        tokio::fs::create_dir_all(dir.join("content/backups")).await.unwrap();
        tokio::fs::write(dir.join("content/backups/old.zip"), "old").await.unwrap();
        tokio::fs::write(dir.join(".vuuut.pid"), "1").await.unwrap();
        let archive = dir.with_extension("away.zip");
        pack_to_take_away(&dir, &archive, None, "https://a.example").await.unwrap();
        let mut entries = names(&archive);
        entries.sort();
        assert_eq!(entries, ["README.txt", "config.production.json", "content/data/vuuut.db", "content/images/2026/01/pic.jpg"]);
        let out = dir.with_extension("out");
        unpack(&archive, &out).await.unwrap();
        let config = tokio::fs::read_to_string(out.join("config.production.json")).await.unwrap();
        assert!(config.contains("https://a.example") && !config.contains("ours") && !config.contains("hostSettings"), "{config}");
        assert!(tokio::fs::read_to_string(out.join("README.txt")).await.unwrap().contains("sudo mkdir -p /var/www/a.example"));
        for d in [&dir, &out] { tokio::fs::remove_dir_all(d).await.unwrap(); }
        tokio::fs::remove_file(&archive).await.unwrap();
    }

    /// An uploaded archive is looked at first, and only the site comes out.
    #[tokio::test]
    async fn an_upload_is_checked_and_kept_to_its_size() {
        let dir = sample_tenant().await;
        let archive = dir.with_extension("up.zip");
        pack(&dir, &archive, None).await.unwrap();
        assert!(look_inside(&archive).await.unwrap_err().to_string().contains("no database"), "bytes that are not SQLite");
        let mut db = b"SQLite format 3\0".to_vec();
        db.extend([0u8; 100]);
        tokio::fs::write(dir.join("content/data/vuuut.db"), db).await.unwrap();
        pack(&dir, &archive, None).await.unwrap();
        let inside = look_inside(&archive).await.unwrap();
        assert_eq!((inside.url.as_str(), inside.is_sql), ("https://a.example", false));
        assert!(inside.bytes > 600);

        let out = dir.with_extension("out");
        assert!(unpack_content(&archive, &out, 300).await.is_err(), "larger than allowed");
        unpack_content(&archive, &out, 10_000).await.unwrap();
        assert!(out.join("content/images/2026/01/pic.jpg").exists());
        assert!(!out.join("config.production.json").exists(), "the platform writes that itself");
        tokio::fs::write(&archive, "hello").await.unwrap();
        assert!(look_inside(&archive).await.is_err());
        for d in [&dir, &out] { let _ = tokio::fs::remove_dir_all(d).await; }
        let _ = tokio::fs::remove_file(&archive).await;
    }

    #[tokio::test]
    async fn an_older_tenant_is_backed_up_from_its_ghost_db() {
        let dir = std::env::temp_dir().join(format!("pro-bk-{}", pro_core::ids::object_id()));
        tokio::fs::create_dir_all(dir.join("content/data")).await.unwrap();
        assert_eq!(db_path(&dir), "content/data/vuuut.db");
        tokio::fs::write(dir.join("content/data/ghost.db"), vec![1u8; 10]).await.unwrap();
        assert_eq!(db_path(&dir), "content/data/ghost.db");
        tokio::fs::write(dir.join("content/data/vuuut.db"), vec![1u8; 10]).await.unwrap();
        assert_eq!(db_path(&dir), "content/data/vuuut.db");
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
