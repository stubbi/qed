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
use std::path::Path;
use std::time::Duration;

use qed_core::git::{self, ObjectError};
use qed_core::licence;

use crate::local::{self, Command, Stage};
use crate::pipeline::Executor;

/// The step's name, as logs and metrics give it.
pub const STEP: &str = "fetch:publication-source";
/// The most tree bytes the trusted side reads. Left to Solve's commit of 13 Dec 2026 has 8.9 MB.
pub const MAX_TREE_BYTES: usize = 256 << 20;
/// The most tree entries the trusted side follows.
pub const MAX_ENTRIES: usize = 4_000_000;
const MAX_COMMIT_BYTES: u64 = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Exit codes of the step's script that say what failed.
const UNREACHABLE: i32 = 10;
const NO_COMMIT: i32 = 11;
const NO_REFS: i32 = 12;

/// The step's script: `$1` the repository, `$2` the commit, `$3` the directory for what the
/// trusted side reads. Hooks are off and no submodule is fetched. The tree fetch has no blobs; the
/// licence and notice blobs are fetched one by one. The second fetch takes only branches and tags,
/// so a commit that exists only in a fork or a pull request is not among them. The lookup lists
/// the commits of that history and never names the commit to git: in a partial clone, git fetches
/// an object it lacks by its hash, and GitHub serves a fork's commit through its parent.
const SCRIPT: &str = r#"set -eu
url=$1 commit=$2 out=$3
g() { git -c core.hooksPath=/dev/null -c protocol.file.allow=always -c fetch.recurseSubmodules=false -c advice.detachedHead=false "$@"; }
g ls-remote --quiet "$url" HEAD > /dev/null || exit 10
g init --quiet tree
cd tree
g fetch --quiet --no-tags --filter=blob:none --depth=1 "$url" "$commit" || exit 11
g cat-file commit "$commit" > "$out/commit"
{ g rev-parse "$commit^{tree}"; g ls-tree -r -d --format='%(objectname)' "$commit"; } | g cat-file --batch > "$out/trees"
for f in LICENSE LICENSE.md LICENSE.txt LICENCE COPYING NOTICE NOTICE.md NOTICE.txt; do
  if [ "$(g cat-file -t "$commit:$f" 2>/dev/null || true)" = blob ] && [ "$(g cat-file -s "$commit:$f")" -le 1048576 ]; then
    g cat-file blob "$commit:$f" > "$out/root.$f"
  fi
done
cd ..
g init --quiet refs
cd refs
g fetch --quiet --no-tags --filter=tree:0 "$url" '+refs/heads/*:refs/heads/*' '+refs/tags/*:refs/tags/*' || exit 12
if g rev-list --all | grep -Fqx "$commit"; then echo yes > "$out/on-branch-or-tag"; fi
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

/// Run the step in `work` (a run directory the executor accepts, emptied by the caller) and read
/// what it wrote. `repository` is a URL the caller checked, or a local path in tests.
pub async fn check(
    executor: &dyn Executor,
    work: &Path,
    repository: &str,
    commit: &str,
) -> anyhow::Result<Checked> {
    anyhow::ensure!(
        git::is_object_id(commit),
        "a source check needs a full commit"
    );
    let out = work.join("out");
    let scratch = work.join("scratch");
    std::fs::create_dir_all(&out)?;
    std::fs::create_dir_all(&scratch)?;
    let env = vec![
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ("HOME".into(), scratch.display().to_string()),
    ];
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
    if repository.starts_with("https://") {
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
        Some(NO_COMMIT) if log.contains("not our ref") => {
            return Ok(Checked::Refused {
                reason: "commit_not_found",
                detail: format!("the repository has no commit {commit}"),
            });
        }
        Some(UNREACHABLE) => anyhow::bail!("{STEP}: the repository did not answer: {last}"),
        Some(NO_COMMIT) => anyhow::bail!("{STEP}: the commit could not be fetched: {last}"),
        Some(NO_REFS) => {
            anyhow::bail!("{STEP}: the branches and tags could not be fetched: {last}")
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

fn read_bounded(path: &Path, cap: usize) -> Result<Option<Vec<u8>>, String> {
    match local::read_capped(path, cap as u64 + 1) {
        Ok(bytes) if bytes.len() > cap => Err(format!(
            "{} is larger than {cap} bytes",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("a file")
        )),
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Read what the step wrote in `out`, trusting only what hashes. An error is a fault.
pub fn read(out: &Path, commit: &str) -> Result<Checked, String> {
    let commit_object = read_bounded(&out.join("commit"), MAX_COMMIT_BYTES as usize)?
        .ok_or("the step wrote no commit object")?;
    let root = git::commit_tree(commit, &commit_object).map_err(|e| e.to_string())?;
    let trees = read_bounded(&out.join("trees"), MAX_TREE_BYTES + (1 << 20))?
        .ok_or("the step wrote no trees")?;
    let trees = git::read_trees(&trees, MAX_TREE_BYTES).map_err(|e| e.to_string())?;
    let snapshot = match git::walk(&root, &trees, MAX_ENTRIES) {
        Ok(s) => s,
        Err(e @ ObjectError::TooLarge(_)) => {
            return Ok(Checked::Refused {
                reason: "repository_too_large",
                detail: e.to_string(),
            });
        }
        Err(e) => return Err(e.to_string()),
    };
    if !out.join("on-branch-or-tag").exists() {
        return Ok(Checked::Refused {
            reason: "commit_not_on_branch_or_tag",
            detail: format!(
                "commit {commit} is on no branch or tag of the repository; a commit of a fork or a pull request is not the repository's"
            ),
        });
    }
    // A root file whose bytes hash to the blob id its path has in the verified trees.
    let root_file = |name: &str, cap: usize| -> Result<Option<(String, Vec<u8>)>, String> {
        let Some(blob) = snapshot.files.get(name) else {
            return Ok(None);
        };
        let Some(bytes) = read_bounded(&out.join(format!("root.{name}")), cap)? else {
            return Ok(None);
        };
        if git::blob_id(&bytes) != *blob {
            return Err(format!("{name} does not hash to its blob id"));
        }
        Ok(Some((blob.clone(), bytes)))
    };
    let mut licence = None;
    for name in licence::LICENCE_FILES {
        if !snapshot.files.contains_key(name) {
            continue;
        }
        let Some((blob, bytes)) = root_file(name, licence::MAX_LICENCE_BYTES)? else {
            return Ok(Checked::Refused {
                reason: "licence_unrecognised",
                detail: format!("{name} is larger than QED reads"),
            });
        };
        let Some(spdx) = licence::recognise(&String::from_utf8_lossy(&bytes)) else {
            return Ok(Checked::Refused {
                reason: "licence_unrecognised",
                detail: format!("QED does not recognise the licence in {name}"),
            });
        };
        licence = Some(Licence {
            spdx,
            path: name.into(),
            blob,
            sha256: qed_core::sha256_hex(&bytes),
        });
        break;
    }
    let Some(licence) = licence else {
        return Ok(Checked::Refused {
            reason: "licence_unrecognised",
            detail: "the repository has no licence file at its root".into(),
        });
    };
    let mut notice = None;
    for name in licence::NOTICE_FILES {
        if !snapshot.files.contains_key(name) {
            continue;
        }
        if let Ok(Some((_, bytes))) = root_file(name, licence::MAX_NOTICE_BYTES)
            && let Ok(text) = String::from_utf8(bytes)
        {
            notice = Some(Notice {
                path: name.into(),
                text,
            });
        }
        break;
    }
    let lean_files = snapshot
        .files
        .iter()
        .filter(|(path, _)| path.ends_with(".lean"))
        .map(|(p, b)| (p.clone(), b.clone()))
        .collect();
    Ok(Checked::Confirmed(Confirmed {
        lean_files,
        files: snapshot.files.len(),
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

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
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

    /// A repository with a licence, a notice and two Lean files, committed on `main`.
    fn repository(dir: &Path, licence_text: &str) -> String {
        std::fs::create_dir_all(dir.join("proofs")).unwrap();
        std::fs::write(dir.join("LICENSE"), licence_text).unwrap();
        std::fs::write(
            dir.join("NOTICE"),
            "Each proof is credited in its header.\n",
        )
        .unwrap();
        std::fs::write(dir.join("proofs/x.lean"), "theorem x : True := trivial\n").unwrap();
        std::fs::write(dir.join("Stmt.lean"), "theorem main : True := sorry\n").unwrap();
        git(dir, &["init", "--quiet", "-b", "main"]);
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
        let url = format!("file://{}", repo.display());
        check(&executor, work.path(), &url, commit).await
    }

    #[tokio::test]
    async fn a_commit_on_a_branch_gives_its_files_licence_and_notice() {
        let dir = tempfile::tempdir().unwrap();
        let commit = repository(dir.path(), APACHE);
        let Checked::Confirmed(c) = run(dir.path(), &commit).await.unwrap() else {
            panic!("confirmed")
        };
        assert_eq!(c.licence.spdx, "Apache-2.0");
        assert_eq!(c.licence.path, "LICENSE");
        assert_eq!(c.licence.blob, git::blob_id(APACHE.as_bytes()));
        assert_eq!(
            c.notice.map(|n| n.text).as_deref(),
            Some("Each proof is credited in its header.\n")
        );
        assert_eq!(
            c.lean_files["proofs/x.lean"],
            git::blob_id(b"theorem x : True := trivial\n")
        );
        assert_eq!(c.files, 4);
        assert!(!c.lean_files.contains_key("LICENSE"));
    }

    #[tokio::test]
    async fn an_unknown_licence_and_a_commit_off_every_branch_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let commit = repository(dir.path(), "All rights reserved.\n");
        assert!(matches!(
            run(dir.path(), &commit).await.unwrap(),
            Checked::Refused {
                reason: "licence_unrecognised",
                ..
            }
        ));
        // A commit the repository has but no branch or tag reaches, as a fork's commit is
        // reachable by hash through its parent on GitHub.
        let other = tempfile::tempdir().unwrap();
        let first = repository(other.path(), APACHE);
        std::fs::write(
            other.path().join("proofs/x.lean"),
            "theorem x : 1 = 1 := rfl\n",
        )
        .unwrap();
        git(other.path(), &["commit", "--quiet", "-am", "second"]);
        let second = git(other.path(), &["rev-parse", "HEAD"]);
        git(other.path(), &["reset", "--quiet", "--hard", &first]);
        assert!(matches!(
            run(other.path(), &second).await.unwrap(),
            Checked::Refused {
                reason: "commit_not_on_branch_or_tag",
                ..
            }
        ));
        assert!(matches!(
            run(other.path(), &"0".repeat(40)).await,
            Ok(Checked::Refused {
                reason: "commit_not_found",
                ..
            }) | Err(_)
        ));
    }

    #[test]
    fn a_notice_or_licence_that_does_not_hash_to_its_blob_is_a_fault() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let commit = repository(&repo, APACHE);
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let object = std::process::Command::new("git")
            .args(["cat-file", "commit", &commit])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout;
        std::fs::write(out.join("commit"), object).unwrap();
        let trees = std::process::Command::new("sh")
            .args(["-c", &format!("{{ git rev-parse {commit}^{{tree}}; git ls-tree -r -d --format='%(objectname)' {commit}; }} | git cat-file --batch")])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout;
        std::fs::write(out.join("trees"), trees).unwrap();
        std::fs::write(out.join("on-branch-or-tag"), "yes\n").unwrap();
        std::fs::write(
            out.join("root.LICENSE"),
            "MIT License\nPermission is hereby granted, free of charge",
        )
        .unwrap();
        let error = read(&out, &commit).unwrap_err();
        assert!(error.contains("LICENSE does not hash"), "{error}");
        std::fs::write(out.join("root.LICENSE"), APACHE).unwrap();
        assert!(matches!(read(&out, &commit), Ok(Checked::Confirmed(_))));
        // A commit object for another commit is a fault, never a refusal.
        assert!(read(&out, &"1".repeat(40)).is_err());
    }
}
