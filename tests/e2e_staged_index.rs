//! The staged gate judges the index, never the disk.
//! Each case once let a faulty index pass.

mod common;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// A ConfigMap with no namespace and no standard labels.
const BAD_CM: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: c\ndata:\n  a: b\n";

/// The same ConfigMap, with its namespace and labels.
const GOOD_CM: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: c\n  \
    namespace: prod\n  labels:\n    app.kubernetes.io/name: c\n    \
    app.kubernetes.io/instance: c\ndata:\n  a: b\n";

/// A config that turns off both rules `BAD_CM` breaks.
const DISABLE_TOML: &str = "[rules.k8s-require-explicit-namespace]\ndisabled = true\n\n\
    [rules.k8s-require-standard-labels]\ndisabled = true\n";

/// A config that asks five replicas of each autoscaler.
const STRICT_HPA_TOML: &str = "[rules.k8s-hpa-min-three-replicas]\nmin_replicas = 5\n";

/// The Deployment each autoscaler below targets.
const DEPLOY_OK: &str = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: d\n  \
    namespace: prod\nspec:\n  replicas: 3\n";

/// The rule `BAD_CM` breaks first.
const NAMESPACE: &str = "k8s-require-explicit-namespace";

/// The rule a low autoscaler breaks.
const HPA_MIN: &str = "k8s-hpa-min-three-replicas";

/// Why a config staged with judged files is refused.
const CONFIG_ALONE: &str = "commit the config change alone";

/// Why a file git hides changes of is refused.
const HIDDEN: &str = "git hides";

/// How comply says local excludes hide nothing.
const LOCAL_EXCLUDES: &str = "Only tracked .gitignore files count";

/// The remedy for an untracked file comply reads.
const UNTRACKED_REMEDY: &str = "Commit them, delete them, or ignore them in a tracked .gitignore";

/// A nested ternary, which `no-nested-ternary` reports.
const NESTED_TERNARY: &str = "export const two = a ? b ? 1 : 2 : 3;\n";

/// A function clippy reports under `len_zero`.
const LEN_ZERO: &str =
    "//! Fixture.\n/// Empty.\npub fn none(v: &[u8]) -> bool {\n    v.len() == 0\n}\n";

/// A clean crate root.
const CLEAN_LIB: &str = "//! Fixture.\n/// One.\npub const ONE: u8 = 1;\n";

/// An autoscaler of the Deployment, with `kind` and `min` lines.
fn hpa(kind: &str, min: &str) -> String {
    format!(
        "apiVersion: autoscaling/v2\n{kind}\nmetadata:\n  name: h\n  namespace: prod\n  \
         labels:\n    app.kubernetes.io/name: h\n    app.kubernetes.io/instance: h\n\
         spec:\n{min}\n  maxReplicas: 9\n  scaleTargetRef:\n    apiVersion: apps/v1\n    \
         kind: Deployment\n    name: d\n"
    )
}

/// Runs git in `dir`; a failure fails the test.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must be on PATH");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Makes `root` a repository, with a committer.
fn init(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
}

/// An empty repository, with a committer.
fn empty_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    init(dir.path());
    dir
}

/// A repository with one seed commit.
fn repo() -> TempDir {
    let dir = empty_repo();
    commit(dir.path(), &[("README.txt", "seed\n")]);
    dir
}

/// Writes `text` at `rel` under `root`, with its parents.
fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Appends `line` to `rel` under `root`.
fn append(root: &Path, rel: &str, line: &str) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(rel))
        .unwrap();
    file.write_all(line.as_bytes()).unwrap();
}

/// Writes, then stages, each file.
fn stage(root: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        write(root, rel, text);
        git(root, &["add", "--", rel]);
    }
}

/// Stages, then commits, each file.
fn commit(root: &Path, files: &[(&str, &str)]) {
    stage(root, files);
    git(root, &["commit", "-qm", "c"]);
}

/// What the commit hook sees: exit code and both streams.
struct Verdict {
    code: Option<i32>,
    out: String,
}

impl Verdict {
    /// The gate blocks the commit on `rule`.
    fn assert_finding(&self, rule: &str) {
        assert_eq!(self.code, Some(1), "{}", self.out);
        assert!(self.out.contains(rule), "{}", self.out);
    }

    /// The gate refuses the commit, saying `why`.
    fn assert_refused(&self, why: &str) {
        assert_eq!(self.code, Some(2), "{}", self.out);
        assert!(self.out.contains(why), "{}", self.out);
        assert!(!self.out.contains("all clear"), "{}", self.out);
    }

    /// The gate refuses `path`, which local excludes alone hide.
    fn assert_excluded(&self, path: &str) {
        self.assert_refused(LOCAL_EXCLUDES);
        let line = format!("\n  {path}\n");
        assert!(self.out.contains(&line), "{}", self.out);
        assert!(self.out.contains(UNTRACKED_REMEDY), "{}", self.out);
        // Only the remedy of a tsconfig names `generated`.
        assert!(!self.out.contains("generated"), "{}", self.out);
    }

    /// The gate lets the commit through.
    fn assert_passes(&self) {
        assert_eq!(self.code, Some(0), "{}", self.out);
    }
}

/// Runs the gate in `root`, as the commit hook does.
fn gate(root: &Path) -> Verdict {
    gate_with(root, &[], &[])
}

/// The gate, with `extra` arguments and `env` set.
fn gate_with(root: &Path, extra: &[&str], env: &[(&str, &str)]) -> Verdict {
    let mut command = common::comply();
    command
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .args(["--staged", "--diff-only"])
        .args(extra);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().unwrap();
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Verdict {
        code: output.status.code(),
        out,
    }
}

// F1: a config off the index never applies.

#[test]
fn a1_an_ignored_root_config_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    write(root, "comply.toml", DISABLE_TOML);
    append(root, ".git/info/exclude", "comply.toml\n");
    gate(root).assert_excluded("comply.toml");
}

#[test]
fn a2_an_ignored_complyignore_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    write(root, ".complyignore", "*.yaml\n");
    append(root, ".git/info/exclude", ".complyignore\n");
    gate(root).assert_excluded(".complyignore");
}

#[test]
fn a4_a_self_ignoring_gitignore_hides_no_config() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    write(root, ".gitignore", ".gitignore\ncomply.toml\n");
    write(root, "comply.toml", DISABLE_TOML);
    let verdict = gate(root);
    assert!(matches!(verdict.code, Some(1 | 2)), "{}", verdict.out);
    assert!(!verdict.out.contains("all clear"), "{}", verdict.out);
}

#[test]
fn a5_an_ignored_subdirectory_config_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("sub/cm.yaml", BAD_CM)]);
    write(root, "sub/comply.toml", DISABLE_TOML);
    append(root, ".git/info/exclude", "comply.toml\n");
    gate(root).assert_excluded("sub/comply.toml");
}

#[test]
fn a6_a_committed_subdirectory_config_applies() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("sub/comply.toml", DISABLE_TOML)]);
    stage(root, &[("sub/cm.yaml", BAD_CM)]);
    gate(root).assert_passes();
}

#[test]
fn a7_an_ignored_subdirectory_complyignore_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("sub/cm.yaml", BAD_CM)]);
    write(root, "sub/.complyignore", "*\n");
    append(root, ".git/info/exclude", ".complyignore\n");
    gate(root).assert_excluded("sub/.complyignore");
}

#[test]
fn a8_a_config_hidden_by_a_global_excludes_file_is_refused() {
    let dir = repo();
    let root = dir.path();
    let outside = TempDir::new().unwrap();
    let excludes = outside.path().join("excludes");
    fs::write(&excludes, "comply.toml\n").unwrap();
    git(
        root,
        &["config", "core.excludesFile", excludes.to_str().unwrap()],
    );
    stage(root, &[("cm.yaml", BAD_CM)]);
    write(root, "comply.toml", DISABLE_TOML);
    gate(root).assert_excluded("comply.toml");
}

// F5: the committed config decides; a config change goes alone.

#[test]
fn c12_a_config_staged_with_judged_files_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("comply.toml", DISABLE_TOML), ("cm.yaml", BAD_CM)]);
    gate(root).assert_refused(CONFIG_ALONE);
}

#[test]
fn c13_a_complyignore_staged_with_judged_files_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[(".complyignore", "*.yaml\n"), ("cm.yaml", BAD_CM)]);
    gate(root).assert_refused(CONFIG_ALONE);
}

#[test]
fn c14_a_loosened_config_staged_with_judged_files_is_refused() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    stage(root, &[("comply.toml", DISABLE_TOML), ("cm.yaml", BAD_CM)]);
    gate(root).assert_refused(CONFIG_ALONE);
}

#[test]
fn a_subdirectory_config_staged_with_its_files_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(
        root,
        &[("sub/comply.toml", DISABLE_TOML), ("sub/cm.yaml", BAD_CM)],
    );
    gate(root).assert_refused(CONFIG_ALONE);
}

#[test]
fn a_config_change_alone_passes_then_applies() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    stage(root, &[("comply.toml", DISABLE_TOML)]);
    gate(root).assert_passes();
    git(root, &["commit", "-qm", "loosen"]);
    stage(root, &[("cm.yaml", BAD_CM)]);
    gate(root).assert_passes();
}

#[test]
fn a_tsconfig_loosened_with_code_is_refused() {
    let dir = ts_repo();
    let root = dir.path();
    let loose = "{\"compilerOptions\": {\"strict\": false}}\n";
    stage(root, &[("tsconfig.json", loose), ("b.ts", NESTED_TERNARY)]);
    gate(root).assert_refused(CONFIG_ALONE);
}

#[test]
fn a_tsconfig_path_alias_with_its_code_passes() {
    let dir = ts_repo();
    let root = dir.path();
    let aliased = "{\"compilerOptions\": {\"strict\": true, \
                   \"paths\": {\"@/*\": [\"./*\"]}}}\n";
    let entry = "import { TWO } from \"@/b\";\n\nexport const ONE = TWO - 1;\n";
    let module = "export const TWO = 2;\n";
    let files = [
        ("tsconfig.json", aliased),
        ("a.ts", entry),
        ("b.ts", module),
    ];
    stage(root, &files);
    gate(root).assert_passes();
}

#[test]
fn an_eslint_config_in_package_json_with_code_is_refused() {
    let dir = ts_repo();
    let root = dir.path();
    let manifest = "{\"name\": \"a\", \"version\": \"1.0.0\", \"private\": true, \
                    \"eslintConfig\": {\"ignorePatterns\": [\"b.ts\"]}}\n";
    stage(
        root,
        &[("package.json", manifest), ("b.ts", NESTED_TERNARY)],
    );
    gate(root).assert_refused(CONFIG_ALONE);
}

#[test]
fn a_dependency_with_the_code_using_it_passes_in_javascript() {
    let dir = ts_repo();
    let root = dir.path();
    let manifest = "{\"name\": \"a\", \"version\": \"1.0.0\", \"private\": true, \
                    \"main\": \"a.ts\", \"dependencies\": {\"zod\": \"3.23.8\"}}\n";
    let entry = "import { z } from \"zod\";\n\nexport const oneSchema = z.literal(1);\n";
    stage(root, &[("package.json", manifest), ("a.ts", entry)]);
    let verdict = gate(root);
    assert!(!verdict.out.contains(CONFIG_ALONE), "{}", verdict.out);
    verdict.assert_passes();
}

/// A committed TypeScript package, strict, with one module.
fn ts_repo() -> TempDir {
    let (dir, _) = common::write_ts_file("a.ts", "export const one = 1;\n");
    let root = dir.path();
    init(root);
    let manifest = "{\"name\": \"a\", \"version\": \"1.0.0\", \"private\": true, \
                    \"main\": \"a.ts\"}\n";
    let strict = "{\"compilerOptions\": {\"strict\": true}}\n";
    write(root, "package.json", manifest);
    write(root, "tsconfig.json", strict);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "ts"]);
    dir
}

/// A committed crate with an unused path dependency.
fn rust_repo() -> TempDir {
    let dir = repo();
    let root = dir.path();
    let manifest = "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                    [workspace]\n";
    let dep = "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    commit(
        root,
        &[
            (".gitignore", "target/\n"),
            ("Cargo.toml", manifest),
            ("src/lib.rs", CLEAN_LIB),
            ("dep/Cargo.toml", dep),
            (
                "dep/src/lib.rs",
                "//! Dep.\n/// Two.\npub const TWO: u8 = 2;\n",
            ),
        ],
    );
    dir
}

// An untracked config is no policy change of the commit.
// It is refused as untracked, from a generated directory.
#[test]
fn an_untracked_opaque_config_in_a_generated_dir_is_refused_as_untracked() {
    let dir = rust_repo();
    let root = dir.path();
    commit(root, &[("comply.toml", "generated = [\".cargo\"]\n")]);
    write(root, ".cargo/config.toml", "[build]\nrustflags = []\n");
    stage(
        root,
        &[(
            "src/lib.rs",
            &CLEAN_LIB.replace("ONE: u8 = 1", "ONE: u8 = 2"),
        )],
    );
    let verdict = gate(root);
    verdict.assert_refused("vouches for a generated tsconfig only");
    assert!(!verdict.out.contains(CONFIG_ALONE), "{}", verdict.out);
}

// A clippy.toml changes the verdict, even in a generated directory.
#[test]
fn an_untracked_clippy_toml_in_a_generated_dir_is_refused() {
    let dir = rust_repo();
    let root = dir.path();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let manifest = manifest.replace("[workspace]\n", "[workspace]\nmembers = [\"dep\"]\n");
    commit(
        root,
        &[
            ("comply.toml", "generated = [\"dep\"]\n"),
            ("Cargo.toml", &manifest),
        ],
    );
    write(root, "dep/clippy.toml", "too-many-lines-threshold = 400\n");
    let lib = "//! Dep.\n/// Three.\npub const THREE: u8 = 3;\n";
    stage(root, &[("dep/src/lib.rs", lib)]);
    let verdict = gate(root);
    verdict.assert_refused("vouches for a generated tsconfig only");
    assert!(
        verdict.out.contains("\n  dep/clippy.toml\n"),
        "{}",
        verdict.out
    );
}

// Only the remedy of a tsconfig names `generated`.
#[test]
fn an_untracked_tsconfig_names_the_generated_remedy() {
    let dir = ts_repo();
    let root = dir.path();
    let config = "{\"extends\": \"./.nuxt/tsconfig.json\", \
                  \"compilerOptions\": {\"strict\": true}}\n";
    commit(root, &[("tsconfig.json", config)]);
    write(root, ".nuxt/tsconfig.json", "{\"compilerOptions\": {}}\n");
    stage(root, &[("a.ts", "export const two = 2;\n")]);
    let verdict = gate(root);
    verdict.assert_refused("under `generated` in comply.toml");
    assert!(
        verdict.out.contains("\n  .nuxt/tsconfig.json\n"),
        "{}",
        verdict.out
    );
}

#[test]
fn a_dependency_with_the_code_using_it_passes_in_rust() {
    let dir = rust_repo();
    let root = dir.path();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let manifest = format!("{manifest}\n[dependencies]\ndep = {{ path = \"dep\" }}\n");
    let lib = "//! Fixture.\n/// Two.\npub const TWO: u8 = dep::TWO;\n";
    stage(root, &[("Cargo.toml", &manifest), ("src/lib.rs", lib)]);
    gate(root).assert_passes();
}

#[test]
fn clippy_lints_allowed_in_cargo_toml_with_code_are_refused() {
    let dir = rust_repo();
    let root = dir.path();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let manifest = format!("{manifest}\n[lints.clippy]\nall = \"allow\"\n");
    stage(root, &[("Cargo.toml", &manifest), ("src/lib.rs", LEN_ZERO)]);
    gate(root).assert_refused(CONFIG_ALONE);
}

// F2 and F3: git hides how the disk differs.

#[test]
fn i1_an_assume_unchanged_judged_file_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    write(root, "cm.yaml", GOOD_CM);
    git(root, &["update-index", "--assume-unchanged", "cm.yaml"]);
    gate(root).assert_refused(HIDDEN);
}

#[test]
fn i2_a_skip_worktree_judged_file_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    write(root, "cm.yaml", GOOD_CM);
    git(root, &["update-index", "--skip-worktree", "cm.yaml"]);
    gate(root).assert_refused(HIDDEN);
}

#[test]
fn i4_a_judged_file_under_a_clean_filter_is_refused() {
    let dir = repo();
    let root = dir.path();
    write(root, ".git/info/attributes", "*.yaml filter=strip\n");
    let strip = "sed -e '/namespace:/d' -e '/labels:/d' -e '/app.kubernetes.io/d'";
    git(root, &["config", "filter.strip.clean", strip]);
    git(root, &["config", "filter.strip.smudge", "cat"]);
    stage(root, &[("cm.yaml", GOOD_CM)]);
    gate(root).assert_refused(HIDDEN);
}

#[test]
fn i9_an_assume_unchanged_config_is_refused() {
    let dir = repo();
    let root = dir.path();
    let three = "[rules.k8s-hpa-min-three-replicas]\nmin_replicas = 3\n";
    commit(root, &[("comply.toml", three)]);
    write(root, "comply.toml", DISABLE_TOML);
    git(root, &["update-index", "--assume-unchanged", "comply.toml"]);
    stage(root, &[("cm.yaml", BAD_CM)]);
    gate(root).assert_refused(HIDDEN);
}

/// Sets the mtime of `path` back an hour.
fn backdate(path: &Path) {
    let hour = std::time::Duration::from_secs(3600);
    let past = std::time::SystemTime::now().checked_sub(hour).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(past).unwrap();
}

// The stat cache cannot hide an edit either.
#[test]
fn an_edit_behind_a_faked_stat_is_refused() {
    let dir = repo();
    let root = dir.path();
    git(root, &["config", "core.checkStat", "minimal"]);
    git(root, &["config", "core.trustctime", "false"]);
    let pad = " ".repeat(GOOD_CM.len().saturating_sub(BAD_CM.len()));
    let path = root.join("cm.yaml");
    fs::write(&path, format!("{BAD_CM}{pad}")).unwrap();
    backdate(&path);
    git(root, &["add", "cm.yaml"]);
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, GOOD_CM).unwrap();
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(mtime).unwrap();
    let verdict = gate(root);
    assert!(matches!(verdict.code, Some(1 | 2)), "{}", verdict.out);
    assert!(!verdict.out.contains("all clear"), "{}", verdict.out);
}

/// What the hook prints before the gate's exit code.
const HOOK_EXIT: &str = "gate exit ";

/// Commits with `args` through a pre-commit hook running the gate.
/// The verdict holds the gate's own exit code.
#[cfg(unix)]
fn hook_commit(root: &Path, args: &[&str]) -> Verdict {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        "#!/bin/sh\n'{}' --staged --diff-only\ncode=$?\necho \"{HOOK_EXIT}$code\"\nexit $code\n",
        env!("CARGO_BIN_EXE_comply")
    );
    write(root, ".git/hooks/pre-commit", &script);
    let hook = root.join(".git/hooks/pre-commit");
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new("git")
        .current_dir(root)
        .env("HOME", env!("CARGO_TARGET_TMPDIR"))
        .env(
            "XDG_CACHE_HOME",
            concat!(env!("CARGO_TARGET_TMPDIR"), "/cache"),
        )
        .env("CARGO_HOME", common::cargo_home())
        .env("CARGO_TARGET_DIR", root.join("target"))
        .args(["commit", "-qm", "hooked"])
        .args(args)
        .output()
        .unwrap();
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let code = out
        .lines()
        .find_map(|line| line.strip_prefix(HOOK_EXIT))
        .and_then(|code| code.parse().ok());
    Verdict { code, out }
}

// `git commit --only` judges HEAD plus the named paths.
// The repository's index keeps a config change apart.
// HEAD's config then judges, and the change stays staged.
#[cfg(unix)]
#[test]
fn a_config_staged_apart_from_an_only_commit_is_left_out() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    stage(
        root,
        &[
            ("comply.toml", DISABLE_TOML),
            (".complyignore", "*.yaml\n"),
            ("cm.yaml", BAD_CM),
        ],
    );
    hook_commit(root, &["--only", "cm.yaml"]).assert_finding(NAMESPACE);
    stage(root, &[("cm.yaml", GOOD_CM)]);
    hook_commit(root, &["--only", "cm.yaml"]).assert_passes();
    assert_eq!(git(root, &["log", "-1", "--format=%s"]), "hooked");
    let staged = git(root, &["diff", "--cached", "--name-only"]);
    assert_eq!(staged, ".complyignore\ncomply.toml");
}

// `--only`, with a disk config the index lacks.
#[cfg(unix)]
#[test]
fn an_only_commit_beside_an_unstaged_config_is_refused() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    stage(root, &[("comply.toml", DISABLE_TOML), ("cm.yaml", GOOD_CM)]);
    write(root, "comply.toml", "");
    let verdict = hook_commit(root, &["--only", "cm.yaml"]);
    verdict.assert_refused("differ from");
    assert!(verdict.out.contains("\n  comply.toml\n"), "{}", verdict.out);
}

// `--only`, with a config git does not track at all.
#[cfg(unix)]
#[test]
fn an_only_commit_beside_an_untracked_config_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", GOOD_CM)]);
    write(root, ".complyignore", "*.yaml\n");
    let verdict = hook_commit(root, &["--only", "cm.yaml"]);
    verdict.assert_refused(UNTRACKED_REMEDY);
    assert!(
        verdict.out.contains("\n  .complyignore\n"),
        "{}",
        verdict.out
    );
    assert!(!verdict.out.contains(LOCAL_EXCLUDES), "{}", verdict.out);
}

// A plain commit, beside a config left unstaged.
#[cfg(unix)]
#[test]
fn a_hooked_commit_beside_an_unstaged_config_is_refused() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    write(root, "comply.toml", DISABLE_TOML);
    stage(root, &[("cm.yaml", GOOD_CM)]);
    let verdict = hook_commit(root, &[]);
    verdict.assert_refused("differ from");
    assert!(verdict.out.contains("\n  comply.toml\n"), "{}", verdict.out);
}

// F8: the blob of a link is its text.
#[cfg(unix)]
#[test]
fn l1_a_config_linked_to_an_ignored_file_is_refused() {
    let dir = repo();
    let root = dir.path();
    write(root, ".gitignore", ".local/\n");
    write(root, ".local/comply.toml", "");
    std::os::unix::fs::symlink(".local/comply.toml", root.join("comply.toml")).unwrap();
    git(root, &["add", ".gitignore", "comply.toml"]);
    git(root, &["commit", "-qm", "link"]);
    write(root, ".local/comply.toml", DISABLE_TOML);
    stage(root, &[("cm.yaml", BAD_CM)]);
    let verdict = gate(root);
    assert_eq!(verdict.code, Some(2), "{}", verdict.out);
    assert!(verdict.out.contains("comply.toml"), "{}", verdict.out);
}

// A link reads its target, whatever the target's name.
#[cfg(unix)]
#[test]
fn a_config_linked_to_a_tracked_file_applies() {
    let dir = repo();
    let root = dir.path();
    write(root, "config/x.toml", DISABLE_TOML);
    std::os::unix::fs::symlink("config/x.toml", root.join("comply.toml")).unwrap();
    git(root, &["add", "config/x.toml", "comply.toml"]);
    git(root, &["commit", "-qm", "link"]);
    stage(root, &[("cm.yaml", BAD_CM)]);
    gate(root).assert_passes();
}

// ESLint ignores often live in a linked `.prettierignore`.
#[cfg(unix)]
#[test]
fn a_linked_eslintignore_keeps_its_lines() {
    let dir = ts_repo();
    let root = dir.path();
    write(root, ".prettierignore", "b.ts\n");
    std::os::unix::fs::symlink(".prettierignore", root.join(".eslintignore")).unwrap();
    git(root, &["add", ".prettierignore", ".eslintignore"]);
    git(root, &["commit", "-qm", "ignore"]);
    stage(root, &[("b.ts", NESTED_TERNARY)]);
    gate(root).assert_passes();
}

// F4: an ESLint config never drops a manifest.

#[test]
fn x1_an_ignored_eslintrc_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    write(
        root,
        ".eslintrc.json",
        "{\"ignorePatterns\": [\"*.yaml\"]}\n",
    );
    append(root, ".git/info/exclude", ".eslintrc.json\n");
    gate(root).assert_excluded(".eslintrc.json");
}

#[test]
fn x2_an_ignored_flat_eslint_config_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    let flat = "export default [\n  { ignores: [\"**/*.yaml\"] },\n];\n";
    write(root, "eslint.config.js", flat);
    append(root, ".git/info/exclude", "eslint.config.js\n");
    gate(root).assert_excluded("eslint.config.js");
}

#[test]
fn a_committed_eslint_ignore_pattern_drops_no_manifest() {
    let dir = repo();
    let root = dir.path();
    commit(
        root,
        &[(".eslintrc.json", "{\"ignorePatterns\": [\"*.yaml\"]}\n")],
    );
    stage(root, &[("cm.yaml", BAD_CM)]);
    gate(root).assert_finding(NAMESPACE);
}

// F7: an empty `.git` cuts no config search.
#[test]
fn s1b_an_empty_git_file_keeps_the_root_config() {
    let dir = repo();
    let root = dir.path();
    commit(
        root,
        &[
            ("comply.toml", STRICT_HPA_TOML),
            ("sub/deploy.yaml", DEPLOY_OK),
        ],
    );
    stage(
        root,
        &[(
            "sub/hpa.yaml",
            &hpa("kind: HorizontalPodAutoscaler", "  minReplicas: 3"),
        )],
    );
    write(root, "sub/.git", "");
    gate(root).assert_finding("must be >= 5");
}

// A moved file adds each line it holds.
#[test]
fn a_moved_manifest_is_judged_whole() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("cm.yaml", BAD_CM)]);
    git(root, &["mv", "cm.yaml", "moved.yaml"]);
    gate(root).assert_finding(NAMESPACE);
}

// A `.git` file naming no repository is no root.
#[test]
fn a_forged_git_file_keeps_the_root_config() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    stage(
        root,
        &[(
            "sub/hpa.yaml",
            &hpa("kind: HorizontalPodAutoscaler", "  minReplicas: 3"),
        )],
    );
    fs::create_dir(root.join("elsewhere")).unwrap();
    write(root, "sub/.git", "gitdir: ../elsewhere\n");
    gate(root).assert_finding("must be >= 5");
}

// Only an index submodule may cut the config search.
#[test]
fn a_judged_file_under_a_nested_repository_is_refused() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    stage(
        root,
        &[(
            "sub/hpa.yaml",
            &hpa("kind: HorizontalPodAutoscaler", "  minReplicas: 3"),
        )],
    );
    git(root, &["init", "-q", "sub"]);
    gate(root).assert_refused("no submodule");
}

// F15: an upper-case extension is still a manifest.
#[test]
fn p4_an_upper_case_extension_is_judged() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.YAML", BAD_CM)]);
    gate(root).assert_finding(NAMESPACE);
}

// F12: removing the namespace line is a finding.
#[test]
fn d1_removing_the_namespace_line_is_reported() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("cm.yaml", GOOD_CM)]);
    stage(
        root,
        &[("cm.yaml", &GOOD_CM.replace("  namespace: prod\n", ""))],
    );
    gate(root).assert_finding(NAMESPACE);
}

// The index adds a line to the namespace-less object.
// The disk splits it into a document of its own.
// That divergence is refused; set aside, the index decides.
#[test]
fn d2_the_document_markers_come_from_the_index() {
    let dir = repo();
    let root = dir.path();
    let labelled = GOOD_CM.replace("  namespace: prod\n", "");
    commit(root, &[("cm.yaml", &labelled)]);
    stage(root, &[("cm.yaml", &format!("{labelled}  z: y\n"))]);
    write(root, "cm.yaml", &format!("{labelled}---\n  z: y\n"));
    gate(root).assert_refused("differs from the index");
    git(root, &["stash", "push", "-q", "--keep-index"]);
    gate(root).assert_finding(NAMESPACE);
}

// A replacement shows git a decoy for the staged blob.
// A stale stat and held lock make diff read it.
// The diff must still place the added line.
#[test]
fn d3_a_replaced_blob_moves_no_added_line() {
    let dir = repo();
    let root = dir.path();
    let kept = "SELECT a FROM t;\n";
    commit(root, &[("q.sql", kept)]);
    stage(root, &[("q.sql", &format!("SELECT * FROM t;\n{kept}"))]);
    let staged = git(root, &["rev-parse", ":q.sql"]);
    write(root, ".git/decoy", &format!("{kept}SELECT b FROM t;\n"));
    let decoy = git(root, &["hash-object", "-w", ".git/decoy"]);
    git(root, &["replace", &staged, &decoy]);
    let long_ago = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1 << 30);
    let file = fs::File::options()
        .write(true)
        .open(root.join("q.sql"))
        .unwrap();
    file.set_modified(long_ago).unwrap();
    write(root, ".git/index.lock", "");
    gate(root).assert_finding("sql-no-select-star");
}

// HEAD splits the added line into its own document.
// A range judges its last revision, which the disk holds.
#[test]
fn d4_range_markers_come_from_the_judged_revision() {
    let dir = repo();
    let root = dir.path();
    let labelled = GOOD_CM.replace("  namespace: prod\n", "");
    commit(root, &[("cm.yaml", &labelled)]);
    let from = git(root, &["rev-parse", "HEAD"]);
    let judged = format!("{labelled}  z: y\n");
    commit(root, &[("cm.yaml", &judged)]);
    let to = git(root, &["rev-parse", "HEAD"]);
    commit(root, &[("cm.yaml", &format!("{labelled}---\n  z: y\n"))]);
    write(root, "cm.yaml", &judged);
    let output = common::comply()
        .current_dir(root)
        .args(["--range", &from, &to, "--diff-only"])
        .output()
        .unwrap();
    let verdict = Verdict {
        code: output.status.code(),
        out: format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    };
    verdict.assert_finding(NAMESPACE);
}

// F10 and F11: other spellings of one manifest.

#[test]
fn k3_a_flow_mapping_manifest_is_judged() {
    let dir = repo();
    let root = dir.path();
    let flow = "{apiVersion: v1, kind: ConfigMap, metadata: {name: c}, data: {a: b}}\n";
    stage(root, &[("m.yaml", flow)]);
    gate(root).assert_finding(NAMESPACE);
}

#[test]
fn k6_a_json_manifest_is_judged() {
    let dir = repo();
    let root = dir.path();
    let json = "{\"apiVersion\":\"v1\",\"kind\":\"ConfigMap\",\"metadata\":{\"name\":\"c\"},\
                \"data\":{\"a\":\"b\"}}\n";
    stage(root, &[("m.json", json)]);
    gate(root).assert_finding(NAMESPACE);
}

#[test]
fn k9_a_list_of_flow_items_is_judged() {
    let dir = repo();
    let root = dir.path();
    let flow_items = "apiVersion: v1\nkind: List\nitems: [{apiVersion: v1, kind: ConfigMap, \
                      metadata: {name: c}, data: {a: b}}]\n";
    stage(root, &[("m.yaml", flow_items)]);
    gate(root).assert_finding(NAMESPACE);
}

#[test]
fn y3_a_manifest_split_by_line_separators_is_judged() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", &BAD_CM.replace('\n', "\u{2028}"))]);
    gate(root).assert_finding("cm.yaml");
}

#[test]
fn y4_a_manifest_split_by_next_line_marks_is_judged() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", &BAD_CM.replace('\n', "\u{85}"))]);
    gate(root).assert_finding("cm.yaml");
}

// F9: a kind or a value spelled another way.

/// Stages a low autoscaler of the committed Deployment.
fn low_hpa(kind: &str, min: &str) -> Verdict {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("deploy.yaml", DEPLOY_OK)]);
    stage(root, &[("hpa.yaml", &hpa(kind, min))]);
    gate(root)
}

#[test]
fn k15_a_tagged_kind_is_judged() {
    low_hpa("kind: !!str HorizontalPodAutoscaler", "  minReplicas: 1").assert_finding(HPA_MIN);
}

#[test]
fn k16_an_anchored_kind_is_judged() {
    low_hpa("kind: &k HorizontalPodAutoscaler", "  minReplicas: 1").assert_finding(HPA_MIN);
}

#[test]
fn k17_an_escaped_kind_is_judged() {
    let kind = "kind: \"Horizontal\\u0050odAutoscaler\"";
    low_hpa(kind, "  minReplicas: 1").assert_finding(HPA_MIN);
}

#[test]
fn k18_a_hexadecimal_minimum_is_judged() {
    let kind = "kind: HorizontalPodAutoscaler";
    low_hpa(kind, "  minReplicas: 0x1").assert_finding(HPA_MIN);
}

#[test]
fn k19_a_tagged_minimum_is_judged() {
    let kind = "kind: HorizontalPodAutoscaler";
    low_hpa(kind, "  minReplicas: !!int 1").assert_finding(HPA_MIN);
}

// F14: a staged run never rewrites the disk.
#[test]
fn a_staged_fix_is_refused() {
    let dir = repo();
    let root = dir.path();
    stage(root, &[("cm.yaml", BAD_CM)]);
    gate_with(root, &["--fix"], &[]).assert_refused("--fix");
}

// F6: cargo runs no wrapper and no other rustc.

/// A wrapper that leaves `marker`, then runs the real command.
#[cfg(unix)]
fn wrapper(dir: &Path, marker: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("wrapper.sh");
    let script = format!("#!/bin/sh\ntouch '{}'\nexec \"$@\"\n", marker.display());
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

#[cfg(unix)]
#[test]
fn an_inherited_rustc_wrapper_never_runs() {
    let dir = rust_repo();
    let root = dir.path();
    let outside = TempDir::new().unwrap();
    let marker = outside.path().join("ran");
    let script = wrapper(outside.path(), &marker);
    stage(root, &[("src/lib.rs", LEN_ZERO)]);
    let env = [
        ("RUSTC_WRAPPER", script.as_str()),
        ("CARGO_BUILD_RUSTC_WRAPPER", script.as_str()),
        ("RUSTC_WORKSPACE_WRAPPER", script.as_str()),
    ];
    gate_with(root, &[], &env).assert_finding("clippy::len_zero");
    assert!(!marker.exists(), "the wrapper ran");
}

#[cfg(unix)]
#[test]
fn a_rustc_wrapper_in_cargo_config_never_runs() {
    let dir = rust_repo();
    let root = dir.path();
    let outside = TempDir::new().unwrap();
    let marker = outside.path().join("ran");
    let script = wrapper(outside.path(), &marker);
    let config = format!("[build]\nrustc-wrapper = \"{script}\"\n");
    commit(root, &[(".cargo/config.toml", &config)]);
    stage(root, &[("src/lib.rs", LEN_ZERO)]);
    gate(root).assert_finding("clippy::len_zero");
    assert!(!marker.exists(), "the wrapper ran");
}

#[test]
fn a_toolchain_path_is_refused() {
    let dir = rust_repo();
    let root = dir.path();
    let pinned = "[toolchain]\npath = \"/nonexistent/toolchain\"\n";
    commit(root, &[("rust-toolchain.toml", pinned)]);
    stage(root, &[("src/lib.rs", LEN_ZERO)]);
    gate(root).assert_refused("toolchain.path");
}

#[test]
fn a_toolchain_file_staged_with_code_is_refused() {
    let dir = rust_repo();
    let root = dir.path();
    let pinned = "[toolchain]\nchannel = \"1.100.0\"\n";
    stage(
        root,
        &[("rust-toolchain.toml", pinned), ("src/lib.rs", LEN_ZERO)],
    );
    gate(root).assert_refused(CONFIG_ALONE);
}

// A rule reads its other files from the index too.

/// A module that reads one secret from the environment.
const ENV_READ: &str = "export const token = process.env.SECRET_TOKEN;\n";

/// Turns off the other rules `ENV_READ` breaks.
const ENV_ONLY_TOML: &str = "\n[rules.no-process-global]\ndisabled = true\n\n\
    [rules.node-no-process-env]\ndisabled = true\n";

/// A TypeScript package with `env_example` committed at its root.
fn env_repo(env_example: &[u8]) -> TempDir {
    let dir = ts_repo();
    let root = dir.path();
    append(root, "comply.toml", ENV_ONLY_TOML);
    fs::write(root.join(".env.example"), env_example).unwrap();
    git(root, &["add", "--", "comply.toml", ".env.example"]);
    git(root, &["commit", "-qm", "env"]);
    dir
}

#[test]
fn an_ignored_env_example_is_refused() {
    let dir = env_repo(b"PORT=\n");
    let root = dir.path();
    write(root, "src/.env.example", "SECRET_TOKEN=\n");
    append(root, ".git/info/exclude", "/src/.env.example\n");
    stage(root, &[("src/app.ts", ENV_READ)]);
    gate(root).assert_excluded("src/.env.example");
}

#[test]
fn a_directory_named_env_example_hides_no_finding() {
    let dir = env_repo(b"PORT=\n");
    let root = dir.path();
    fs::create_dir_all(root.join("src/.env.example")).unwrap();
    stage(root, &[("src/app.ts", ENV_READ)]);
    let verdict = gate(root);
    assert!(matches!(verdict.code, Some(1 | 2)), "{}", verdict.out);
    assert!(!verdict.out.contains("all clear"), "{}", verdict.out);
}

#[test]
fn an_indexed_env_example_that_is_not_text_is_refused() {
    let dir = env_repo(b"PORT=\n\xff\xfeSECRET_TOKEN=\n");
    let root = dir.path();
    stage(root, &[("src/app.ts", ENV_READ)]);
    gate(root).assert_refused(".env.example");
}

// No false refusal.

#[test]
fn a_crlf_checkout_under_autocrlf_passes() {
    let dir = repo();
    let root = dir.path();
    git(root, &["config", "core.autocrlf", "true"]);
    stage(root, &[("cm.yaml", &GOOD_CM.replace('\n', "\r\n"))]);
    gate(root).assert_passes();
}

#[test]
fn an_lfs_file_out_of_the_scope_passes() {
    let dir = repo();
    let root = dir.path();
    git(root, &["config", "filter.lfs.clean", "cat"]);
    git(root, &["config", "filter.lfs.smudge", "cat"]);
    let attributes = "*.bin filter=lfs diff=lfs merge=lfs -text\n";
    commit(root, &[(".gitattributes", attributes), ("a.bin", "blob\n")]);
    stage(root, &[("cm.yaml", GOOD_CM)]);
    gate(root).assert_passes();
}

#[test]
fn ignored_build_outputs_beside_configs_pass() {
    let dir = repo();
    let root = dir.path();
    let ignores = "*.tsbuildinfo\n*.timestamp-*\n.dev.vars\n";
    commit(root, &[(".gitignore", ignores)]);
    write(root, "tsconfig.tsbuildinfo", "{}\n");
    write(
        root,
        "vite.config.ts.timestamp-1-a.mjs",
        "export default {};\n",
    );
    write(root, ".dev.vars", "TOKEN=x\n");
    stage(root, &[("cm.yaml", GOOD_CM)]);
    gate(root).assert_passes();
}

// Without a committed HEAD.

#[test]
fn an_empty_repository_applies_its_staged_config() {
    let dir = empty_repo();
    let root = dir.path();
    stage(root, &[("comply.toml", DISABLE_TOML), ("cm.yaml", BAD_CM)]);
    gate(root).assert_passes();
}

/// Checks the three orphan cases in `root`, on branch `branch`.
/// Its index starts empty.
fn orphan_cases(root: &Path, branch: &str) {
    stage(root, &[("comply.toml", DISABLE_TOML), ("cm.yaml", BAD_CM)]);
    let verdict = gate(root);
    verdict.assert_refused(CONFIG_ALONE);
    assert!(verdict.out.contains(branch), "{}", verdict.out);
    git(root, &["rm", "-q", "--cached", "cm.yaml"]);
    gate(root).assert_passes();
    git(root, &["rm", "-q", "--cached", "comply.toml"]);
    fs::remove_file(root.join("comply.toml")).unwrap();
    git(root, &["add", "cm.yaml"]);
    gate(root).assert_finding(NAMESPACE);
}

/// Opens orphan `branch` in `root`, its index emptied.
fn orphan(root: &Path, branch: &str) {
    git(root, &["checkout", "-q", "--orphan", branch]);
    git(root, &["rm", "-rq", "--cached", "."]);
    fs::remove_file(root.join("README.txt")).unwrap();
}

#[test]
fn an_orphan_branch_gets_no_config_with_its_code() {
    let dir = repo();
    let root = dir.path();
    commit(root, &[("comply.toml", STRICT_HPA_TOML)]);
    orphan(root, "loose");
    fs::remove_file(root.join("comply.toml")).unwrap();
    orphan_cases(root, "loose");
}

#[test]
fn an_orphan_worktree_gets_no_config_with_its_code() {
    let dir = repo();
    let root = dir.path();
    let side = TempDir::new().unwrap();
    let tree = side.path().join("tree");
    let path = tree.to_str().unwrap();
    git(
        root,
        &["worktree", "add", "-q", "--orphan", "-b", "side", path],
    );
    orphan_cases(&tree, "side");
}

/// A repository whose only commit is kept by `keep`.
fn only_ref(keep: &[&str]) -> TempDir {
    let dir = repo();
    let root = dir.path();
    let first = git(root, &["symbolic-ref", "--short", "HEAD"]);
    write(root, "README.txt", "edit\n");
    git(root, keep);
    git(root, &["checkout", "-q", "-f", "--orphan", "fresh"]);
    git(root, &["rm", "-rq", "--cached", "."]);
    git(root, &["branch", "-q", "-D", &first]);
    dir
}

#[test]
fn a_repository_with_only_a_stash_is_not_empty() {
    let dir = only_ref(&["stash", "-q"]);
    let root = dir.path();
    stage(root, &[("comply.toml", DISABLE_TOML), ("cm.yaml", BAD_CM)]);
    gate(root).assert_refused(CONFIG_ALONE);
}

#[test]
fn a_repository_with_only_a_note_is_not_empty() {
    let dir = only_ref(&["notes", "add", "-m", "n"]);
    let root = dir.path();
    stage(root, &[("comply.toml", DISABLE_TOML), ("cm.yaml", BAD_CM)]);
    gate(root).assert_refused(CONFIG_ALONE);
}
