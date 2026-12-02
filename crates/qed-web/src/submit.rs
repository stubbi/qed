//! Submissions: a repository at a commit, or a challenge and a solution. Used by the site, the
//! REST API and MCP alike.
//!
//! This is the one place qed-web writes to the registry. It adds a candidate in state `new`, a
//! `verify` job for the worker, and a submission row; it never writes a verdict. The engine owns
//! these tables, so this code should move behind a `qed_core` function once one exists.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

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

/// The project a submitted repository's theorems are listed under: `{owner}-{repo}` from its URL,
/// so that a repository cannot take the name of another project. A name that another repository
/// holds already gets the start of the URL's SHA-256 added.
async fn submission_project(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    repo: &str,
) -> Result<Uuid, sqlx::Error> {
    let tail: Vec<&str> = repo.trim_end_matches('/').rsplit('/').take(2).collect();
    let raw = format!(
        "{}-{}",
        tail.get(1).copied().unwrap_or("repo"),
        tail.first().copied().unwrap_or("repo")
    );
    let mut slug: String = raw
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let holder: Option<(Uuid, Option<String>)> =
        sqlx::query_as("select id, repo_url from projects where slug = $1")
            .bind(&slug)
            .fetch_optional(&mut **tx)
            .await?;
    match holder {
        Some((id, Some(url))) if url == repo => return Ok(id),
        Some(_) => slug = format!("{slug}-{}", &sha256_hex(repo.as_bytes())[..8]),
        None => {}
    }
    let name = tail.first().copied().unwrap_or("repo");
    sqlx::query_scalar(
        "insert into projects (slug, source_id, name, repo_url) values ($1, 'submissions', $2, $3)
         on conflict (slug) do update set slug = excluded.slug returning id",
    )
    .bind(&slug)
    .bind(name)
    .bind(repo)
    .fetch_one(&mut **tx)
    .await
}

async fn insert(
    pool: &PgPool,
    kind: &str,
    external_id: &str,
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
        Some((id, state)) => (id, state, true),
        None => {
            let project = match payload.get("repo").and_then(|r| r.as_str()) {
                Some(repo) => Some(submission_project(&mut tx, repo).await?),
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

/// Submit a repository at a commit.
pub async fn repository(
    pool: &PgPool,
    repo: &str,
    commit: &str,
    via: Via,
    ip_hash: &str,
) -> Result<Result<Created, Vec<Invalid>>, sqlx::Error> {
    let mut errs = Vec::new();
    let r = normalise_repo(repo).map_err(|e| errs.push(e)).ok();
    let c = normalise_commit(commit).map_err(|e| errs.push(e)).ok();
    let (Some(r), Some(c)) = (r, c) else {
        return Ok(Err(errs));
    };
    if !errs.is_empty() {
        return Ok(Err(errs));
    }
    let external_id = format!("{r}@{c}");
    let payload = serde_json::json!({
        "repo": r, "commit": c,
        "spec": {"kind": "project", "source": "submissions", "external_id": external_id, "repo": r, "commit": c},
    });
    insert(pool, "build", &external_id, payload, via, ip_hash)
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
        next: "Push both files to a public repository and submit the repository with its commit."
            .into(),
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
    fn commits_are_full_hashes() {
        assert!(normalise_commit(&"a".repeat(40)).is_ok());
        assert!(normalise_commit("main").is_err());
        assert!(normalise_commit("abc1234").is_err());
    }
}
