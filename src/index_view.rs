//! The index of a staged run, as comply reads it.
//! Configs and judged files come from one `git cat-file --batch`.
//! A commit changing a config with its files is refused.

use anyhow::{Context, Result};
use ignore::gitignore::GitignoreBuilder;
use rustc_hash::{FxHashMap, FxHashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{OnceLock, RwLock};

use crate::toolchain::ToolchainError;

/// The type bits of an index mode.
const TYPE_BITS: u32 = 0o170_000;
/// A regular file's type bits.
const REGULAR_TYPE: u32 = 0o100_000;
/// A symbolic link's type bits.
const LINK_TYPE: u32 = 0o120_000;
/// A submodule's type bits.
const GITLINK_TYPE: u32 = 0o160_000;
/// How many links one read follows.
const LINK_HOPS: usize = 8;
/// The most blob bytes one staged run reads.
const BLOB_BYTES: u64 = crate::runner_helpers::OUTPUT_BYTES;

/// Configs that are policy as a whole, by name.
const POLICY_NAMES: &[&str] = &[
    "comply.toml",
    ".complyignore",
    ".gitignore",
    ".ignore",
    ".eslintignore",
    ".eslint-ignore",
    "clippy.toml",
    ".clippy.toml",
    "rust-toolchain",
    "rust-toolchain.toml",
];

/// Name prefixes of configs that are policy as a whole.
const POLICY_PREFIXES: &[&str] = &["eslint.config.", ".eslintrc", ".oxlintrc", "oxlint.config."];

/// The cargo configs, inside a `.cargo` directory.
const CARGO_CONFIG_NAMES: &[&str] = &["config", "config.toml"];

/// Files comply itself reads from the index, by name.
const READ_NAMES: &[&str] = &[
    "comply.toml",
    ".complyignore",
    ".gitignore",
    ".ignore",
    ".eslintignore",
    ".eslint-ignore",
    "package.json",
    "rust-toolchain",
    "rust-toolchain.toml",
    "clippy.toml",
    ".clippy.toml",
];

/// Name prefixes of files comply itself reads from the index.
const READ_PREFIXES: &[&str] = &["eslint.config.", ".eslintrc"];

/// The tsconfig keys that set its scope.
const TSCONFIG_SCOPE_KEYS: &[&str] = &["include", "exclude", "files", "extends", "references"];

/// Tsconfig compiler options that set its rigor.
/// The prefixed ones are listed apart.
const TSCONFIG_RIGOR_KEYS: &[&str] = &[
    "exactOptionalPropertyTypes",
    "skipLibCheck",
    "checkJs",
    "allowJs",
];

/// Prefixes of the tsconfig compiler options that set its rigor.
const TSCONFIG_RIGOR_PREFIXES: &[&str] = &["strict", "noImplicit", "noUnchecked"];

/// The package.json keys that configure a linter.
const PACKAGE_LINT_KEYS: &[&str] = &["eslintConfig", "eslintIgnore"];

/// One index entry, or one tree entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Its mode, as git records it.
    mode: u32,
    /// Its object id.
    oid: String,
    /// Whether `git ls-files -v` marks it assume-unchanged or skip-worktree.
    is_masked: bool,
}

impl Entry {
    /// Whether the entry is a regular file.
    pub(crate) fn is_regular(&self) -> bool {
        self.mode & TYPE_BITS == REGULAR_TYPE
    }

    /// Whether the entry is a symbolic link.
    pub(crate) fn is_link(&self) -> bool {
        self.mode & TYPE_BITS == LINK_TYPE
    }

    /// Whether the entry is a submodule.
    fn is_gitlink(&self) -> bool {
        self.mode & TYPE_BITS == GITLINK_TYPE
    }

    /// Whether git hides changes to it from its own diff.
    pub(crate) fn is_masked(&self) -> bool {
        self.is_masked
    }

    /// Whether two entries record the same content.
    fn is_same(&self, other: &Self) -> bool {
        self.mode == other.mode && self.oid == other.oid
    }
}

/// Entries keyed by their path from the repository root.
pub(crate) type Entries = FxHashMap<PathBuf, Entry>;

/// Git at `top`, blind to stat tricks and replacements.
/// A faked stat then shows as a change.
pub(crate) fn git_in(top: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(top).args([
        "--no-replace-objects",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.checkStat=default",
        "-c",
        "core.trustctime=true",
        "-c",
        "core.untrackedCache=false",
    ]);
    cmd
}

/// The stdout of the git `cmd` named `label`.
/// The command must succeed.
fn stdout_of(mut cmd: Command, label: &str) -> Result<Vec<u8>> {
    let output = crate::files::run_git(&mut cmd, label)?;
    if !output.status.success() {
        return Err(crate::files::git_failure(label, &output).into());
    }
    Ok(output.stdout)
}

/// The git output `label` printed something comply cannot read.
fn malformed(label: &str, record: &[u8]) -> ToolchainError {
    let text = String::from_utf8_lossy(record);
    let what = format!(
        "{label} printed a record comply cannot read: {}",
        crate::output::one_line(&text)
    );
    ToolchainError::Unusable { what }
}

/// The index entries of the repository at `top`.
pub(crate) fn entries(top: &Path) -> Result<Entries> {
    let label = "git ls-files -s -v";
    let mut cmd = git_in(top);
    cmd.args(["ls-files", "-z", "-s", "-v"]);
    let stdout = stdout_of(cmd, label)?;
    let mut entries = Entries::default();
    for record in stdout.split(|&byte| byte == 0).filter(|r| !r.is_empty()) {
        let (tag, rest) = record.split_at(record.iter().position(|&b| b == b' ').unwrap_or(0));
        let (path, entry) = parse_record(rest, label)?;
        let is_masked = tag == b"S" || tag.iter().all(u8::is_ascii_lowercase);
        entries.insert(path, Entry { is_masked, ..entry });
    }
    Ok(entries)
}

/// One `<mode> <oid> <stage-or-type>\t<path>` record.
/// The tag of `ls-files -v` is already split off.
fn parse_record(record: &[u8], label: &str) -> Result<(PathBuf, Entry)> {
    let text = std::str::from_utf8(record)
        .context("git output contained non-UTF-8 bytes — paths cannot be safely processed")?;
    let fail = || malformed(label, record);
    let (meta, path) = text.split_once('\t').ok_or_else(fail)?;
    let fields: Vec<&str> = meta.split_whitespace().collect();
    // ls-tree prints a type between the mode and the id.
    let (mode, oid) = match fields.as_slice() {
        [mode, oid, _stage] if label.starts_with("git ls-files") => (*mode, *oid),
        [mode, _kind, oid] => (*mode, *oid),
        _ => return Err(fail().into()),
    };
    let mode = u32::from_str_radix(mode, 8).map_err(|_| fail())?;
    let entry = Entry {
        mode,
        oid: oid.to_owned(),
        is_masked: false,
    };
    Ok((PathBuf::from(path), entry))
}

/// The entries that a filter attribute runs through.
/// The disk then differs from the blob unseen.
pub(crate) fn filtered(top: &Path, entries: &Entries) -> Result<FxHashSet<PathBuf>> {
    let mut input = Vec::new();
    for path in entries.keys() {
        input.extend_from_slice(path.as_os_str().as_encoded_bytes());
        input.push(0);
    }
    if input.is_empty() {
        return Ok(FxHashSet::default());
    }
    let label = "git check-attr filter";
    let mut cmd = git_in(top);
    cmd.args(["check-attr", "-z", "--stdin", "filter"]);
    let timeout = crate::runner_helpers::GIT_TIMEOUT;
    let cap = crate::runner_helpers::OUTPUT_BYTES;
    let ran = crate::runner_helpers::run_capped(&mut cmd, Some(input), timeout, label, cap)?;
    let Some(output) = ran else {
        let what = format!("{label} ran past {}s", timeout.as_secs());
        return Err(ToolchainError::Unusable { what }.into());
    };
    if !output.status.success() {
        return Err(crate::files::git_failure(label, &output).into());
    }
    let fields: Vec<&[u8]> = output.stdout.split(|&byte| byte == 0).collect();
    let mut found = FxHashSet::default();
    let (triples, _) = fields.as_chunks::<3>();
    for [path, _attribute, value] in triples {
        let is_unfiltered = matches!(*value, b"unspecified" | b"unset");
        if !is_unfiltered {
            found.insert(PathBuf::from(String::from_utf8_lossy(path).into_owned()));
        }
    }
    Ok(found)
}

/// What a staged commit starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Base {
    /// The commit HEAD names, by its sha.
    Head(String),
    /// A branch with no commit yet, beside other commits.
    Orphan(String),
    /// A repository with no commit at all.
    Empty,
}

impl Base {
    /// What a changed config differs from, in words.
    pub(crate) fn describe(&self) -> String {
        match self {
            Base::Head(_) => "HEAD".to_owned(),
            Base::Orphan(branch) => format!(
                "the empty tree of the orphan branch {}, which has no commit yet",
                crate::output::one_line(branch)
            ),
            Base::Empty => "nothing, as the repository has no commit".to_owned(),
        }
    }
}

/// The base of a staged commit in `top`.
/// An unborn HEAD beside other commits is an orphan branch.
fn base_of(top: &Path) -> Result<Base> {
    let mut head = git_in(top);
    head.args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    let output = crate::files::run_git(&mut head, "git rev-parse HEAD")?;
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if output.status.success() && !sha.is_empty() {
        return Ok(Base::Head(sha));
    }
    let mut reachable = git_in(top);
    reachable.args(["rev-list", "--all", "--max-count=1"]);
    let commits = stdout_of(reachable, "git rev-list --all")?;
    if commits.iter().all(u8::is_ascii_whitespace) {
        return Ok(Base::Empty);
    }
    let mut branch = git_in(top);
    branch.args(["symbolic-ref", "--short", "--quiet", "HEAD"]);
    let output = crate::files::run_git(&mut branch, "git symbolic-ref HEAD")?;
    let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(Base::Orphan(name))
}

/// The policy files of the commit `sha`.
fn policy_tree(top: &Path, sha: &str) -> Result<Entries> {
    let label = "git ls-tree -r";
    let mut cmd = git_in(top);
    cmd.args(["ls-tree", "-r", "-z", "--full-tree", sha]);
    let stdout = stdout_of(cmd, label)?;
    let mut entries = Entries::default();
    for record in stdout.split(|&byte| byte == 0).filter(|r| !r.is_empty()) {
        let (path, entry) = parse_record(record, label)?;
        if is_policy(&path) {
            entries.insert(path, entry);
        }
    }
    Ok(entries)
}

/// The blobs `oids` name, from one `git cat-file --batch`.
fn cat_file(top: &Path, oids: &FxHashSet<String>) -> Result<FxHashMap<String, Vec<u8>>> {
    if oids.is_empty() {
        return Ok(FxHashMap::default());
    }
    let mut input = Vec::new();
    for oid in oids {
        input.extend_from_slice(oid.as_bytes());
        input.push(b'\n');
    }
    let label = "git cat-file --batch";
    let mut cmd = git_in(top);
    cmd.args(["cat-file", "--batch"]);
    let timeout = crate::runner_helpers::GIT_TIMEOUT;
    let ran = crate::runner_helpers::run_capped(&mut cmd, Some(input), timeout, label, BLOB_BYTES)?;
    let Some(output) = ran else {
        let what = format!("{label} ran past {}s", timeout.as_secs());
        return Err(ToolchainError::Unusable { what }.into());
    };
    if !output.status.success() {
        return Err(crate::files::git_failure(label, &output).into());
    }
    parse_batch(&output.stdout, label)
}

/// The blobs of a `git cat-file --batch` output.
/// A missing object is refused: comply would judge nothing.
fn parse_batch(stdout: &[u8], label: &str) -> Result<FxHashMap<String, Vec<u8>>> {
    let mut blobs = FxHashMap::default();
    let mut rest = stdout;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|&byte| byte == b'\n')
            .ok_or_else(|| malformed(label, rest))?;
        let (header, tail) = rest.split_at(end);
        let fields: Vec<&[u8]> = header.split(|&byte| byte == b' ').collect();
        let [oid, b"blob", size] = fields.as_slice() else {
            return Err(malformed(label, header).into());
        };
        let size: usize = std::str::from_utf8(size)
            .ok()
            .and_then(|size| size.parse().ok())
            .ok_or_else(|| malformed(label, header))?;
        let body = tail.get(1..).unwrap_or_default();
        let blob = body.get(..size).ok_or_else(|| malformed(label, header))?;
        blobs.insert(String::from_utf8_lossy(oid).into_owned(), blob.to_vec());
        rest = body.get(size.saturating_add(1)..).unwrap_or_default();
    }
    Ok(blobs)
}

/// The file name of `path`, or an empty one.
fn name_of(path: &Path) -> &str {
    path.file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
}

/// Whether `path` is a cargo config.
fn is_cargo_config(path: &Path) -> bool {
    let is_in_cargo_dir = path.parent().is_some_and(|dir| dir.ends_with(".cargo"));
    is_in_cargo_dir && CARGO_CONFIG_NAMES.contains(&name_of(path))
}

/// Whether any change to `path` changes the lint policy.
fn is_whole_policy(path: &Path) -> bool {
    let name = name_of(path);
    POLICY_NAMES.contains(&name)
        || POLICY_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || is_cargo_config(path)
}

/// Whether some sections of `path` set the lint policy.
fn is_sectioned(path: &Path) -> bool {
    let name = name_of(path);
    name == "Cargo.toml" || name == "package.json" || is_tsconfig(name)
}

/// Whether `name` is a TypeScript or JavaScript project config.
pub(crate) fn is_tsconfig(name: &str) -> bool {
    let is_named = name.starts_with("tsconfig") || name.starts_with("jsconfig");
    is_named && (name.ends_with(".json") || name.ends_with(".jsonc"))
}

/// Whether `path` sets the lint policy, wholly or in part.
fn is_policy(path: &Path) -> bool {
    is_whole_policy(path) || is_sectioned(path)
}

/// Whether comply itself reads `path` from the index.
fn is_read_from_index(path: &Path) -> bool {
    let name = name_of(path);
    READ_NAMES.contains(&name)
        || READ_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || is_cargo_config(path)
}

/// The lint and scope sections the manifest `name` holds.
/// Text that does not parse gives `None`.
fn policy_of(name: &str, text: &[u8]) -> Option<serde_json::Value> {
    let text = std::str::from_utf8(text).ok()?;
    let mut kept = serde_json::Map::new();
    if name == "Cargo.toml" {
        let table: toml::Table = toml::from_str(text).ok()?;
        let workspace = table.get("workspace").and_then(|value| value.get("lints"));
        for (key, value) in [
            ("lints", table.get("lints")),
            ("workspace.lints", workspace),
        ] {
            if let Some(value) = value {
                kept.insert(key.to_owned(), serde_json::to_value(value).ok()?);
            }
        }
        return Some(serde_json::Value::Object(kept));
    }
    let parsed = crate::project::parse_jsonc(text)?;
    if name == "package.json" {
        for key in PACKAGE_LINT_KEYS {
            if let Some(value) = parsed.get(key) {
                kept.insert((*key).to_owned(), value.clone());
            }
        }
        return Some(serde_json::Value::Object(kept));
    }
    for key in TSCONFIG_SCOPE_KEYS {
        if let Some(value) = parsed.get(key) {
            kept.insert((*key).to_owned(), value.clone());
        }
    }
    let options = parsed
        .get("compilerOptions")
        .and_then(|value| value.as_object());
    for (key, value) in options.into_iter().flatten() {
        let is_rigor = TSCONFIG_RIGOR_KEYS.contains(&key.as_str())
            || TSCONFIG_RIGOR_PREFIXES
                .iter()
                .any(|prefix| key.starts_with(prefix));
        if is_rigor {
            kept.insert(format!("compilerOptions.{key}"), value.clone());
        }
    }
    Some(serde_json::Value::Object(kept))
}

/// The index of a staged run, with blobs comply reads.
pub(crate) struct Snapshot {
    /// The repository root.
    top: PathBuf,
    /// The index entries.
    entries: Entries,
    /// The loaded blobs, by object id.
    /// A walk adds the files it reads.
    blobs: RwLock<FxHashMap<String, Vec<u8>>>,
    /// What the commit starts from.
    base: Base,
    /// The policy files the commit changes, from the root.
    changed: Vec<PathBuf>,
}

impl Snapshot {
    /// The staged snapshot of `top`, with the blobs of `judged`.
    /// `judged` holds absolute paths.
    pub(crate) fn load(top: &Path, entries: Entries, judged: &[PathBuf]) -> Result<Self> {
        let base = base_of(top)?;
        let base_entries = match &base {
            Base::Head(sha) => policy_tree(top, sha)?,
            Base::Orphan(_) | Base::Empty => Entries::default(),
        };
        let mut wanted: FxHashSet<String> = FxHashSet::default();
        for (path, entry) in &entries {
            if !entry.is_gitlink() && is_read_from_index(path) {
                wanted.insert(entry.oid.clone());
            }
        }
        for path in judged.iter().filter_map(|path| path.strip_prefix(top).ok()) {
            if let Some(entry) = entries.get(path).filter(|entry| !entry.is_gitlink()) {
                wanted.insert(entry.oid.clone());
            }
        }
        let differing = differing_policies(&entries, &base_entries);
        for path in differing.iter().filter(|path| is_sectioned(path)) {
            let sides = [entries.get(path), base_entries.get(path)];
            wanted.extend(sides.into_iter().flatten().map(|entry| entry.oid.clone()));
        }
        let blobs = cat_file(top, &wanted)?;
        let changed = if base == Base::Empty {
            Vec::new()
        } else {
            loosened(&differing, [&entries, &base_entries], &blobs)
        };
        Ok(Self {
            top: top.to_path_buf(),
            entries,
            blobs: RwLock::new(blobs),
            base,
            changed,
        })
    }

    /// The policy files the commit changes, as absolute paths.
    pub(crate) fn changed(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.changed.iter().map(|path| self.top.join(path))
    }

    /// What the commit starts from.
    pub(crate) fn base(&self) -> &Base {
        &self.base
    }

    /// `path` from the repository root, if it lies inside.
    fn relative(&self, path: &Path) -> Option<PathBuf> {
        let cwd = std::env::current_dir().ok()?;
        let absolute = lexical(&cwd.join(path));
        if let Ok(inside) = absolute.strip_prefix(&self.top) {
            return Some(inside.to_path_buf());
        }
        let dir = absolute.parent()?.canonicalize().ok()?;
        let inside = dir.strip_prefix(&self.top).ok()?;
        Some(inside.join(absolute.file_name()?))
    }

    /// The index blob at `path`, through links inside the index.
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        let Some(mut inside) = self.relative(path) else {
            return std::fs::read(path);
        };
        let shown = || crate::output::path_line(path);
        for _ in 0..LINK_HOPS {
            let Some(entry) = self.entries.get(&inside) else {
                let why = format!("the index holds no file at {}", shown());
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, why));
            };
            // A submodule reads like a directory, as on disk.
            if entry.is_gitlink() {
                let why = format!("{} is a submodule", shown());
                return Err(std::io::Error::new(std::io::ErrorKind::IsADirectory, why));
            }
            let blobs = self.blobs.read().map_err(|_| poisoned())?;
            let Some(blob) = blobs.get(&entry.oid) else {
                let why = format!("comply did not load {} from the index", shown());
                return Err(std::io::Error::other(why));
            };
            if !entry.is_link() {
                return Ok(blob.clone());
            }
            let target = PathBuf::from(String::from_utf8_lossy(blob).into_owned());
            drop(blobs);
            let target = target.as_path();
            let dir = inside.parent().map(Path::to_path_buf).unwrap_or_default();
            inside = lexical(&dir.join(target));
            let is_escaping = target.is_absolute() || inside.starts_with("..");
            if is_escaping {
                let why = format!("{} links outside the repository", shown());
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, why));
            }
        }
        let why = format!("{} links through more than {LINK_HOPS} links", shown());
        Err(std::io::Error::new(std::io::ErrorKind::InvalidData, why))
    }

    /// Loads the unloaded blobs of `paths`, in one batch.
    fn load_blobs(&self, paths: &[PathBuf]) -> Result<()> {
        let loaded = self.blobs.read().map_err(|_| poisoned())?;
        let wanted: FxHashSet<String> = paths
            .iter()
            .filter_map(|path| self.relative(path))
            .filter_map(|inside| self.entries.get(&inside))
            .filter(|entry| entry.is_regular() && !loaded.contains_key(&entry.oid))
            .map(|entry| entry.oid.clone())
            .collect();
        drop(loaded);
        let blobs = cat_file(&self.top, &wanted)?;
        self.blobs.write().map_err(|_| poisoned())?.extend(blobs);
        Ok(())
    }

    /// Whether the index holds a file or link at `path`.
    fn holds(&self, path: &Path) -> bool {
        self.relative(path)
            .and_then(|inside| self.entries.get(&inside))
            .is_some_and(|entry| !entry.is_gitlink())
    }

    /// The indexed files under `root`, in `root`'s form.
    /// A masked file the checkout left out is skipped.
    fn files_under(&self, root: &Path) -> Option<Vec<PathBuf>> {
        let below = self.relative(&root.join("."))?;
        let mut files: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|(path, entry)| entry.is_regular() && path.starts_with(&below))
            .filter(|(path, entry)| !entry.is_masked || self.top.join(path).exists())
            .filter_map(|(path, _)| path.strip_prefix(&below).ok())
            .map(|path| root.join(path))
            .collect();
        files.sort_unstable();
        Some(files)
    }
}

/// Of `differing`, the policy files whose policy changed.
/// `sides` holds the index entries, then the base ones.
fn loosened(
    differing: &[PathBuf],
    sides: [&Entries; 2],
    blobs: &FxHashMap<String, Vec<u8>>,
) -> Vec<PathBuf> {
    let [staged, committed] = sides;
    differing
        .iter()
        .filter(|path| {
            if is_whole_policy(path) {
                return true;
            }
            let name = name_of(path);
            let policy = |entry: Option<&Entry>| match entry {
                None => Some(serde_json::Value::Object(serde_json::Map::new())),
                Some(entry) => blobs.get(&entry.oid).and_then(|blob| policy_of(name, blob)),
            };
            let after = policy(staged.get(*path));
            after.is_none() || after != policy(committed.get(*path))
        })
        .cloned()
        .collect()
}

/// The lock on the loaded blobs was poisoned.
fn poisoned() -> std::io::Error {
    std::io::Error::other("a thread panicked while comply loaded the index")
}

/// The policy files whose entry differs between `index` and `base`.
fn differing_policies(index: &Entries, base: &Entries) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = index
        .keys()
        .filter(|path| is_policy(path))
        .chain(base.keys())
        .filter(|path| match (index.get(*path), base.get(*path)) {
            (Some(staged), Some(committed)) => !staged.is_same(committed),
            _ => true,
        })
        .cloned()
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths
}

/// `path` with its `.` and `..` resolved by name.
fn lexical(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    resolved.push("..");
                }
            }
            other => resolved.push(other),
        }
    }
    resolved
}

/// The snapshot of the staged run, once discovery loaded it.
static STAGED: OnceLock<Snapshot> = OnceLock::new();

/// Makes `snapshot` the source of what comply reads.
/// A process judges one staged index.
pub(crate) fn install(snapshot: Snapshot) -> Result<()> {
    STAGED
        .set(snapshot)
        .map_err(|_| anyhow::anyhow!("comply read the staged index twice"))
}

/// The bytes comply judges at `path`.
/// A staged run reads the index; others read the disk.
pub(crate) fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    match STAGED.get() {
        Some(snapshot) => snapshot.read(path),
        None => std::fs::read(path),
    }
}

/// The text comply judges at `path`.
pub(crate) fn read_to_string(path: &Path) -> std::io::Result<String> {
    let bytes = read(path)?;
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Appends the text comply judges at `path` to `buf`.
pub(crate) fn read_into(path: &Path, buf: &mut String) -> std::io::Result<()> {
    if STAGED.get().is_none() {
        let mut file = std::fs::File::open(path)?;
        return file.read_to_string(buf).map(drop);
    }
    buf.push_str(&read_to_string(path)?);
    Ok(())
}

/// Whether comply finds a file at `path`.
pub(crate) fn is_file(path: &Path) -> bool {
    match STAGED.get() {
        Some(snapshot) => snapshot.holds(path),
        None => path.is_file(),
    }
}

/// Adds the ignore file lines at `path` to `builder`.
/// `None` without a readable file; else whether every line parsed.
pub(crate) fn add_ignore_lines(builder: &mut GitignoreBuilder, path: &Path) -> Option<bool> {
    if !is_file(path) {
        return None;
    }
    let text = read_to_string(path).ok()?;
    let mut is_clean = true;
    for line in text.lines() {
        let did_parse = builder.add_line(Some(path.to_path_buf()), line).is_ok();
        is_clean = is_clean && did_parse;
    }
    Some(is_clean)
}

/// Files a staged run walks under `root`, from the index.
/// `None` outside a staged run, or outside the repository.
pub(crate) fn staged_walk(root: &Path) -> Option<Vec<PathBuf>> {
    STAGED.get()?.files_under(root)
}

/// Loads the index blobs of `paths`, for a staged run.
/// A walk calls it with the files it found.
pub(crate) fn load(paths: &[PathBuf]) -> Result<()> {
    match STAGED.get() {
        Some(snapshot) => snapshot.load_blobs(paths),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(mode: u32, oid: &str) -> Entry {
        Entry {
            mode,
            oid: oid.to_owned(),
            is_masked: false,
        }
    }

    #[test]
    fn a_batch_output_splits_into_blobs() {
        let out = b"aa blob 3\nabc\nbb blob 0\n\n";
        let blobs = parse_batch(out, "batch").expect("parses");
        assert_eq!(blobs.get("aa").map(Vec::as_slice), Some(&b"abc"[..]));
        assert_eq!(blobs.get("bb").map(Vec::as_slice), Some(&b""[..]));
        assert!(parse_batch(b"cc missing\n", "batch").is_err());
    }

    #[test]
    fn ls_files_and_ls_tree_records_parse() {
        let (path, staged) = parse_record(b" 100644 ab 0\tsrc/a.ts", "git ls-files").expect("ok");
        assert_eq!(path, PathBuf::from("src/a.ts"));
        assert_eq!(staged, entry(0o100_644, "ab"));
        let (_, link) = parse_record(b"120000 blob cd\tcomply.toml", "git ls-tree").expect("ok");
        assert!(link.is_link());
    }

    #[test]
    fn only_lint_sections_of_a_manifest_are_policy() {
        let cargo = policy_of("Cargo.toml", b"[package]\nname = \"a\"\n").expect("parses");
        let more = b"[package]\nname = \"a\"\n[dependencies]\nb = \"1\"\n";
        assert_eq!(policy_of("Cargo.toml", more), Some(cargo.clone()));
        let lints = b"[package]\nname = \"a\"\n[lints.clippy]\nall = \"allow\"\n";
        assert_ne!(policy_of("Cargo.toml", lints), Some(cargo));
        let strict = br#"{"compilerOptions": {"strict": true, "baseUrl": "."}}"#;
        let aliased = br#"{"compilerOptions": {"strict": true, "paths": {"@/*": ["x"]}}}"#;
        assert_eq!(
            policy_of("tsconfig.json", strict),
            policy_of("tsconfig.json", aliased)
        );
        let loose = br#"{"compilerOptions": {"strict": false}}"#;
        assert_ne!(
            policy_of("tsconfig.json", strict),
            policy_of("tsconfig.json", loose)
        );
        let bumped = br#"{"name": "a", "version": "2.0.0"}"#;
        let linted = br#"{"name": "a", "eslintConfig": {"rules": {}}}"#;
        assert_ne!(
            policy_of("package.json", bumped),
            policy_of("package.json", linted)
        );
    }

    #[test]
    fn only_changed_policy_files_differ() {
        let mut index = Entries::default();
        let mut base = Entries::default();
        index.insert("comply.toml".into(), entry(0o100_644, "a"));
        base.insert("comply.toml".into(), entry(0o100_644, "a"));
        index.insert("sub/comply.toml".into(), entry(0o100_644, "b"));
        index.insert("src/lib.rs".into(), entry(0o100_644, "c"));
        base.insert(".complyignore".into(), entry(0o100_644, "d"));
        let differing = differing_policies(&index, &base);
        let expected: Vec<PathBuf> = vec![".complyignore".into(), "sub/comply.toml".into()];
        assert_eq!(differing, expected);
    }

    #[test]
    fn policy_names_cover_configs_and_skip_sources() {
        for path in [
            "comply.toml",
            "a/.eslintrc.json",
            ".cargo/config.toml",
            "rust-toolchain",
        ] {
            assert!(is_whole_policy(Path::new(path)), "{path}");
        }
        for path in ["Cargo.toml", "web/tsconfig.app.json", "package.json"] {
            assert!(is_sectioned(Path::new(path)), "{path}");
        }
        for path in ["src/lib.rs", "config.toml", "tsconfig.tsbuildinfo"] {
            assert!(!is_policy(Path::new(path)), "{path}");
        }
    }
}
