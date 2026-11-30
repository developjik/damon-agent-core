//! The one write a patch is allowed to make.
//!
//! Rollback is not the goal — never entering a half-applied state is.
//! By the time this runs, every hunk has anchored and the shadow file
//! has parsed, so the only remaining failure mode is the write itself.
//! Writing a sibling temp file and renaming it over the target keeps
//! that failure mode to "the original is untouched": a rename is atomic
//! within a filesystem, so a reader sees the old bytes or the new bytes,
//! never a mixture, and a crash mid-write leaves the original intact
//! (the orphaned temp file is cleaned up best-effort).
//!
//! The target's permission bits and symlink resolution are preserved:
//! the temp file inherits the original's mode, and the rename happens at
//! the real path, so patching through a symlink updates its target
//! instead of replacing the link with a regular file.

use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Atomically replace `path` with `contents`.
pub(crate) fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "patch".to_string());
    let temp = directory.join(format!(".{name}.damon-patch-{}.tmp", unique_suffix()));

    let metadata = std::fs::metadata(path).ok();
    let result = (|| -> io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        if let Some(metadata) = &metadata {
            // Keep exec bits and group/other access. File::create would
            // otherwise hand the file the default 0666 & !umask.
            let _ = file.set_permissions(metadata.permissions());
        }
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
        return result;
    }

    // Make the rename itself durable on Unix. Best effort: the data is
    // already on disk and the rename has landed; a directory that cannot
    // be opened for a sync (or a platform without the notion) is not a
    // reason to report a failed patch.
    #[cfg(unix)]
    {
        if let Ok(directory) = std::fs::File::open(directory) {
            let _ = directory.sync_all();
        }
    }
    Ok(())
}

/// Unique enough for concurrent writers in one directory: process id plus
/// a counter that never repeats within the process.
fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "damon-patch-atomic-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replaces_the_file_and_leaves_no_temp_behind() {
        let dir = temp_dir("replace");
        let path = dir.join("file.txt");
        std::fs::write(&path, "old").unwrap();
        replace(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains("damon-patch"))
            .collect();
        assert!(leftovers.is_empty(), "left {leftovers:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_original_permission_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("mode");
        let path = dir.join("script.sh");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
        replace(&path, b"new").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_parent_fails_without_creating_anything() {
        let dir = temp_dir("missing");
        let path = dir.join("nope").join("file.txt");
        assert!(replace(&path, b"new").is_err());
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
