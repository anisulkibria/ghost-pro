//! The themes this platform can put on a site.
//!
//! The files are folders in `paths.themeSource`. What a theme is called, what
//! it is for and what it costs come from the CMS's own catalogue (`vuuut
//! theme-catalog`), so the platform has no second list to keep in step.
use pro_core::{Config, ProError, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// Its folder, and its name everywhere else.
    pub slug: String,
    pub name: String,
    /// “Eyewear store”.
    pub kind: String,
    /// In dollars; `Some(0)` is free, `None` is not in the catalogue.
    pub price: Option<i64>,
    pub version: String,
    pub has_demo: bool,
    /// The folder itself, wherever a link to it leads.
    pub dir: PathBuf,
}

impl Theme {
    pub fn is_free(&self) -> bool {
        self.price == Some(0)
    }

    /// Its picture, if it ships one.
    pub fn screenshot(&self, mobile: bool) -> Option<PathBuf> {
        let name = if mobile { "mobile" } else { "desktop" };
        ["webp", "png", "jpg"]
            .iter()
            .flat_map(|ext| {
                [
                    self.dir.join(format!("assets/screenshots/{name}.{ext}")),
                    self.dir.join(format!("assets/screenshot-{name}.{ext}")),
                ]
            })
            .find(|p| p.is_file())
    }
}

/// A theme's folder name is used in paths and on a command line, so it has to
/// be a plain one.
pub fn is_plain_name(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && !slug.starts_with('-')
        && slug.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

type Catalog = HashMap<String, (String, String, i64)>;

/// Ask the CMS for its catalogue. Remembered until the binary changes. Empty
/// when it is a version that cannot say.
async fn catalog(binary: &Path) -> Catalog {
    static KNOWN: Mutex<Option<(PathBuf, SystemTime, Catalog)>> = Mutex::new(None);
    let made = std::fs::metadata(binary).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    if let Some((path, at, catalog)) = &*KNOWN.lock().unwrap_or_else(|p| p.into_inner()) {
        if path == binary && *at == made {
            return catalog.clone();
        }
    }
    let run = tokio::process::Command::new(binary).arg("theme-catalog").kill_on_drop(true).output();
    let out = match tokio::time::timeout(std::time::Duration::from_secs(20), run).await {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    };
    let found: Catalog = serde_json::from_str::<Value>(out.trim())
        .ok()
        .and_then(|v| v["themes"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|t| {
            Some((
                t["slug"].as_str()?.to_string(),
                (t["name"].as_str()?.to_string(), t["kind"].as_str()?.to_string(), t["price"].as_i64()?),
            ))
        })
        .collect();
    *KNOWN.lock().unwrap_or_else(|p| p.into_inner()) = Some((binary.to_path_buf(), made, found.clone()));
    found
}

/// Every theme in the library, by name.
pub async fn themes(config: &Config, binary: &Path) -> Vec<Theme> {
    let Some(source) = config.theme_source_path() else { return Vec::new() };
    let catalog = catalog(binary).await;
    let mut out: Vec<Theme> = std::fs::read_dir(&source)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let slug = entry.file_name().to_string_lossy().into_owned();
            // Resolved, because a theme may be a link to its own repository.
            let dir = entry.path().canonicalize().ok()?;
            if !is_plain_name(&slug) || !dir.join("package.json").is_file() {
                return None;
            }
            let package: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).ok()?).ok()?;
            let known = catalog.get(&slug);
            Some(Theme {
                name: known.map(|k| k.0.clone()).unwrap_or_else(|| title(&slug)),
                kind: known.map(|k| k.1.clone()).unwrap_or_default(),
                price: known.map(|k| k.2),
                version: package["version"].as_str().unwrap_or("").to_string(),
                has_demo: dir.join("demo").is_dir(),
                slug,
                dir,
            })
        })
        .collect();
    out.sort_by_key(|t| t.name.to_lowercase());
    out
}

pub async fn theme(config: &Config, binary: &Path, slug: &str) -> Result<Theme> {
    themes(config, binary)
        .await
        .into_iter()
        .find(|t| t.slug == slug)
        .ok_or_else(|| ProError::NotFound(format!("There is no theme called “{slug}” in the library.")))
}

fn title(slug: &str) -> String {
    slug.split(['-', '_'])
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Copy a theme into a site, replacing the one of the same name.
///
/// Every site has its own copy: the CMS writes into a theme's folder, and one
/// site's change must not show up on another. Nothing a repository keeps for
/// itself goes along.
pub async fn install(theme: &Theme, site_dir: &Path) -> Result<()> {
    let (from, to) = (theme.dir.clone(), site_dir.join("content/themes").join(&theme.slug));
    tokio::task::spawn_blocking(move || {
        if to.exists() {
            std::fs::remove_dir_all(&to)?;
        }
        let walk = walkdir::WalkDir::new(&from).follow_links(false).into_iter().filter_entry(|e| {
            !matches!(e.file_name().to_str(), Some(".git" | "node_modules" | ".DS_Store" | "zip"))
        });
        for entry in walk.filter_map(|e| e.ok()) {
            let Ok(rel) = entry.path().strip_prefix(&from) else { continue };
            let target = to.join(rel);
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&target)?;
            } else if entry.file_type().is_file() {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(entry.path(), &target)?;
            }
        }
        if let Some(site) = to.ancestors().nth(3) {
            pro_core::owner::settle(&to, site);
        }
        Ok(())
    })
    .await
    .map_err(ProError::internal)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_linked_theme_is_copied_whole_and_without_its_repository() {
        let base = std::env::temp_dir().join(format!("pro-lib-{}", pro_core::ids::object_id()));
        let repo = base.join("repo/halogen");
        for (path, body) in [
            ("package.json", r#"{"name":"halogen","version":"1.2.0"}"#),
            ("demo/halogen.json", "{}"),
            ("assets/screenshots/desktop.webp", "x"),
            (".git/config", "secret"),
            ("partials/a.hbs", "a"),
        ] {
            std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
            std::fs::write(repo.join(path), body).unwrap();
        }
        let source = base.join("themes");
        std::fs::create_dir_all(source.join("not-a-theme")).unwrap();
        std::os::unix::fs::symlink(&repo, source.join("halogen")).unwrap();

        let config: Config = serde_json::from_value(serde_json::json!({
            "url": "http://pro.localhost:8080", "subdomainBase": "localhost",
            "paths": {"themeSource": source.to_str().unwrap()},
        }))
        .unwrap();
        let all = themes(&config, Path::new("/bin/echo")).await;
        assert_eq!(all.len(), 1);
        let t = &all[0];
        assert_eq!((t.name.as_str(), t.version.as_str(), t.has_demo, t.price), ("Halogen", "1.2.0", true, None));
        assert!(!t.is_free(), "a theme nobody priced is not given away");
        assert!(t.screenshot(false).is_some() && t.screenshot(true).is_none());

        let site = base.join("site");
        install(t, &site).await.unwrap();
        let there = site.join("content/themes/halogen");
        assert!(there.join("partials/a.hbs").exists());
        assert!(!there.join(".git").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn only_plain_names_reach_a_path_or_a_command() {
        assert!(is_plain_name("lingua-atlas"));
        for bad in ["", "..", "a/b", "--x", "a b", "é"] {
            assert!(!is_plain_name(bad), "{bad}");
        }
    }
}
