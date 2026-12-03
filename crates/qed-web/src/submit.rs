//! Submissions: a repository at a commit, or a challenge and a solution. Used by the site, the
//! REST API and MCP alike.
//!
//! This is the one place qed-web writes to the registry. It adds a candidate in state `new`, a
//! `verify` job for the worker, and a submission row; it never writes a verdict. The engine owns
//! these tables, so this code should move behind a `qed_core` function once one exists.

use qed_core::db::registry;
use qed_core::project::ProjectClaim;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::toolchain::{RepoFiles, Toolchain};
use crate::util::sha256_hex;

/// Hosts QED fetches repositories from.
pub const GIT_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "codeberg.org",
    "git.sr.ht",
    "bitbucket.org",
];
/// The largest challenge or solution file QED accepts.
pub const MAX_FILE: usize = 256 * 1024;

/// What went wrong, as a code, a sentence, and what to do next.
#[derive(Debug, Clone, Serialize)]
pub struct Invalid {
    pub field: &'static str,
    pub code: &'static str,
    pub message: String,
    pub next: String,
}

/// A submission that was accepted for verification.
#[derive(Debug, Clone, Serialize)]
pub struct Created {
    pub submission_id: Uuid,
    pub candidate_id: Uuid,
    pub state: String,
    /// True when the same repository and commit, or the same pair, was already submitted.
    pub existing: bool,
}

/// Where a submission came from.
#[derive(Debug, Clone, Copy)]
pub enum Via {
    Web,
    Api,
    Mcp,
}

impl Via {
    fn as_str(self) -> &'static str {
        match self {
            Via::Web => "web",
            Via::Api => "api",
            Via::Mcp => "mcp",
        }
    }
}

/// Check a repository URL and return its normal form: `https://github.com/owner/repo`.
pub fn normalise_repo(url: &str) -> Result<String, Invalid> {
    let bad = |m: &str| Invalid {
        field: "repository",
        code: "invalid_repository",
        message: m.to_string(),
        next: format!(
            "Give an https URL of a public repository on one of {}.",
            GIT_HOSTS.join(", ")
        ),
    };
    let u = url::Url::parse(url.trim()).map_err(|_| bad("The repository is not a URL."))?;
    if u.scheme() != "https" {
        return Err(bad("The repository URL must start with https://."));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(bad(
            "The repository URL must not contain a user name or password.",
        ));
    }
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    if !GIT_HOSTS.contains(&host.as_str()) {
        return Err(bad(&format!("QED does not fetch from {host}.")));
    }
    if u.query().is_some() || u.fragment().is_some() || u.port().is_some() {
        return Err(bad(
            "The repository URL must not have a port, query or fragment.",
        ));
    }
    let path = u.path().trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 || parts.iter().any(|p| *p == ".." || *p == ".") {
        return Err(bad(
            "The repository URL must name an owner and a repository.",
        ));
    }
    if parts.iter().any(|p| {
        !p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~'))
    }) {
        return Err(bad(
            "The repository URL has characters QED does not accept in a path.",
        ));
    }
    Ok(format!("https://{host}/{}", parts.join("/")))
}

/// Check a commit: the full 40- or 64-digit hash.
pub fn normalise_commit(c: &str) -> Result<String, Invalid> {
    let c = c.trim().to_ascii_lowercase();
    if (c.len() == 40 || c.len() == 64) && c.chars().all(|x| x.is_ascii_hexdigit()) {
        Ok(c)
    } else {
        Err(Invalid {
            field: "commit",
            code: "invalid_commit",
            message: "The commit must be a full hash of 40 hexadecimal digits (or 64 for SHA-256 repositories).".into(),
            next: "Run `git rev-parse HEAD` in the repository and paste the result. Branch and tag names are not accepted because they can move.".into(),
        })
    }
}

/// Check the directory of the Lake project inside the repository. Empty means the root; slashes at
/// either end are dropped, so `lean/` and `/lean` both mean `lean`.
pub fn normalise_path(p: &str) -> Result<Option<String>, Invalid> {
    let p = p.trim().trim_matches('/');
    if p.is_empty() {
        return Ok(None);
    }
    qed_core::project::project_directory(p)
        .map(Some)
        .map_err(|e| Invalid {
            field: "path",
            code: "invalid_path",
            message: format!("QED cannot use this directory: {e}."),
            next: "Give the directory that holds lean-toolchain and the lakefile, relative to the repository's root, such as lean or projects/eth. Leave it empty when they sit at the root.".into(),
        })
}

fn check_file(field: &'static str, name: &str, text: &str) -> Result<(), Invalid> {
    if text.trim().is_empty() {
        return Err(Invalid {
            field,
            code: "empty_file",
            message: format!("The {name} is empty."),
            next: format!("Paste the Lean source of the {name}."),
        });
    }
    if text.len() > MAX_FILE {
        return Err(Invalid {
            field,
            code: "file_too_large",
            message: format!(
                "The {name} is {} kB; the limit is {} kB.",
                text.len() / 1024,
                MAX_FILE / 1024
            ),
            next: "Submit a repository instead. Larger work builds as a Lake project.".into(),
        });
    }
    if text.contains('\0') {
        return Err(Invalid {
            field,
            code: "invalid_file",
            message: format!("The {name} contains a NUL byte."),
            next: "Paste the Lean file as text.".into(),
        });
    }
    Ok(())
}

async fn insert(
    pool: &PgPool,
    kind: &str,
    external_id: &str,
    project: Option<&ProjectClaim>,
    payload: serde_json::Value,
    via: Via,
    ip_hash: &str,
) -> Result<Created, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "insert into sources (id, name, kind, description)
         values ('submissions', 'Submissions', 'submissions', 'Repositories submitted to QED through the site, the API or MCP.')
         on conflict (id) do nothing",
    )
    .execute(&mut *tx)
    .await?;
    let found: Option<(Uuid, String)> = sqlx::query_as(
        "select id, state from candidates where source_id = 'submissions' and external_id = $1",
    )
    .bind(external_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (candidate_id, state, existing) = match found {
        // A submission that was skipped or ended in a fault is tried again, with the payload of
        // this submission (its toolchain, say); a verdict stands.
        Some((id, state)) if state == "skipped" || state == "fault" => {
            sqlx::query(
                "update candidates set payload = $2, state = 'queued', reason = null, updated_at = now() where id = $1",
            )
            .bind(id)
            .bind(&payload)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "insert into jobs (kind, payload, priority, idempotency_key, cost_class)
                 values ('verify', $1, 100, $2, 'L')",
            )
            .bind(serde_json::json!({"candidate": id.to_string(), "via": via.as_str()}))
            .bind(format!("verify:{id}:resubmission:{}", Uuid::new_v4()))
            .execute(&mut *tx)
            .await?;
            (id, "queued".to_string(), true)
        }
        Some((id, state)) => (id, state, true),
        None => {
            // The repository's own project, found by host, owner and repository; a submission
            // never joins or renames another (docs/decisions/0004-project-names.md).
            let project = match project {
                Some(claim) => Some(
                    registry::ensure_project(&mut tx, "submissions", claim)
                        .await
                        .map_err(|e| {
                            e.downcast::<sqlx::Error>()
                                .unwrap_or_else(|e| sqlx::Error::Protocol(e.to_string()))
                        })?,
                ),
                None => None,
            };
            // The worker's formats (crates/qed-worker/src/ingest and sweep.rs): the candidate holds
            // a qed-verify spec, and the job names the candidate.
            let id: Uuid = sqlx::query_scalar(
                "insert into candidates (source_id, external_id, kind, project_id, payload, state, cost_class)
                 values ('submissions', $1, $2, $3, $4, 'queued', 'L') returning id",
            )
            .bind(external_id)
            .bind(kind)
            .bind(project)
            .bind(&payload)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query(
                "insert into jobs (kind, payload, priority, idempotency_key, cost_class)
                 values ('verify', $1, 100, $2, 'L')",
            )
            .bind(serde_json::json!({"candidate": id.to_string(), "via": via.as_str()}))
            .bind(format!("verify:{id}:submission"))
            .execute(&mut *tx)
            .await?;
            (id, "queued".to_string(), false)
        }
    };
    let submission_id: Uuid = sqlx::query_scalar(
        "insert into submissions (candidate_id, via, ip_hash) values ($1, $2, $3) returning id",
    )
    .bind(candidate_id)
    .bind(via.as_str())
    .bind(ip_hash)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Created {
        submission_id,
        candidate_id,
        state,
        existing,
    })
}

/// The hash stored instead of a client address.
pub fn ip_hash(salt: &str, ip: &str) -> String {
    sha256_hex(format!("{salt}\n{ip}").as_bytes())
}

/// The toolchains QED has environments for, as the worker registered them.
pub async fn supported_toolchains(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("select distinct toolchain from environments order by toolchain")
        .fetch_all(pool)
        .await
}

/// Why the repository's toolchain cannot be checked, or `None` when it can.
fn toolchain_problem(
    found: &Toolchain,
    supported: &[String],
    commit: &str,
    dir: Option<&str>,
) -> Option<Invalid> {
    let list = if supported.is_empty() {
        "none yet".to_string()
    } else {
        supported.join(", ")
    };
    match found {
        Toolchain::Named(t) if supported.iter().any(|s| s == t) => None,
        Toolchain::Named(t) => Some(Invalid {
            field: "repository",
            code: "unsupported_toolchain",
            message: format!(
                "The repository asks for {t} in lean-toolchain. QED checks these toolchains now: {list}."
            ),
            next: "Move the project to one of these toolchains, commit, and submit the new commit."
                .into(),
        }),
        Toolchain::Missing => Some(match dir {
            None => Invalid {
                field: "repository",
                code: "no_toolchain",
                message: format!(
                    "QED found no lean-toolchain file in this repository at commit {commit}."
                ),
                next: "Check that the repository is public and has this commit, and that lean-toolchain sits at its root and names a Lean release, such as leanprover/lean4:v4.36.0. If the Lake project sits in a directory, give that directory as path.".into(),
            },
            Some(d) => Invalid {
                field: "path",
                code: "no_toolchain",
                message: format!(
                    "QED found no lean-toolchain file in the directory {d} of this repository at commit {commit}."
                ),
                next: "Check that the repository is public and has this commit, and that the directory holds lean-toolchain and the lakefile. The directory is relative to the repository's root.".into(),
            },
        }),
        Toolchain::Unreachable(_) => Some(Invalid {
            field: "repository",
            code: "unreachable",
            message: "QED could not reach the repository's host to read lean-toolchain.".into(),
            next: "Send the submission again in a minute.".into(),
        }),
    }
}

/// Submit a repository at a commit, with the Lake project in directory `path` (empty or `None`:
/// the root). Its `lean-toolchain` at the commit decides whether QED can check it, and the worker
/// chooses the environment from it.
#[allow(clippy::too_many_arguments)]
pub async fn repository(
    pool: &PgPool,
    files: &dyn RepoFiles,
    repo: &str,
    commit: &str,
    path: Option<&str>,
    via: Via,
    ip_hash: &str,
) -> Result<Result<Created, Vec<Invalid>>, sqlx::Error> {
    let mut errs = Vec::new();
    let r = normalise_repo(repo).map_err(|e| errs.push(e)).ok();
    let c = normalise_commit(commit).map_err(|e| errs.push(e)).ok();
    let d = normalise_path(path.unwrap_or(""))
        .map_err(|e| errs.push(e))
        .ok();
    let (Some(r), Some(c), Some(d)) = (r, c, d) else {
        return Ok(Err(errs));
    };
    if !errs.is_empty() {
        return Ok(Err(errs));
    }
    let project = match ProjectClaim::repository_at(&r, d.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            return Ok(Err(vec![Invalid {
                field: "repository",
                code: "invalid_repository",
                message: e.to_string(),
                next: "Give the https URL of the repository: https://host/owner/repository.".into(),
            }]));
        }
    };
    let found = files.lean_toolchain(&r, &c, d.as_deref()).await;
    if let Toolchain::Unreachable(why) = &found {
        tracing::warn!(repository = %r, error = %why, "reading lean-toolchain failed");
    }
    let supported = supported_toolchains(pool).await?;
    if let Some(problem) = toolchain_problem(&found, &supported, &c, d.as_deref()) {
        return Ok(Err(vec![problem]));
    }
    let Toolchain::Named(toolchain) = found else {
        return Ok(Err(vec![]));
    };
    // The worker's identity of a project candidate (qed-worker `ingest::git_repo`): the
    // directory is part of it, so two directories of one commit are two candidates.
    let external_id = match &d {
        Some(dir) => format!("{r}@{c}:{dir}"),
        None => format!("{r}@{c}"),
    };
    let mut spec = serde_json::json!({"kind": "project", "source": "submissions", "external_id": external_id, "repo": r, "commit": c});
    let mut payload = serde_json::json!({"repo": r, "commit": c, "toolchain": toolchain});
    if let Some(dir) = &d {
        spec["path"] = serde_json::json!(dir);
        payload["path"] = serde_json::json!(dir);
    }
    payload["spec"] = spec;
    insert(
        pool,
        "build",
        &external_id,
        Some(&project),
        payload,
        via,
        ip_hash,
    )
    .await
    .map(Ok)
}

/// Submit a challenge and a solution.
pub fn pair(challenge: &str, solution: &str) -> Result<Created, Vec<Invalid>> {
    let mut errs = Vec::new();
    if let Err(e) = check_file("challenge", "challenge", challenge) {
        errs.push(e);
    }
    if let Err(e) = check_file("solution", "solution", solution) {
        errs.push(e);
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    // The worker checks a pair from its spec, which names the target theorem and the modules
    // (qed_verify::spec::PairSpec); two pasted files do not say which theorem is the target.
    Err(vec![Invalid {
        field: "challenge",
        code: "not_supported",
        message: "QED does not run a challenge and a solution pasted as text yet.".into(),
        next: "QED does not compare a solution with a challenge you send. A submitted repository is checked as a project: each theorem against its own statement. To have a solution compared with a challenge, put both modules and a comparator.json that names them in a public repository and submit it with its commit.".into(),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_are_normalised() {
        assert_eq!(
            normalise_repo("https://github.com/leanprover-community/mathlib4.git/").unwrap(),
            "https://github.com/leanprover-community/mathlib4"
        );
        assert!(normalise_repo("http://github.com/a/b").is_err());
        assert!(normalise_repo("https://evil.example/a/b").is_err());
        assert!(normalise_repo("https://user:pw@github.com/a/b").is_err());
        assert!(normalise_repo("https://github.com/a").is_err());
        assert!(normalise_repo("https://github.com/a/b?x=1").is_err());
    }

    #[test]
    fn toolchains_qed_cannot_check_are_refused() {
        let have = vec!["leanprover/lean4:v4.36.0".to_string()];
        let c = "0".repeat(40);
        assert!(toolchain_problem(&Toolchain::Named(have[0].clone()), &have, &c, None).is_none());
        let p = toolchain_problem(
            &Toolchain::Named("leanprover/lean4:v4.20.0".into()),
            &have,
            &c,
            None,
        )
        .unwrap();
        assert_eq!(p.code, "unsupported_toolchain");
        assert!(p.message.contains("v4.20.0") && p.message.contains("v4.36.0"));
        assert_eq!(
            toolchain_problem(&Toolchain::Missing, &have, &c, None)
                .unwrap()
                .code,
            "no_toolchain"
        );
        let in_dir = toolchain_problem(&Toolchain::Missing, &have, &c, Some("lean")).unwrap();
        assert_eq!((in_dir.field, in_dir.code), ("path", "no_toolchain"));
        assert!(in_dir.message.contains("lean"), "{}", in_dir.message);
        assert_eq!(
            toolchain_problem(&Toolchain::Unreachable("x".into()), &have, &c, None)
                .unwrap()
                .code,
            "unreachable"
        );
    }

    #[test]
    fn a_directory_is_relative_and_stays_in_the_repository() {
        assert_eq!(normalise_path("").unwrap(), None);
        assert_eq!(normalise_path("  / ").unwrap(), None);
        assert_eq!(normalise_path("lean/").unwrap().as_deref(), Some("lean"));
        assert_eq!(
            normalise_path("/projects/eth").unwrap().as_deref(),
            Some("projects/eth")
        );
        for bad in ["../x", "a/../../b", ".git", "a//b", "a b", "a/.lake/x"] {
            let e = normalise_path(bad).unwrap_err();
            assert_eq!((e.field, e.code), ("path", "invalid_path"), "{bad}");
            assert!(!e.next.is_empty());
        }
    }

    #[test]
    fn commits_are_full_hashes() {
        assert!(normalise_commit(&"a".repeat(40)).is_ok());
        assert!(normalise_commit("main").is_err());
        assert!(normalise_commit("abc1234").is_err());
    }
}
