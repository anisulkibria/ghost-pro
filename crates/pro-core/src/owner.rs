//! Whose files are whose.
//!
//! With `tenants.isolation = "systemd"` every site runs as a user of its own,
//! and the agent, which is root, writes into its folder: a restored backup, a
//! theme, a new config. What root makes belongs to root, and the site could
//! not write to it. So whatever is put in a folder is given to the folder's
//! owner afterwards. Anywhere else than as root all of this does nothing.
use std::io;
use std::os::unix::fs::{lchown, MetadataExt};
use std::path::Path;

pub fn is_root() -> bool {
    // The owner of a file this process just made says who it is, without
    // calling into libc.
    static ROOT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ROOT.get_or_init(|| {
        let probe = std::env::temp_dir().join(format!(".vuuut-pro-{}-{}", std::process::id(), crate::ids::object_id()));
        let root = std::fs::write(&probe, "").and_then(|_| std::fs::metadata(&probe)).is_ok_and(|m| m.uid() == 0);
        let _ = std::fs::remove_file(&probe);
        root
    })
}

/// Give everything at `path` to a user and group. Links are not followed: one
/// that points out of a site's folder must not hand over what it points at.
pub fn give(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.uid() != uid || meta.gid() != gid {
        lchown(path, Some(uid), Some(gid))?;
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            give(&entry?.path(), uid, gid)?;
        }
    }
    Ok(())
}

/// Give what was just written at `path` to whoever `folder` belongs to.
pub fn settle(path: &Path, folder: &Path) {
    if !is_root() || !path.exists() {
        return;
    }
    let done = std::fs::metadata(folder).and_then(|m| give(path, m.uid(), m.gid()));
    if let Err(e) = done {
        tracing::error!("could not give {} to its owner: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn giving_what_is_ones_own_already_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("pro-owner-{}", crate::ids::object_id()));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/c"), "x").unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("a/link")).unwrap();
        let m = std::fs::metadata(&dir).unwrap();
        give(&dir, m.uid(), m.gid()).unwrap();
        settle(&dir.join("a"), &dir);
        assert_eq!(std::fs::read_to_string(dir.join("a/b/c")).unwrap(), "x");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
