//! Keeping site logs from filling the disk.
//!
//! A site writes to its log through a handle it was given when it started, so
//! the file cannot simply be renamed: the site would go on writing to the
//! renamed one. The contents are copied out and the file emptied in place
//! instead. The handle appends, so the next line starts at the beginning.
//! A line written between the copy and the emptying is lost, which is a fair
//! price for not restarting a site to tidy its log.
use std::io;
use std::path::{Path, PathBuf};

/// A log this big is put away.
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
/// How many old ones are kept, `site.log.1` being the newest.
pub const KEEP: u32 = 3;

fn numbered(path: &Path, n: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

/// Put away every `.log` in `dir` that has grown past `max`. Returns how many.
pub fn rotate_all(dir: &Path, max: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut done = 0;
    for path in entries.filter_map(|e| e.ok()).map(|e| e.path()) {
        if path.extension().is_some_and(|x| x == "log")
            && std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > max)
        {
            match rotate(&path) {
                Ok(()) => done += 1,
                Err(e) => tracing::warn!("could not rotate {}: {e}", path.display()),
            }
        }
    }
    done
}

fn rotate(path: &Path) -> io::Result<()> {
    for n in (1..KEEP).rev() {
        let from = numbered(path, n);
        if from.exists() {
            std::fs::rename(&from, numbered(path, n + 1))?;
        }
    }
    std::fs::copy(path, numbered(path, 1))?;
    std::fs::OpenOptions::new().write(true).open(path)?.set_len(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_big_log_is_put_away_while_it_is_being_written() {
        let dir = std::env::temp_dir().join(format!("pro-logs-{}", pro_core::ids::object_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("alice.log");
        // The handle a running site holds.
        let mut site =
            std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
        std::fs::write(dir.join("small.log"), "quiet").unwrap();

        for round in 1..=5 {
            writeln!(site, "round {round} {}", "x".repeat(200)).unwrap();
            assert_eq!(rotate_all(&dir, 100), 1, "only the big one");
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        }
        writeln!(site, "after").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");

        let read = |n| std::fs::read_to_string(numbered(&path, n));
        assert!(read(1).unwrap().starts_with("round 5"));
        assert!(read(3).unwrap().starts_with("round 3"));
        assert!(read(4).is_err(), "no more than {KEEP} are kept");
        assert_eq!(std::fs::read_to_string(dir.join("small.log")).unwrap(), "quiet");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
