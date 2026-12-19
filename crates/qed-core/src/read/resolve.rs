//! What a page path names: a project, a theorem in it, or the project's list of runs.
//!
//! A path is a project's address (`crate::address`) and what follows it. The project is the
//! longest prefix of the path that is a public project's address, so a Lake project in a
//! directory (`owner/repo/dir`) wins over a theorem `dir` of `owner/repo`. What follows is
//! nothing for the project's page, `-/runs` for its runs (`-` is never a Lean name), and a
//! declaration name otherwise.

use sqlx::PgPool;
use uuid::Uuid;

/// The most segments an address has. Deeper paths still resolve: the rest is a name.
const MAX_SEGMENTS: usize = 8;

/// What a path names. `address` is the project's address as stored, which may differ from the
/// path in case: the caller redirects to the stored spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Project {
        id: Uuid,
        address: String,
    },
    Theorem {
        project_id: Uuid,
        address: String,
        name: String,
    },
    ProjectRuns {
        id: Uuid,
        address: String,
    },
}

/// Resolve the decoded segments of a path. The first segment is read by
/// [`crate::address::address_of_path`]: `@` comes off a reserved name, and a bare reserved name
/// (a route of the site) names nothing. Every prefix is looked up in one query. A prefix spelled
/// exactly as an address wins; otherwise owner and repository are compared in lower case, as the
/// hosts QED reads treat them.
pub async fn resolve(pool: &PgPool, segments: &[&str]) -> sqlx::Result<Option<Resolved>> {
    let Some((first, rest)) = segments.split_first() else {
        return Ok(None);
    };
    let Some(owner) = crate::address::address_of_path(first) else {
        return Ok(None);
    };
    let parts: Vec<&str> = std::iter::once(owner).chain(rest.iter().copied()).collect();
    let exact = prefixes(&parts);
    let folded: Vec<String> = exact.iter().map(|p| fold(p)).collect();
    let mut wanted = exact.clone();
    wanted.extend(folded.iter().filter(|f| !exact.contains(f)).cloned());
    let found: Vec<(Uuid, String)> = sqlx::query_as(
        "select id, address from projects where address = any($1) and visibility = 'public'",
    )
    .bind(&wanted)
    .fetch_all(pool)
    .await?;
    let longest = |candidates: &[String]| {
        candidates.iter().enumerate().rev().find_map(|(i, c)| {
            found
                .iter()
                .find(|(_, a)| a == c)
                .map(|(id, a)| (i + 1, *id, a.clone()))
        })
    };
    let Some((n, id, address)) = longest(&exact).or_else(|| longest(&folded)) else {
        return Ok(None);
    };
    Ok(Some(match &parts[n..] {
        [] => Resolved::Project { id, address },
        ["-", "runs"] => Resolved::ProjectRuns { id, address },
        name => Resolved::Theorem {
            project_id: id,
            address,
            name: name.join("/"),
        },
    }))
}

/// The prefixes of `parts` joined with `/`, shortest first, at most [`MAX_SEGMENTS`] long. They
/// end before the first part with a `/` in it (an encoded `/` in the path): such a part is one
/// segment, never an owner, a repository and a directory at once. So a prefix of `n` parts is an
/// address of `n` segments, and the caller can count the path segments an address took.
fn prefixes(parts: &[&str]) -> Vec<String> {
    let whole = parts.iter().take_while(|p| !p.contains('/')).count();
    (1..=whole.min(MAX_SEGMENTS))
        .map(|n| parts[..n].join("/"))
        .collect()
}

/// An address with its first two segments (owner and repository, or `src` and the host) in
/// lower case.
fn fold(address: &str) -> String {
    let mut out = String::with_capacity(address.len());
    for (i, part) in address.splitn(3, '/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        if i < 2 {
            out.push_str(&part.to_lowercase());
        } else {
            out.push_str(part);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_stop_at_eight_segments() {
        assert_eq!(prefixes(&["a", "b", "c"]), ["a", "a/b", "a/b/c"]);
        let deep = ["x"; 12];
        assert_eq!(prefixes(&deep).len(), MAX_SEGMENTS);
        assert_eq!(prefixes(&["a", "b/c", "d"]), ["a"]);
        assert!(prefixes(&["a/b", "c"]).is_empty());
    }

    #[test]
    fn only_owner_and_repository_are_folded() {
        assert_eq!(fold("Stubbi/QED/Dir/Nat.Le"), "stubbi/qed/Dir/Nat.Le");
        assert_eq!(fold("Stubbi"), "stubbi");
    }
}

#[cfg(all(test, feature = "db"))]
mod db_tests {
    use super::*;

    async fn setup() -> Option<PgPool> {
        let pool = crate::db::testdb::pool().await?;
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await
            .unwrap();
        Some(pool)
    }

    async fn project(pool: &PgPool, slug: &str, key: &str, visibility: &str) -> Uuid {
        sqlx::query_scalar(
            "insert into projects (slug, source_id, name, repo_key, visibility)
             values ($1, 's', $1, $2, $3) returning id",
        )
        .bind(slug)
        .bind(key)
        .bind(visibility)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_longest_public_address_wins() {
        let Some(pool) = setup().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let repo = project(&pool, "repo", "github.com/stubbi/qed", "public").await;
        let dir = project(&pool, "dir", "github.com/stubbi/qed//sub", "public").await;
        project(&pool, "hidden", "github.com/stubbi/qed//hidden", "private").await;
        let reserved = project(&pool, "reserved", "github.com/explore/x", "public").await;
        let at = |segments: &'static [&'static str]| {
            let pool = pool.clone();
            async move { resolve(&pool, segments).await.unwrap() }
        };
        let theorem = |project_id, address: &str, name: &str| {
            Some(Resolved::Theorem {
                project_id,
                address: address.into(),
                name: name.into(),
            })
        };
        assert_eq!(
            at(&["stubbi", "qed"]).await,
            Some(Resolved::Project {
                id: repo,
                address: "stubbi/qed".into()
            })
        );
        assert_eq!(
            at(&["stubbi", "qed", "-", "runs"]).await,
            Some(Resolved::ProjectRuns {
                id: repo,
                address: "stubbi/qed".into()
            })
        );
        assert_eq!(
            at(&["stubbi", "qed", "sub", "Nat.le"]).await,
            theorem(dir, "stubbi/qed/sub", "Nat.le")
        );
        assert_eq!(
            at(&["stubbi", "qed", "Nat.le"]).await,
            theorem(repo, "stubbi/qed", "Nat.le")
        );
        // A private project's directory is a name in the public one.
        assert_eq!(
            at(&["stubbi", "qed", "hidden", "x"]).await,
            theorem(repo, "stubbi/qed", "hidden/x")
        );
        assert_eq!(
            at(&["Stubbi", "QED", "sub", "x"]).await,
            theorem(dir, "stubbi/qed/sub", "x")
        );
        assert_eq!(
            at(&["@explore", "x", "y"]).await,
            theorem(reserved, "explore/x", "y")
        );
        assert_eq!(at(&["explore", "x", "y"]).await, None);
        assert_eq!(at(&["stubbi", "other", "y"]).await, None);
        // An encoded `/` stays in its segment: no address is made of it.
        assert_eq!(
            at(&["stubbi", "qed/sub"]).await,
            None,
            "a directory needs its own segment"
        );
        assert_eq!(at(&["stubbi/qed", "x"]).await, None);
        assert_eq!(
            at(&["stubbi", "qed", "sub/x"]).await,
            theorem(repo, "stubbi/qed", "sub/x")
        );
        assert_eq!(at(&[]).await, None);
    }
}
