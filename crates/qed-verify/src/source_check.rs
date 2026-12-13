//! `fetch:publication-source`: what a public repository holds at a commit, for publishing verified
//! batch items (ADR 0045, `docs/verification.md`, "Publication sources").
//!
//! One step, run like every fetch step, fetches the commit's trees without their files, the
//! root licence and notice files, and the commit history of the repository's branches and tags.
//! It runs git and nothing from the repository. The trusted side then reads what the step wrote
//! with bounded sizes and believes none of it until it hashes: the commit object must hash to the
//! commit asked for, every tree to its id, and each licence or notice file to the blob id its
//! path has in those trees ([`qed_core::git`]). The one fact it takes from git is whether the
//! commit is on a branch or tag; that decides whether to publish, never a verdict.

use std::collections::BTreeMap;
use std::io::BufReader;
use std::path::Path;
use std::time::Duration;

use qed_core::git::{self, ObjectError};
use qed_core::licence;

use crate::local::{self, Command, Stage};
use crate::pipeline::Executor;

/// The step's name, as logs and metrics give it.
pub const STEP: &str = "fetch:publication-source";
const MAX_COMMIT_BYTES: usize = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Exit codes of the step's script that say what failed.
const UNREACHABLE: i32 = 10;
const NO_COMMIT: i32 = 11;
const NO_REFS: i32 = 12;
const NO_ROOT_FILE: i32 = 13;

/// The step's script: `$1` the repository, `$2` the commit, `$3` the directory for what the
/// trusted side reads. Hooks are off, redirects are not followed, no submodule is fetched, and
/// `GIT_ALLOW_PROTOCOL` (set by the caller) names the one protocol git may use. Every git command
/// that fails ends the step with its own code. The tree fetch has no blobs; each root licence or
/// notice blob is fetched by its id. The second fetch takes only branches and tags, into a bare
/// repository, so that a branch named like the default one is fetched too, and a commit that
/// exists only in a fork or a pull request is not among them. The lookup lists the commits of that
/// history and never names the commit to git: in a partial clone, git fetches an object it lacks
/// by its hash, and GitHub serves a fork's commit through its parent.
const SCRIPT: &str = r#"set -eu
url=$1 commit=$2 out=$3
g() { git -c core.hooksPath=/dev/null -c http.followRedirects=false -c fetch.recurseSubmodules=false -c init.defaultBranch=main "$@"; }
g ls-remote --quiet "$url" HEAD > /dev/null || exit 10
g init --quiet --bare tree
cd tree
g remote add origin "$url"
g fetch --quiet --no-tags --filter=blob:none --depth=1 origin "$commit" || exit 11
g cat-file commit "$commit" > "$out/commit"
g rev-parse "$commit^{tree}" > ../tree-ids
g ls-tree -r -d --format='%(objectname)' "$commit" >> ../tree-ids
g cat-file --batch < ../tree-ids > "$out/trees"
for f in LICENSE LICENSE.md LICENSE.txt LICENCE COPYING NOTICE NOTICE.md NOTICE.txt; do
  entry=$(g ls-tree --format='%(objectmode) %(objectname)' "$commit" -- "$f") || exit 13
  case $entry in
    "100644 "*|"100755 "*|"100664 "*) g cat-file blob "${entry#* }" > "$out/root.$f" || exit 13 ;;
  esac
done
cd ..
g init --quiet --bare refs
cd refs
g remote add origin "$url"
g fetch --quiet --no-tags --filter=tree:0 origin '+refs/heads/*:refs/heads/*' '+refs/tags/*:refs/tags/*' || exit 12
g rev-list --all > ../history
if grep -Fqx "$commit" ../history; then echo yes > "$out/on-branch-or-tag"; fi
"#;

/// The licence QED recognised at the repository's root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Licence {
    /// The SPDX identifier.
    pub spdx: &'static str,
    pub path: String,
    pub blob: String,
    pub sha256: String,
}

/// The repository's notice, shown with its items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub path: String,
    pub text: String,
    pub blob: String,
}

/// What the repository holds at the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmed {
    /// The blob id of every regular `.lean` file, by path from the root.
    pub lean_files: BTreeMap<String, String>,
    /// Regular files of the commit, all kinds.
    pub files: usize,
    pub licence: Licence,
    pub notice: Option<Notice>,
}

/// The result of a check. A fault (no network, a timeout, objects that do not hash) is an error
/// instead: the check is tried again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    Confirmed(Confirmed),
    Refused {
        reason: &'static str,
        detail: String,
    },
}

fn refused(reason: &'static str, detail: impl Into<String>) -> Checked {
    Checked::Refused {
        reason,
        detail: detail.into(),
    }
}

/// Run the step in `work` (a run directory the executor accepts, emptied by the caller) and read
/// what it wrote. `repository` is an HTTPS URL the caller checked; git uses no other protocol.
pub async fn check(
    executor: &dyn Executor,
    work: &Path,
    repository: &str,
    commit: &str,
) -> anyhow::Result<Checked> {
    anyhow::ensure!(
        repository.starts_with("https://"),
        "a source check reads a repository over HTTPS"
    );
    run(executor, work, repository, commit, "https", None).await
}

/// [`check`] of a repository on this machine, read through `file://`. Tests use it; production
/// reads only HTTPS.
#[doc(hidden)]
pub async fn check_local(
    executor: &dyn Executor,
    work: &Path,
    repository: &Path,
    commit: &str,
) -> anyhow::Result<Checked> {
    let url = format!("file://{}", repository.display());
    // Another git, such as the verify image's, from its `git-core` directory.
    let git = std::env::var("QED_TEST_GIT_EXEC_PATH").ok();
    run(executor, work, &url, commit, "file", git.as_deref()).await
}

async fn run(
    executor: &dyn Executor,
    work: &Path,
    repository: &str,
    commit: &str,
    protocol: &str,
    git_exec_path: Option<&str>,
) -> anyhow::Result<Checked> {
    anyhow::ensure!(
        git::is_object_id(commit),
        "a source check needs a full commit"
    );
    let out = work.join("out");
    let scratch = work.join("scratch");
    std::fs::create_dir_all(&out)?;
    std::fs::create_dir_all(&scratch)?;
    let mut env = vec![
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("GIT_ALLOW_PROTOCOL".into(), protocol.into()),
        ("HOME".into(), scratch.display().to_string()),
    ];
    if let Some(dir) = git_exec_path {
        env[0].1 = format!("{dir}:/usr/bin:/bin");
        env.push(("GIT_EXEC_PATH".into(), dir.into()));
    }
    let mut cmd = Command {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            SCRIPT.into(),
            "fetch".into(),
            repository.into(),
            commit.into(),
            out.display().to_string(),
        ],
        env,
        cwd: scratch.clone(),
        rw: vec![out.clone()],
        scratch: vec![scratch],
        network: true,
        timeout: TIMEOUT,
        // The history of every branch and tag is one pack: 99 MB for Left to Solve.
        max_file_bytes: 1 << 30,
        stage: Stage::Fetch,
        ..Default::default()
    };
    if protocol == "https" {
        crate::pipeline::fetch_network_env(&mut cmd, work)?;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(local::LOG_QUEUE_CHUNKS);
    let drain = async move {
        let mut head = Vec::new();
        while let Some(chunk) = rx.recv().await {
            if head.len() < 64 * 1024 {
                head.extend_from_slice(&chunk[..chunk.len().min(64 * 1024 - head.len())]);
            }
        }
        head
    };
    let (outcome, head) = tokio::join!(executor.run(cmd, tx), drain);
    let outcome = outcome?;
    let log = String::from_utf8_lossy(&head);
    let last = log
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .chars()
        .take(300)
        .collect::<String>();
    match outcome.exit_code {
        Some(0) if !outcome.timed_out => {}
        Some(UNREACHABLE) if !outcome.timed_out => {
            return match unreadable(&log) {
                Some(refusal) => Ok(refusal),
                None => anyhow::bail!("{STEP}: the repository did not answer: {last}"),
            };
        }
        Some(NO_COMMIT) if log.contains("not our ref") => {
            return Ok(refused(
                "commit_not_found",
                format!("the repository has no commit {commit}"),
            ));
        }
        Some(NO_COMMIT) => anyhow::bail!("{STEP}: the commit could not be fetched: {last}"),
        Some(NO_REFS) => {
            anyhow::bail!("{STEP}: the branches and tags could not be fetched: {last}")
        }
        Some(NO_ROOT_FILE) => {
            anyhow::bail!("{STEP}: a licence or notice file could not be read: {last}")
        }
        _ => anyhow::bail!(
            "{STEP} ended with {:?}{}: {last}",
            outcome.exit_code,
            if outcome.timed_out {
                " at its time limit"
            } else {
                ""
            }
        ),
    }
    read(&out, commit).map_err(|e| anyhow::anyhow!("{STEP}: {e}"))
}

/// A refusal for a repository git could not list: one that does not exist, is not public or has
/// moved. `None` for anything else, such as a failed connection, which is tried again.
fn unreadable(log: &str) -> Option<Checked> {
    let l = log.to_ascii_lowercase();
    if [
        "returned error: 301",
        "returned error: 302",
        "returned error: 307",
        "returned error: 308",
    ]
    .iter()
    .any(|s| l.contains(s))
    {
        return Some(refused(
            "repository_moved",
            "the repository's URL redirects elsewhere, as GitHub answers for a renamed or moved repository; publish from its current URL",
        ));
    }
    let gone = [
        "repository not found",
        "returned error: 404",
        "returned error: 401",
        "could not read username",
        "terminal prompts disabled",
        "authentication failed",
        "does not appear to be a git repository",
    ];
    gone.iter().any(|s| l.contains(s)).then(|| {
        refused(
            "repository_not_found",
            "QED cannot read the repository: it does not exist or is not public",
        )
    })
}

/// A file the step wrote, read with a cap.
enum Written {
    Missing,
    TooLarge,
    Bytes(Vec<u8>),
}

fn read_written(path: &Path, cap: usize) -> Result<Written, String> {
    match local::read_capped(path, cap as u64 + 1) {
        Ok(bytes) if bytes.len() > cap => Ok(Written::TooLarge),
        Ok(bytes) => Ok(Written::Bytes(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Written::Missing),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// A regular file the step wrote, opened without following a link.
fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(f)
}

/// Whether the walk keeps `path`: every `.lean` file, and the root's licence and notice files.
fn kept(path: &str) -> bool {
    path.ends_with(".lean")
        || licence::LICENCE_FILES.contains(&path)
        || licence::NOTICE_FILES.contains(&path)
}

/// The bytes of root file `name`, which the verified trees give the blob id `blob`, as the step
/// wrote them. Missing or under another id is a fault; larger than `cap` is `Ok(None)`.
fn root_file(out: &Path, name: &str, blob: &str, cap: usize) -> Result<Option<Vec<u8>>, String> {
    match read_written(&out.join(format!("root.{name}")), cap)? {
        Written::Missing => Err(format!(
            "the step did not write {name}, which the commit has"
        )),
        Written::TooLarge => Ok(None),
        Written::Bytes(bytes) if git::blob_id(&bytes) != blob => {
            Err(format!("{name} does not hash to its blob id"))
        }
        Written::Bytes(bytes) => Ok(Some(bytes)),
    }
}

/// Read what the step wrote in `out`, trusting only what hashes. An error is a fault.
pub fn read(out: &Path, commit: &str) -> Result<Checked, String> {
    let commit_object = match read_written(&out.join("commit"), MAX_COMMIT_BYTES)? {
        Written::Bytes(bytes) => bytes,
        Written::Missing => return Err("the step wrote no commit object".into()),
        Written::TooLarge => return Err("the commit object is larger than QED reads".into()),
    };
    let root = git::commit_tree(commit, &commit_object).map_err(|e| e.to_string())?;
    let trees =
        open_regular(&out.join("trees")).map_err(|e| format!("the step wrote no trees: {e}"))?;
    let snapshot = match git::read_trees(BufReader::new(trees), git::LIMITS.tree_bytes)
        .and_then(|trees| git::walk(&root, trees, &git::LIMITS, &kept))
    {
        Ok(s) => s,
        Err(e @ ObjectError::TooLarge(_)) => {
            return Ok(refused("repository_too_large", e.to_string()));
        }
        Err(e) => return Err(e.to_string()),
    };
    if !out.join("on-branch-or-tag").exists() {
        return Ok(refused(
            "commit_not_on_branch_or_tag",
            format!(
                "commit {commit} is on no branch or tag of the repository; a commit of a fork or a pull request is not the repository's"
            ),
        ));
    }
    let at_root = |names: &[&'static str]| {
        names
            .iter()
            .copied()
            .find(|n| snapshot.files.contains_key(*n) || snapshot.links.contains(*n))
    };
    let Some(name) = at_root(&licence::LICENCE_FILES) else {
        return Ok(refused(
            "licence_unrecognised",
            format!(
                "the repository has no licence file at its root ({})",
                licence::LICENCE_FILES.join(", ")
            ),
        ));
    };
    let Some(blob) = snapshot.files.get(name) else {
        return Ok(refused(
            "licence_unrecognised",
            format!("{name} is a symbolic link; QED reads a licence only from a regular file"),
        ));
    };
    let Some(bytes) = root_file(out, name, blob, licence::MAX_LICENCE_BYTES)? else {
        return Ok(refused(
            "licence_unrecognised",
            format!(
                "{name} is larger than the {} KiB QED reads",
                licence::MAX_LICENCE_BYTES >> 10
            ),
        ));
    };
    let Some(spdx) = licence::recognise(&String::from_utf8_lossy(&bytes)) else {
        return Ok(refused(
            "licence_unrecognised",
            format!("QED does not recognise the licence in {name}"),
        ));
    };
    let licence = Licence {
        spdx,
        path: name.into(),
        blob: blob.clone(),
        sha256: qed_core::sha256_hex(&bytes),
    };
    // A notice the repository has goes with every item QED publishes from it (Apache-2.0,
    // section 4(d)), so a notice QED cannot show refuses the source.
    let notice = match at_root(&licence::NOTICE_FILES) {
        None => None,
        Some(name) => {
            let unshown = |why: String| {
                Ok(refused(
                    "notice_unreadable",
                    format!(
                        "{name} {why}; QED publishes nothing from a repository without its notice"
                    ),
                ))
            };
            let Some(blob) = snapshot.files.get(name) else {
                return unshown(
                    "is a symbolic link, and QED shows a notice only from a regular file".into(),
                );
            };
            let Some(bytes) = root_file(out, name, blob, licence::MAX_NOTICE_BYTES)? else {
                return unshown(format!(
                    "is larger than the {} KiB QED shows",
                    licence::MAX_NOTICE_BYTES >> 10
                ));
            };
            let Ok(text) = String::from_utf8(bytes) else {
                return unshown("is not UTF-8 text".into());
            };
            if text.contains('\0') {
                return unshown("holds a NUL byte".into());
            }
            Some(Notice {
                path: name.into(),
                text,
                blob: blob.clone(),
            })
        }
    };
    let files = snapshot.file_count();
    let lean_files = snapshot
        .files
        .into_iter()
        .filter(|(path, _)| path.ends_with(".lean"))
        .collect();
    Ok(Checked::Confirmed(Confirmed {
        lean_files,
        files,
        licence,
        notice,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::Sandbox;
    use crate::pipeline::LocalExecutor;

    const APACHE: &str = "                                 Apache License\n                           Version 2.0, January 2004\n";
    const NOTICE: &str = "Each proof is credited in its header.\n";

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = git_command()
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The git the tests use: the one in `QED_TEST_GIT_EXEC_PATH` when it is set (the verify
    /// image's, for one), else the one on the path. The step runs the same one.
    fn git_command() -> std::process::Command {
        match std::env::var("QED_TEST_GIT_EXEC_PATH") {
            Ok(dir) => {
                let mut c = std::process::Command::new(format!("{dir}/git"));
                c.env("GIT_EXEC_PATH", dir);
                c
            }
            Err(_) => std::process::Command::new("git"),
        }
    }

    /// A repository with a licence, a notice and two Lean files, committed on `branch`.
    fn repository(dir: &Path, licence_text: &str, branch: &str) -> String {
        std::fs::create_dir_all(dir.join("proofs")).unwrap();
        std::fs::write(dir.join("LICENSE"), licence_text).unwrap();
        std::fs::write(dir.join("NOTICE"), NOTICE).unwrap();
        std::fs::write(dir.join("proofs/x.lean"), "theorem x : True := trivial\n").unwrap();
        std::fs::write(dir.join("Stmt.lean"), "theorem main : True := sorry\n").unwrap();
        git(dir, &["init", "--quiet", "-b", branch]);
        // As GitHub does: any object by its hash, and fetches without trees or blobs.
        git(dir, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        git(dir, &["config", "uploadpack.allowFilter", "true"]);
        git(dir, &["add", "."]);
        git(dir, &["commit", "--quiet", "-m", "first"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    async fn run(repo: &Path, commit: &str) -> anyhow::Result<Checked> {
        let work = tempfile::tempdir().unwrap();
        let executor = LocalExecutor::new(Sandbox::None);
        check_local(&executor, work.path(), repo, commit).await
    }

    fn reason(checked: anyhow::Result<Checked>) -> Option<&'static str> {
        match checked {
            Ok(Checked::Refused { reason, .. }) => Some(reason),
            _ => None,
        }
    }

    #[tokio::test]
    async fn a_commit_on_a_branch_gives_its_files_licence_and_notice() {
        // `master` too: the step fetches every branch into a bare repository, which has none
        // checked out.
        for branch in ["main", "master"] {
            let dir = tempfile::tempdir().unwrap();
            let commit = repository(dir.path(), APACHE, branch);
            let Checked::Confirmed(c) = run(dir.path(), &commit).await.unwrap() else {
                panic!("confirmed on {branch}")
            };
            assert_eq!(c.licence.spdx, "Apache-2.0");
            assert_eq!(c.licence.path, "LICENSE");
            assert_eq!(c.licence.blob, git::blob_id(APACHE.as_bytes()));
            let notice = c.notice.unwrap();
            assert_eq!(notice.text, NOTICE);
            assert_eq!(notice.blob, git::blob_id(NOTICE.as_bytes()));
            assert_eq!(
                c.lean_files["proofs/x.lean"],
                git::blob_id(b"theorem x : True := trivial\n")
            );
            assert_eq!(c.files, 4);
            assert!(!c.lean_files.contains_key("LICENSE"));
        }
    }

    #[tokio::test]
    async fn an_unknown_licence_and_a_commit_off_every_branch_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let commit = repository(dir.path(), "All rights reserved.\n", "main");
        assert_eq!(
            reason(run(dir.path(), &commit).await),
            Some("licence_unrecognised")
        );
        // A commit the repository has but no branch or tag reaches, as a fork's commit is
        // reachable by hash through its parent on GitHub.
        let other = tempfile::tempdir().unwrap();
        let first = repository(other.path(), APACHE, "main");
        std::fs::write(
            other.path().join("proofs/x.lean"),
            "theorem x : 1 = 1 := rfl\n",
        )
        .unwrap();
        git(other.path(), &["commit", "--quiet", "-am", "second"]);
        let second = git(other.path(), &["rev-parse", "HEAD"]);
        git(other.path(), &["reset", "--quiet", "--hard", &first]);
        assert_eq!(
            reason(run(other.path(), &second).await),
            Some("commit_not_on_branch_or_tag")
        );
        assert_eq!(
            reason(run(other.path(), &"0".repeat(40)).await),
            Some("commit_not_found")
        );
    }

    #[tokio::test]
    async fn a_missing_repository_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            reason(run(&dir.path().join("none"), &"0".repeat(40)).await),
            Some("repository_not_found")
        );
    }

    /// Production reads only HTTPS: a `file://` URL through [`check`] is refused before git runs,
    /// and the protocol git may use is the caller's.
    #[tokio::test]
    async fn production_reads_only_https() {
        let dir = tempfile::tempdir().unwrap();
        let commit = repository(dir.path(), APACHE, "main");
        let work = tempfile::tempdir().unwrap();
        let executor = LocalExecutor::new(Sandbox::None);
        let url = format!("file://{}", dir.path().display());
        assert!(check(&executor, work.path(), &url, &commit).await.is_err());
        assert!(SCRIPT.contains("http.followRedirects=false"));
        assert!(!SCRIPT.contains("protocol.file.allow"));
    }

    #[tokio::test]
    async fn a_notice_qed_cannot_show_refuses_the_source() {
        for (bytes, why) in [
            (vec![b'n'; licence::MAX_NOTICE_BYTES + 1], "is larger than"),
            (vec![0xff, 0xfe, b'n'], "is not UTF-8"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            repository(dir.path(), APACHE, "main");
            std::fs::write(dir.path().join("NOTICE"), &bytes).unwrap();
            git(dir.path(), &["commit", "--quiet", "-am", "notice"]);
            let commit = git(dir.path(), &["rev-parse", "HEAD"]);
            match run(dir.path(), &commit).await.unwrap() {
                Checked::Refused { reason, detail } => {
                    assert_eq!(reason, "notice_unreadable");
                    assert!(detail.contains(why), "{detail}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// What the step writes for a commit of `repo`, made with the same git commands.
    fn written(repo: &Path, commit: &str, out: &Path) {
        std::fs::create_dir_all(out).unwrap();
        let object = git_command()
            .args(["cat-file", "commit", commit])
            .current_dir(repo)
            .output()
            .unwrap()
            .stdout;
        std::fs::write(out.join("commit"), object).unwrap();
        let trees = std::process::Command::new("sh")
            .args(["-c", &format!("{{ git rev-parse {commit}^{{tree}}; git ls-tree -r -d --format='%(objectname)' {commit}; }} | git cat-file --batch")])
            .current_dir(repo)
            .output()
            .unwrap()
            .stdout;
        std::fs::write(out.join("trees"), trees).unwrap();
        std::fs::write(out.join("on-branch-or-tag"), "yes\n").unwrap();
        std::fs::write(out.join("root.LICENSE"), APACHE).unwrap();
        std::fs::write(out.join("root.NOTICE"), NOTICE).unwrap();
    }

    #[test]
    fn a_root_file_that_is_missing_or_does_not_hash_is_a_fault() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let commit = repository(&repo, APACHE, "main");
        let out = dir.path().join("out");
        written(&repo, &commit, &out);
        assert!(matches!(read(&out, &commit), Ok(Checked::Confirmed(_))));
        std::fs::write(
            out.join("root.LICENSE"),
            "MIT License\nPermission is hereby granted, free of charge",
        )
        .unwrap();
        let error = read(&out, &commit).unwrap_err();
        assert!(error.contains("LICENSE does not hash"), "{error}");
        std::fs::write(out.join("root.LICENSE"), APACHE).unwrap();
        // A notice the trees name is never left out: not written, or other bytes, is a fault.
        std::fs::remove_file(out.join("root.NOTICE")).unwrap();
        let error = read(&out, &commit).unwrap_err();
        assert!(error.contains("did not write NOTICE"), "{error}");
        std::fs::write(out.join("root.NOTICE"), "other\n").unwrap();
        let error = read(&out, &commit).unwrap_err();
        assert!(error.contains("NOTICE does not hash"), "{error}");
        std::fs::write(out.join("root.NOTICE"), NOTICE).unwrap();
        // A licence too large to read says so.
        std::fs::write(
            out.join("root.LICENSE"),
            vec![b'x'; licence::MAX_LICENCE_BYTES + 1],
        )
        .unwrap();
        match read(&out, &commit).unwrap() {
            Checked::Refused { reason, detail } => {
                assert_eq!(reason, "licence_unrecognised");
                assert!(detail.contains("larger than the 1024 KiB"), "{detail}");
            }
            other => panic!("{other:?}"),
        }
        std::fs::write(out.join("root.LICENSE"), APACHE).unwrap();
        // A commit object for another commit is a fault, never a refusal.
        assert!(read(&out, &"1".repeat(40)).is_err());
    }

    #[test]
    fn the_step_names_each_failure_by_its_exit_code() {
        assert!(matches!(
            unreadable(
                "remote: Repository not found.\nfatal: repository 'https://github.com/o/r/' not found\n"
            ),
            Some(Checked::Refused {
                reason: "repository_not_found",
                ..
            })
        ));
        assert!(
            unreadable(
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled\n"
            )
            .is_some()
        );
        assert!(matches!(
            unreadable(
                "fatal: unable to access 'https://github.com/o/r/': The requested URL returned error: 301\n"
            ),
            Some(Checked::Refused {
                reason: "repository_moved",
                ..
            })
        ));
        assert!(unreadable("fatal: unable to access 'https://github.com/o/r/': Could not resolve host: github.com\n").is_none());
        assert!(unreadable("fatal: unable to access 'https://github.com/o/r/': The requested URL returned error: 503\n").is_none());
        // A failed command ends the script with its own code; none is swallowed.
        assert!(!SCRIPT.contains("|| true"));
        assert!(!SCRIPT.contains("2>/dev/null"));
    }
}
