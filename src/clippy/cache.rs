//! comply's private cache, and the purge of its unused entries.
//!
//! A run writing an entry holds the cache's lock shared.
//! Only a run holding it alone purges.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::toolchain::ToolchainError;

/// How long a run waits for another run's purge.
const CACHE_LOCK_WAIT: Duration = Duration::from_secs(10);

/// How long an entry no run uses stays cached.
const KEPT_UNUSED: Duration = Duration::from_secs(30 * 24 * 3600);

/// Locks `cache` for one run, purging it first when idle.
/// Only an exclusive lock purges; a busy cache skips it.
/// The shared lock returned keeps `dir` until dropped.
pub(super) fn lock_cache(
    cache: &Path,
    dir: &Path,
) -> Result<Option<std::fs::File>, ToolchainError> {
    let path = cache.join(".lock");
    let unusable = |err: &dyn std::fmt::Display| ToolchainError::Unusable {
        what: format!(
            "comply could not lock {}: {err}",
            crate::output::path_line(&path)
        ),
    };
    std::fs::create_dir_all(cache).map_err(|err| unusable(&err))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|err| unusable(&err))?;
    match lock.try_lock() {
        Ok(()) => {
            purge_unused(cache, dir);
            lock.unlock().map_err(|err| unusable(&err))?;
        }
        Err(std::fs::TryLockError::Error(err)) if is_lock_unsupported(&err) => {
            return Ok(run_unlocked(&path, &err));
        }
        Err(_) => {
            // A busy cache skips the purge; the loop waits.
        }
    }
    let started = Instant::now();
    loop {
        match lock.try_lock_shared() {
            Ok(()) => return Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) if started.elapsed() < CACHE_LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(unusable(&format_args!(
                    "another comply run held it past {} s. Wait for that run, \
                     or point XDG_CACHE_HOME at a local disk",
                    CACHE_LOCK_WAIT.as_secs()
                )));
            }
            Err(std::fs::TryLockError::Error(err)) if is_lock_unsupported(&err) => {
                return Ok(run_unlocked(&path, &err));
            }
            Err(std::fs::TryLockError::Error(err)) => return Err(unusable(&err)),
        }
    }
}

/// Whether `err` says the file system has no file locks.
/// Some NFS, SMB, FUSE or 9p mounts lack them.
pub(super) fn is_lock_unsupported(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    let codes = [libc::ENOLCK, libc::ENOTSUP, libc::EOPNOTSUPP];
    #[cfg(not(unix))]
    let codes: [i32; 0] = [];
    err.kind() == std::io::ErrorKind::Unsupported
        || err.raw_os_error().is_some_and(|code| codes.contains(&code))
}

/// Warns once that the cache runs unlocked.
/// Grants no lock.
fn run_unlocked(path: &Path, err: &std::io::Error) -> Option<std::fs::File> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        crate::output::warn(&format!(
            "{} cannot be locked ({err}). comply runs without the lock and \
             purges nothing from its cache. Point XDG_CACHE_HOME at a local disk",
            crate::output::path_line(path)
        ));
    });
    None
}

/// Removes the directories in `cache` no run used lately.
/// `dir`, the one of this run, stays.
/// A failed removal is retried on the next run.
/// Each run checks them all.
fn purge_unused(cache: &Path, dir: &Path) {
    let Ok(entries) = std::fs::read_dir(cache) else {
        return;
    };
    for entry in entries.flatten() {
        let is_unused = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|used| used.elapsed().ok())
            .is_some_and(|idle| idle > KEPT_UNUSED);
        let is_removable = entry.path() != dir && entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_unused && is_removable {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// A per-user cache, not the temp dir.
/// macOS purges `$TMPDIR` after a few idle days.
/// A shared `/tmp` path is predictable to other users.
/// A relative path is refused.
pub(super) fn user_cache_dir() -> Result<PathBuf, ToolchainError> {
    let absolute = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    };
    if let Some(dir) = absolute("XDG_CACHE_HOME") {
        return Ok(dir);
    }
    match absolute("HOME") {
        Some(home) if cfg!(target_os = "macos") => Ok(home.join("Library/Caches")),
        Some(home) => Ok(home.join(".cache")),
        None => Err(ToolchainError::Unusable {
            what: "neither XDG_CACHE_HOME nor HOME is an absolute path, so comply has no \
                   private cache for the clippy.toml and unit records it writes. Set HOME"
                .to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A mount without locks runs unlocked; other failures refuse.
    #[test]
    fn only_a_file_system_without_locks_runs_unlocked() {
        use std::io::{Error, ErrorKind};
        assert!(is_lock_unsupported(&Error::from(ErrorKind::Unsupported)));
        #[cfg(unix)]
        assert!(is_lock_unsupported(&Error::from_raw_os_error(libc::ENOLCK)));
        let denied = Error::from(ErrorKind::PermissionDenied);
        assert!(!is_lock_unsupported(&denied));
    }
}
