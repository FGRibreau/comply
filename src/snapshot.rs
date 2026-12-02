//! A git mode judges a commit or the index.
//! When the disk differs, comply judges a temporary copy.
//! Paths stay those of the repository.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wait_timeout::ChildExt;

use crate::cli::ScanMode;
use crate::diagnostic::Diagnostic;

/// Deadline of each git or tar call.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);

/// Largest tracked content a snapshot copies: 4 GiB.
const MAX_SNAPSHOT_BYTES: u64 = 4 << 30;

/// Most tracked files a snapshot copies.
const MAX_SNAPSHOT_FILES: u64 = 200_000;

/// Untracked directories the tooling reads.
/// They are linked from the disk, never copied.
const LINKED_DIRS: &[&str] = &["node_modules"];

/// Start of a snapshot directory name.
/// The pid and its start time follow.
const PREFIX: &str = "comply-snapshot-";

/// Start time written when `ps` cannot tell it.
const UNKNOWN_START: &str = "unknown";

/// The live snapshot and the repository it stands for.
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

struct Active {
    top: PathBuf,
    root: PathBuf,
}

/// A snapshot comply refuses or cannot build.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error(
        "--fix rewrites files on disk, but the disk differs from the {what} judged: \
         {remedy}, or drop --fix"
    )]
    FixNeedsDisk {
        what: &'static str,
        remedy: &'static str,
    },

    #[error(
        "the {what} holds {bytes} bytes of tracked files, over the {}-byte snapshot limit.\n\
         Make the disk match the {what}, and comply judges the disk without a copy",
        MAX_SNAPSHOT_BYTES
    )]
    TooLarge { what: &'static str, bytes: u64 },

    #[error(
        "the {what} holds {files} tracked files, over the {}-file snapshot limit.\n\
         Make the disk match the {what}, and comply judges the disk without a copy",
        MAX_SNAPSHOT_FILES
    )]
    TooMany { what: &'static str, files: u64 },

    #[error("{what} did not finish within {} s", GIT_TIMEOUT.as_secs())]
    TimedOut { what: &'static str },
}

/// Count and size of the tracked files a snapshot copies.
#[derive(Debug, Default, PartialEq)]
struct Tracked {
    files: u64,
    bytes: u64,
}

impl FromIterator<u64> for Tracked {
    /// One file per size.
    fn from_iter<I: IntoIterator<Item = u64>>(sizes: I) -> Self {
        sizes.into_iter().fold(Self::default(), |sum, size| Self {
            files: sum.files.saturating_add(1),
            bytes: sum.bytes.saturating_add(size),
        })
    }
}

impl Tracked {
    /// Refuse a copy over either limit.
    fn within_limits(&self, what: &'static str) -> Result<(), SnapshotError> {
        if self.files > MAX_SNAPSHOT_FILES {
            return Err(SnapshotError::TooMany {
                what,
                files: self.files,
            });
        }
        if self.bytes > MAX_SNAPSHOT_BYTES {
            return Err(SnapshotError::TooLarge {
                what,
                bytes: self.bytes,
            });
        }
        Ok(())
    }
}

/// The content a git mode judges.
pub enum Target {
    /// `--staged`.
    Index,
    /// `--last-commit`, `--commit`, and the end of `--range`.
    Commit(String),
}

impl Target {
    fn of(mode: &ScanMode) -> Option<Self> {
        match mode {
            ScanMode::All(_) | ScanMode::WorkingTree => None,
            ScanMode::Staged => Some(Self::Index),
            ScanMode::LastCommit => Some(Self::Commit("HEAD".to_owned())),
            ScanMode::Commit(sha) | ScanMode::Range(_, sha) => Some(Self::Commit(sha.clone())),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Commit(_) => "commit",
        }
    }

    /// True when the tracked tree on disk holds this content.
    fn on_disk(&self) -> Result<bool> {
        match self {
            Self::Index => same(&[]),
            Self::Commit(sha) => Ok(same(&[sha])? && same(&["--cached", sha])?),
        }
    }

    /// The tracked files this content holds.
    fn tracked(&self, top: &Path) -> Result<Tracked> {
        match self {
            Self::Index => index_tracked(top),
            Self::Commit(sha) => {
                let listing = run(
                    git_in(top).args(["ls-tree", "-r", "-l", "-z", sha]),
                    "git ls-tree",
                )?;
                // The size is the fourth field before the tab.
                Ok(records(&listing)
                    .filter_map(|record| record.split(|b| *b == b'\t').next())
                    .filter_map(|head| std::str::from_utf8(head).ok())
                    .filter_map(|head| head.split_whitespace().nth(3))
                    .filter_map(|size| size.parse::<u64>().ok())
                    .collect())
            }
        }
    }

    /// Write this content under `root`, each file dated now.
    /// Cargo then rebuilds it, never trusting an older build.
    fn extract(&self, top: &Path, root: &Path) -> Result<()> {
        match self {
            Self::Index => {
                let mut prefix = std::ffi::OsString::from("--prefix=");
                prefix.push(root.join(""));
                run(
                    git_in(top).args(["checkout-index", "--all"]).arg(prefix),
                    "git checkout-index",
                )?;
            }
            Self::Commit(sha) => {
                let mut archive = git_in(top)
                    .args(["archive", "--format=tar", sha])
                    .stdout(Stdio::piped())
                    .spawn()
                    .context("failed to start git archive")?;
                let tarball = archive
                    .stdout
                    .take()
                    .context("git archive gave no output pipe")?;
                let mut tar = Command::new("tar");
                tar.args(["-x", "-m", "-f", "-", "-C"])
                    .arg(root)
                    .stdin(tarball);
                let extracted = run(&mut tar, "tar -x");
                let status = archive
                    .wait_timeout(GIT_TIMEOUT)
                    .context("failed to wait for git archive")?;
                extracted?;
                let Some(status) = status else {
                    archive.kill().context("failed to stop git archive")?;
                    return Err(SnapshotError::TimedOut {
                        what: "git archive",
                    }
                    .into());
                };
                if !status.success() {
                    bail!(
                        "git archive {sha} failed (exit {})",
                        status.code().unwrap_or(-1)
                    );
                }
            }
        }
        Ok(())
    }
}

/// The content `mode` judges, unless the disk holds it.
pub fn off_disk(mode: &ScanMode) -> Result<Option<Target>> {
    let Some(target) = Target::of(mode) else {
        return Ok(None);
    };
    Ok((!target.on_disk()?).then_some(target))
}

impl Target {
    /// `--fix` edits the disk, which does not hold this content.
    pub fn fix_refused(&self) -> SnapshotError {
        let remedy = match self {
            Self::Index => "stage your changes",
            Self::Commit(_) => "make the disk and the index match the commit",
        };
        SnapshotError::FixNeedsDisk {
            what: self.name(),
            remedy,
        }
    }
}

/// A temporary tree holding what a git mode judges.
/// The working directory stays inside until `Drop`.
pub struct Snapshot {
    previous_cwd: PathBuf,
    top: PathBuf,
    root: PathBuf,
    // `_dir` drops last, once `Drop::drop` left the tree.
    _dir: tempfile::TempDir,
}

impl Snapshot {
    /// Extract `target`, then move the working directory inside.
    pub fn enter(target: &Target) -> Result<Self> {
        let previous_cwd =
            std::env::current_dir().context("failed to resolve the working directory")?;
        let top = toplevel()?;
        let inside = previous_cwd
            .canonicalize()
            .context("failed to resolve the working directory")?
            .strip_prefix(&top)
            .context("the working directory is outside the repository")?
            .to_path_buf();

        target.tracked(&top)?.within_limits(target.name())?;
        let snapshots_dir = std::env::temp_dir();
        let pid = std::process::id().to_string();
        let start = started(&pid).unwrap_or_else(|| UNKNOWN_START.to_owned());
        let dir = tempfile::Builder::new()
            .prefix(&format!("{PREFIX}{pid}-{start}-"))
            .tempdir_in(&snapshots_dir)
            .context("failed to create the snapshot directory")?;
        sweep_stale(&snapshots_dir, dir.path());
        let root = dir
            .path()
            .canonicalize()
            .context("failed to resolve the snapshot directory")?;
        target.extract(&top, &root)?;
        link_dependencies(&top, &root)?;
        // Root markers stop here, and git fails instead of searching.
        // Its `gitdir` leads nowhere.
        std::fs::write(root.join(".git"), "gitdir: .no-repository\n")
            .context("failed to mark the snapshot root")?;
        let cwd = root.join(&inside);
        std::fs::create_dir_all(&cwd)
            .context("failed to create the working directory in the snapshot")?;
        std::env::set_current_dir(&cwd).context("failed to enter the snapshot")?;
        if let Ok(mut active) = ACTIVE.lock() {
            *active = Some(Active {
                top: top.clone(),
                root: root.clone(),
            });
        }
        Ok(Self {
            previous_cwd,
            top,
            root,
            _dir: dir,
        })
    }

    /// Point findings at the repository, not at the snapshot.
    pub fn restore_paths(&self, diagnostics: &mut [Diagnostic]) {
        for diagnostic in diagnostics {
            if let Ok(rest) = diagnostic.path.strip_prefix(&self.root) {
                diagnostic.path = Arc::from(self.top.join(rest));
            }
        }
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE.lock() {
            *active = None;
        }
        if let Err(e) = std::env::set_current_dir(&self.previous_cwd) {
            eprintln!("comply: could not leave the snapshot: {e}");
        }
    }
}

/// The file comply judged for a repository path.
/// Outside a snapshot, the path itself.
pub fn judged(path: &Path) -> PathBuf {
    let Ok(active) = ACTIVE.lock() else {
        return path.to_path_buf();
    };
    active
        .as_ref()
        .and_then(|Active { top, root }| Some(root.join(path.strip_prefix(top).ok()?)))
        .unwrap_or_else(|| path.to_path_buf())
}

/// The repository a live snapshot stands for.
pub fn repository() -> Option<PathBuf> {
    ACTIVE
        .lock()
        .ok()?
        .as_ref()
        .map(|active| active.top.clone())
}

/// The snapshot root, when `dir` lies inside a live snapshot.
pub fn root_of(dir: &Path) -> Option<PathBuf> {
    let root = ACTIVE.lock().ok()?.as_ref()?.root.clone();
    dir.canonicalize().ok()?.starts_with(&root).then_some(root)
}

/// The cargo target of a snapshot workspace, kept between runs.
/// `None` outside a snapshot.
pub fn cargo_target_dir(workspace: &Path) -> Option<PathBuf> {
    let active = ACTIVE.lock().ok()?;
    let Active { top, root } = active.as_ref()?;
    let base = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let relative = workspace
                .canonicalize()
                .ok()?
                .strip_prefix(root)
                .ok()?
                .to_path_buf();
            top.join(relative).join("target")
        }
    };
    Some(base.join("comply-snapshot"))
}

/// True when `git diff --quiet <args>` finds no difference.
fn same(args: &[&str]) -> Result<bool> {
    let mut cmd = Command::new("git");
    cmd.args(["diff", "--quiet", "--no-ext-diff"]).args(args);
    let output = bounded(&mut cmd, "git diff --quiet")?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => bail!(
            "git diff --quiet {args:?} failed (exit {}): {}",
            code.unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

fn toplevel() -> Result<PathBuf> {
    let out = run(
        Command::new("git").args(["rev-parse", "--show-toplevel"]),
        "git rev-parse",
    )?;
    let top = std::str::from_utf8(&out).context("the repository path is not UTF-8")?;
    PathBuf::from(top.trim_end())
        .canonicalize()
        .context("failed to resolve the repository root")
}

fn git_in(top: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(top);
    cmd
}

/// The NUL-separated records of a `-z` listing.
fn records(listing: &[u8]) -> impl Iterator<Item = &[u8]> {
    listing
        .split(|b| *b == 0)
        .filter(|record| !record.is_empty())
}

/// The blobs the index lists.
fn index_tracked(top: &Path) -> Result<Tracked> {
    let listing = run(
        git_in(top).args(["ls-files", "--stage", "-z"]),
        "git ls-files",
    )?;
    // The object is the second field.
    let objects: String = records(&listing)
        .filter_map(|record| record.split(|b| *b == b' ').nth(1))
        .filter_map(|object| std::str::from_utf8(object).ok())
        .map(|object| format!("{object}\n"))
        .collect();
    let mut child = git_in(top)
        .args(["cat-file", "--batch-check=%(objectsize)"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start git cat-file")?;
    let mut stdin = child
        .stdin
        .take()
        .context("git cat-file gave no input pipe")?;
    // A thread writes, so a full output pipe cannot block.
    let writer = std::thread::spawn(move || stdin.write_all(objects.as_bytes()));
    let output =
        crate::oxlint::drain_and_wait(child, GIT_TIMEOUT)?.ok_or(SnapshotError::TimedOut {
            what: "git cat-file",
        })?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("the git cat-file writer panicked"))?
        .context("failed to list the index objects to git cat-file")?;
    // A submodule entry prints `missing`: it is not counted.
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|size| size.parse::<u64>().ok())
        .collect())
}

/// Link each untracked `LINKED_DIRS` directory into the snapshot.
fn link_dependencies(top: &Path, root: &Path) -> Result<()> {
    let listing = run(
        git_in(top).args(["ls-files", "--others", "--directory", "-z"]),
        "git ls-files",
    )?;
    for entry in records(&listing).filter_map(|entry| std::str::from_utf8(entry).ok()) {
        let relative = Path::new(entry.trim_end_matches('/'));
        let listed = relative
            .file_name()
            .is_some_and(|name| LINKED_DIRS.iter().any(|dir| name == *dir));
        let link = root.join(relative);
        // The judged content may already hold that path.
        let free = link.symlink_metadata().is_err();
        let linkable = free && link.parent().is_some_and(Path::is_dir);
        if listed && linkable {
            symlink_dir(&top.join(relative), &link).with_context(|| {
                format!("failed to link {} into the snapshot", relative.display())
            })?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(original, link)
}

#[cfg(windows)]
fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(original, link)
}

/// Remove the snapshots left by processes that are gone.
/// A signal skips `Drop`. The next run cleans up.
fn sweep_stale(snapshots_dir: &Path, own: &Path) {
    let Ok(entries) = std::fs::read_dir(snapshots_dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if !is_stale(&path, own) {
            continue;
        }
        if let Err(e) = std::fs::remove_dir_all(&path) {
            eprintln!(
                "comply: could not remove the stale snapshot {}: {e}",
                path.display()
            );
        }
    }
}

/// True for a snapshot of ours whose process is gone.
/// A live pid with another start time was reused.
fn is_stale(path: &Path, own: &Path) -> bool {
    let rest = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(PREFIX));
    let fields: Vec<&str> = rest
        .map(|rest| rest.split('-').collect())
        .unwrap_or_default();
    // Older names hold no start time.
    let (pid, start) = match fields.as_slice() {
        [pid, start, _] => (*pid, Some(*start)),
        [pid, _] => (*pid, None),
        _ => return false,
    };
    // Another user's snapshot is not ours to remove.
    let ours = path != own && same_owner(path, own);
    ours && (!alive(pid) || start.is_some_and(|start| reused(pid, start)))
}

/// True when `pid` runs, but did not start at `start`.
/// An unknown start time is never a reuse.
fn reused(pid: &str, start: &str) -> bool {
    start != UNKNOWN_START && started(pid).is_some_and(|now| now != start)
}

/// When process `pid` started, as a file name token.
/// `None` when `ps` cannot tell.
fn started(pid: &str) -> Option<String> {
    let mut cmd = Command::new("ps");
    // A fixed locale and time zone keep the text stable.
    cmd.args(["-o", "lstart=", "-p", pid])
        .env("LC_ALL", "C")
        .env("TZ", "UTC");
    let output = bounded(&mut cmd, "ps").ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let token: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (output.status.success() && !token.is_empty()).then_some(token)
}

#[cfg(unix)]
fn same_owner(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (a.symlink_metadata(), b.symlink_metadata()) {
        (Ok(a), Ok(b)) => a.uid() == b.uid(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_owner(_: &Path, _: &Path) -> bool {
    true
}

/// True when process `pid` runs, or cannot be checked.
fn alive(pid: &str) -> bool {
    let mut cmd = Command::new("kill");
    cmd.args(["-0", pid]);
    bounded(&mut cmd, "kill -0").map_or(true, |output| output.status.success())
}

/// Run `cmd` within `GIT_TIMEOUT`, whatever its exit status.
fn bounded(cmd: &mut Command, label: &'static str) -> Result<Output> {
    bounded_within(cmd, label, GIT_TIMEOUT)
}

/// Run `cmd` within `timeout`, whatever its exit status.
fn bounded_within(cmd: &mut Command, label: &'static str, timeout: Duration) -> Result<Output> {
    let child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to start {label}"))?;
    crate::oxlint::drain_and_wait(child, timeout)?
        .ok_or_else(|| SnapshotError::TimedOut { what: label }.into())
}

/// Run `cmd` within `GIT_TIMEOUT`, failing on a non-zero exit.
fn run(cmd: &mut Command, label: &'static str) -> Result<Vec<u8>> {
    let output = bounded(cmd, label)?;
    if !output.status.success() {
        bail!(
            "{label} failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_size_counts_one_file() {
        let tracked: Tracked = [3, 4].into_iter().collect();
        assert_eq!(tracked, Tracked { files: 2, bytes: 7 });
    }

    #[test]
    fn a_copy_at_both_limits_is_allowed() {
        let tracked = Tracked {
            files: MAX_SNAPSHOT_FILES,
            bytes: MAX_SNAPSHOT_BYTES,
        };
        assert!(tracked.within_limits("index").is_ok());
    }

    #[test]
    fn one_file_over_the_limit_is_refused() {
        let tracked = Tracked {
            files: MAX_SNAPSHOT_FILES + 1,
            bytes: 0,
        };
        let Err(error) = tracked.within_limits("index") else {
            panic!("{} files were allowed", tracked.files);
        };
        let message = error.to_string();
        assert!(message.contains("200001 tracked files"), "{message}");
        assert!(
            message.contains("Make the disk match the index"),
            "{message}"
        );
    }

    #[test]
    fn one_byte_over_the_limit_is_refused() {
        let tracked = Tracked {
            files: 1,
            bytes: MAX_SNAPSHOT_BYTES + 1,
        };
        let verdict = tracked.within_limits("commit");
        let refused = matches!(verdict, Err(SnapshotError::TooLarge { what: "commit", .. }));
        assert!(refused, "{verdict:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_call_past_its_deadline_is_stopped() {
        let clock = std::time::Instant::now();
        let mut sleep = Command::new("sleep");
        sleep.arg("5");
        let Err(error) = bounded_within(&mut sleep, "sleep", Duration::from_millis(100)) else {
            panic!("sleep 5 finished within 100 ms");
        };
        assert!(
            clock.elapsed() < Duration::from_secs(4),
            "{:?}",
            clock.elapsed()
        );
        let timed_out = matches!(
            error.downcast_ref::<SnapshotError>(),
            Some(SnapshotError::TimedOut { what: "sleep" })
        );
        assert!(timed_out, "{error}");
    }
}
