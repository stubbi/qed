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

/// Check an optional contact address.
pub fn check_contact(c: Option<&str>) -> Result<Option<String>, Invalid> {
    let Some(c) = c.map(str::trim).filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    let ok = c.len() <= 200
        && c.contains('@')
        && !c.contains(char::is_whitespace)
        && !c.starts_with('@')
        && !c.ends_with('@');
    if ok {
        Ok(Some(c.to_string()))
    } else {
        Err(Invalid {
            field: "contact",
            code: "invalid_contact",
            message: "The contact is not an email address.".into(),
            next: "Leave it empty, or give one address.".into(),
        })
    }
}

async fn insert(
    pool: &PgPool,
    kind: &str,
    external_id: &str,
    payload: serde_json::Value,
    via: Via,
    contact: Option<String>,
    ip_hash: &str,
) -> Result<Created, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let found: Option<(Uuid, String)> = sqlx::query_as(
        "select id, state from candidates where source_id = 'submissions' and external_id = $1",
    )
    .bind(external_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (candidate_id, state, existing) = match found {
        Some((id, state)) => (id, state, true),
        None => {
            let id: Uuid = sqlx::query_scalar(
                "insert into candidates (source_id, external_id, kind, payload, state) values ('submissions', $1, $2, $3, 'new') returning id",
            )
            .bind(external_id)
            .bind(kind)
            .bind(&payload)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query("insert into jobs (kind, payload, priority) values ('verify', $1, 100)")
                .bind(serde_json::json!({"candidate_id": id, "via": via.as_str()}))
                .execute(&mut *tx)
                .await?;
            (id, "new".to_string(), false)
        }
    };
    let submission_id: Uuid = sqlx::query_scalar("insert into submissions (candidate_id, via, contact, ip_hash) values ($1, $2, $3, $4) returning id")
        .bind(candidate_id)
        .bind(via.as_str())
        .bind(contact)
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
    contact: Option<&str>,
    via: Via,
    ip_hash: &str,
) -> Result<Result<Created, Vec<Invalid>>, sqlx::Error> {
    let mut errs = Vec::new();
    let r = normalise_repo(repo).map_err(|e| errs.push(e)).ok();
    let c = normalise_commit(commit).map_err(|e| errs.push(e)).ok();
    let ct = check_contact(contact)
        .map_err(|e| errs.push(e))
        .ok()
        .flatten();
    let (Some(r), Some(c)) = (r, c) else {
        return Ok(Err(errs));
    };
    if !errs.is_empty() {
        return Ok(Err(errs));
    }
    let payload = serde_json::json!({"repo": r, "commit": c});
    insert(
        pool,
        "build",
        &format!("{r}@{c}"),
        payload,
        via,
        ct,
        ip_hash,
    )
    .await
    .map(Ok)
}

/// Submit a challenge and a solution.
pub async fn pair(
    pool: &PgPool,
    challenge: &str,
    solution: &str,
    contact: Option<&str>,
    via: Via,
    ip_hash: &str,
) -> Result<Result<Created, Vec<Invalid>>, sqlx::Error> {
    let mut errs = Vec::new();
    if let Err(e) = check_file("challenge", "challenge", challenge) {
        errs.push(e);
    }
    if let Err(e) = check_file("solution", "solution", solution) {
        errs.push(e);
    }
    let ct = check_contact(contact)
        .map_err(|e| errs.push(e))
        .ok()
        .flatten();
    if !errs.is_empty() {
        return Ok(Err(errs));
    }
    let ch = sha256_hex(challenge.as_bytes());
    let sh = sha256_hex(solution.as_bytes());
    let payload = serde_json::json!({
        "files": {"Challenge.lean": challenge, "Solution.lean": solution},
        "challenge_sha256": ch, "solution_sha256": sh
    });
    insert(
        pool,
        "pair",
        &format!("pair:{ch}:{sh}"),
        payload,
        via,
        ct,
        ip_hash,
    )
    .await
    .map(Ok)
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

    #[test]
    fn contact_is_optional() {
        assert_eq!(check_contact(Some("  ")).unwrap(), None);
        assert!(check_contact(Some("a@b.org")).unwrap().is_some());
        assert!(check_contact(Some("not an address")).is_err());
    }
}
