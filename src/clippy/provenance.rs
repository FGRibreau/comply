//! Which copy built each unit of a shared cargo target.
//!
//! Two copies share their members' units there.
//! A fresh unit may replay the other copy's findings.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::TryLockError;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::schema::CargoMessage;
use crate::output::path_line;
use crate::toolchain::ToolchainError;

/// The record's file, in the target's `comply` directory.
const RECORD: &str = "units.json";
/// The largest record comply reads.
const RECORD_BYTES: u64 = 8 * 1024 * 1024;
/// How many unit files the record keeps.
const RECORD_UNITS: usize = 50_000;
/// How long `cargo clean` may run.
const CLEAN_TIMEOUT: Duration = Duration::from_secs(600);

/// One unit file, as a comply pass left it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    /// The workspace root that pass judged.
    root: String,
    /// The file's mtime then, in nanoseconds since the epoch.
    modified: u64,
}

/// A shared target's units, and the roots that wrote them.
/// Its lock keeps other comply runs out until [`Provenance::save`].
pub(super) struct Provenance {
    /// `None` on a file system without locks: nothing is vouched.
    lock: Option<std::fs::File>,
    target: PathBuf,
    root: String,
    units: BTreeMap<String, Unit>,
    /// The unit files this run wrote or vouched for.
    noted: BTreeSet<String>,
    /// The packages comply had cargo rebuild.
    rebuilt: BTreeSet<String>,
}

impl Provenance {
    /// Starts tracking `root`'s units in the build directory `target`.
    /// A target inside `root` is its own, without a record.
    pub(super) fn open(root: &Path, target: &Path) -> Result<Option<Self>> {
        let record = target.join("comply").join(RECORD);
        if target.starts_with(root) && !record.exists() {
            return Ok(None);
        }
        let lock = lock(&target.join("comply"))?;
        let units = if lock.is_some() {
            read_record(&record)
        } else {
            BTreeMap::new()
        };
        Ok(Some(Self {
            lock,
            target: target.to_path_buf(),
            root: root.to_string_lossy().into_owned(),
            units,
            noted: BTreeSet::new(),
            rebuilt: BTreeSet::new(),
        }))
    }

    /// Runs `pass`, rebuilding fresh units this root did not write.
    /// Cargo removes them first, then the pass runs once more.
    pub(super) fn pass(
        &mut self,
        manifest: &Path,
        pass: impl Fn() -> Result<Output>,
    ) -> Result<Output> {
        let output = pass()?;
        let foreign = self.unvouched(&output.stdout);
        if foreign.is_empty() {
            self.note(&output.stdout);
            return Ok(output);
        }
        clean(manifest, &foreign)?;
        self.rebuilt.extend(foreign);
        let output = pass()?;
        if !self.unvouched(&output.stdout).is_empty() {
            return Err(ToolchainError::Unusable {
                what: format!(
                    "another cargo run rewrote crates of {} in the shared cargo target {} \
                     while comply judged them. Run comply again",
                    path_line(manifest),
                    path_line(&self.target)
                ),
            }
            .into());
        }
        self.note(&output.stdout);
        Ok(output)
    }

    /// Path packages of `stdout` with an unvouched fresh unit.
    fn unvouched(&self, stdout: &[u8]) -> BTreeSet<String> {
        local_artifacts(stdout)
            .filter(|artifact| artifact.fresh != Some(false))
            .filter(|artifact| !artifact.filenames.iter().all(|file| self.vouches(file)))
            .filter_map(|artifact| artifact.package_id)
            .collect()
    }

    /// Whether a pass of this root last wrote `file`.
    fn vouches(&self, file: &str) -> bool {
        self.units
            .get(file)
            .is_some_and(|unit| unit.root == self.root && modified(file) == Some(unit.modified))
    }

    /// Records that this root's pass left the units of `stdout`.
    fn note(&mut self, stdout: &[u8]) {
        if self.lock.is_none() {
            return;
        }
        for file in local_artifacts(stdout).flat_map(|artifact| artifact.filenames) {
            if let Some(modified) = modified(&file) {
                let root = self.root.clone();
                self.units.insert(file.clone(), Unit { root, modified });
                self.noted.insert(file);
            }
        }
    }

    /// Writes the record, then lifts the lock.
    /// Past its bound, the record keeps this run's units alone.
    pub(super) fn save(mut self) -> Result<()> {
        if !self.rebuilt.is_empty() {
            crate::output::warn(&format!(
                "the shared cargo target {} held {} crate(s) of {} that no comply run \
                 had judged from this copy. comply rebuilt them, so findings come from its sources",
                path_line(&self.target),
                self.rebuilt.len(),
                path_line(Path::new(&self.root))
            ));
        }
        if self.lock.is_none() {
            return Ok(());
        }
        if self.units.len() > RECORD_UNITS {
            self.units.retain(|file, _| self.noted.contains(file));
        }
        let kept: BTreeMap<&String, &Unit> = self.units.iter().take(RECORD_UNITS).collect();
        let dir = self.target.join("comply");
        let body = serde_json::to_vec(&kept).context("failed to encode comply's unit record")?;
        // A parallel run never reads a half-written record.
        let draft =
            tempfile::NamedTempFile::new_in(&dir).context("failed to create the unit record")?;
        std::fs::write(draft.path(), body).context("failed to write the unit record")?;
        draft
            .persist(dir.join(RECORD))
            .with_context(|| format!("failed to move the unit record into {}", path_line(&dir)))?;
        Ok(())
    }
}

/// The `compiler-artifact` messages of path packages.
/// Registry and git packages are the same in every copy.
fn local_artifacts(stdout: &[u8]) -> impl Iterator<Item = CargoMessage> + '_ {
    super::envelopes(stdout)
        .filter(|envelope| envelope.reason == "compiler-artifact")
        .filter(|envelope| {
            envelope
                .package_id
                .as_deref()
                .is_some_and(|id| id.starts_with("path+"))
        })
}

/// When `file` was last written, in nanoseconds since the epoch.
fn modified(file: &str) -> Option<u64> {
    let modified = std::fs::metadata(file)
        .and_then(|meta| meta.modified())
        .ok()?;
    let nanos = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    u64::try_from(nanos).ok()
}

/// The record at `path`, empty when unreadable.
/// An empty record vouches for nothing, so fresh units rebuild.
fn read_record(path: &Path) -> BTreeMap<String, Unit> {
    let mut bytes = Vec::new();
    let is_read = std::fs::File::open(path)
        .and_then(|file| {
            file.take(RECORD_BYTES.saturating_add(1))
                .read_to_end(&mut bytes)
        })
        .is_ok();
    let is_whole = u64::try_from(bytes.len()).is_ok_and(|len| len <= RECORD_BYTES);
    if !is_read || !is_whole {
        return BTreeMap::new();
    }
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Locks `dir` for one run, waiting out another run.
/// Without file locks, the run vouches for nothing.
fn lock(dir: &Path) -> Result<Option<std::fs::File>> {
    let path = dir.join("lock");
    let unusable = |err: &dyn std::fmt::Display| ToolchainError::Unusable {
        what: format!("comply could not lock {}: {err}", path_line(&path)),
    };
    std::fs::create_dir_all(dir).map_err(|err| unusable(&err))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|err| unusable(&err))?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if started.elapsed() < super::CLIPPY_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(unusable(&format_args!(
                    "another comply run held it past {} s",
                    super::CLIPPY_TIMEOUT.as_secs()
                ))
                .into());
            }
            Err(TryLockError::Error(err)) if super::config_writer::is_lock_unsupported(&err) => {
                crate::output::warn(&format!(
                    "{} cannot be locked ({err}). comply rebuilds this workspace's crates \
                     on each run. Point CARGO_TARGET_DIR at a local disk",
                    path_line(&path)
                ));
                return Ok(None);
            }
            Err(TryLockError::Error(err)) => return Err(unusable(&err).into()),
        }
    }
}

/// Has cargo remove `packages`' units for the next pass.
fn clean(manifest: &Path, packages: &BTreeSet<String>) -> Result<()> {
    let mut cmd = Command::new("cargo");
    cmd.args(["clean", "--quiet", "--manifest-path"])
        .arg(manifest);
    for package in packages {
        cmd.args(["-p", package]);
    }
    let tool = format!("`cargo clean` for {}", path_line(manifest));
    let output = crate::runner_helpers::run_bounded(&mut cmd, CLEAN_TIMEOUT, &tool)?;
    let detail = match output {
        Some(output) if output.status.success() => return Ok(()),
        Some(output) => crate::runner_helpers::excerpt(&output.stderr),
        None => format!("It ran past {}s.", CLEAN_TIMEOUT.as_secs()),
    };
    Err(ToolchainError::Unusable {
        what: format!(
            "cargo clean could not remove the units another copy built for {}; \
             no Rust file was linted.\n{detail}",
            path_line(manifest)
        ),
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_holding(body: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(RECORD);
        std::fs::write(&path, body).unwrap();
        (dir, path)
    }

    #[test]
    fn an_unreadable_record_vouches_for_nothing() {
        let (_dir, path) = record_holding(b"{");
        assert!(read_record(&path).is_empty());
        let (_dir, path) = record_holding(br#"{"a":{"root":"/r","modified":1,"extra":2}}"#);
        assert!(read_record(&path).is_empty());
        assert!(read_record(Path::new("/nonexistent/units.json")).is_empty());
    }

    #[test]
    fn a_record_past_its_bound_vouches_for_nothing() {
        let mut body = br#"{"a":{"root":"/r","modified":1}"#.to_vec();
        let padding = usize::try_from(RECORD_BYTES).unwrap();
        body.extend(std::iter::repeat_n(b' ', padding));
        body.push(b'}');
        let (_dir, path) = record_holding(&body);
        assert!(read_record(&path).is_empty());
        let (_dir, path) = record_holding(br#"{"a":{"root":"/r","modified":1}}"#);
        assert_eq!(read_record(&path).len(), 1);
    }

    #[test]
    fn only_path_packages_are_tracked() {
        let stdout = br#"{"reason":"compiler-artifact","package_id":"path+file:///w#a@0.1.0","fresh":true,"filenames":["/t/a.rmeta"]}
{"reason":"compiler-artifact","package_id":"registry+https://github.com/rust-lang/crates.io-index#b@1.0.0","fresh":true,"filenames":["/t/b.rmeta"]}
{"reason":"compiler-message","package_id":"path+file:///w#a@0.1.0"}
"#;
        let ids: Vec<String> = local_artifacts(stdout)
            .filter_map(|artifact| artifact.package_id)
            .collect();
        assert_eq!(ids, ["path+file:///w#a@0.1.0"]);
    }

    #[test]
    fn a_unit_is_vouched_only_for_the_root_and_date_that_wrote_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let unit = dir.path().join("a.rmeta");
        std::fs::write(&unit, "").unwrap();
        let file = unit.to_string_lossy().into_owned();
        let stdout = format!(
            "{{\"reason\":\"compiler-artifact\",\"package_id\":\"path+file:///w#a@0.1.0\",\
             \"fresh\":true,\"filenames\":[{file:?}]}}\n"
        );
        let mut provenance = Provenance {
            lock: Some(std::fs::File::open(&unit).unwrap()),
            target: dir.path().to_path_buf(),
            root: "/w".to_owned(),
            units: BTreeMap::new(),
            noted: BTreeSet::new(),
            rebuilt: BTreeSet::new(),
        };
        assert_eq!(provenance.unvouched(stdout.as_bytes()).len(), 1);
        provenance.note(stdout.as_bytes());
        assert!(provenance.unvouched(stdout.as_bytes()).is_empty());
        provenance.root = "/other".to_owned();
        assert_eq!(provenance.unvouched(stdout.as_bytes()).len(), 1);
        provenance.root = "/w".to_owned();
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&unit)
            .and_then(|handle| handle.set_modified(later))
            .unwrap();
        assert_eq!(provenance.unvouched(stdout.as_bytes()).len(), 1);
        let rebuilt = stdout.replace("\"fresh\":true", "\"fresh\":false");
        assert!(provenance.unvouched(rebuilt.as_bytes()).is_empty());
    }
}
