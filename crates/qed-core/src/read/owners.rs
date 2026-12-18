//! Owners: the GitHub account a project's repository belongs to. Until someone claims it, an
//! owner is known only from repository addresses, so it is shown as unclaimed and has no account.
//! Attribution follows the repository, never a name or an email address.

use sqlx::PgPool;

use super::registry::{PROJECT_SELECT, Project};

/// A GitHub login: 1 to 39 letters, digits and single hyphens, not at either end.
pub fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 39
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !login.starts_with('-')
        && !login.ends_with('-')
        && !login.contains("--")
}

/// The login that owns a GitHub repository address, as the address writes it.
pub fn github_owner(repo_url: &str) -> Option<&str> {
    let rest = repo_url
        .strip_prefix("https://github.com/")
        .or_else(|| repo_url.strip_prefix("http://github.com/"))?;
    let mut parts = rest.split('/');
    let owner = parts.next()?;
    parts.next().filter(|r| !r.is_empty())?;
    valid_login(owner).then_some(owner)
}

/// The profile address of the owner of `repo_url`, with its login.
pub fn of(repo_url: Option<&str>) -> Option<(String, String)> {
    let login = github_owner(repo_url?)?;
    Some((login.to_string(), page(login)))
}

/// The address of the page of `login`: `/{login}` in lower case. A login that is a name of a QED
/// page stays at `/@{login}`, where the owner's page was before handles moved to the root.
pub fn page(login: &str) -> String {
    let lower = login.to_ascii_lowercase();
    if crate::names::is_reserved(&lower) {
        format!("/@{lower}")
    } else {
        format!("/{lower}")
    }
}

/// The public projects whose repositories `login` owns, largest first. Letter case is ignored, as
/// GitHub ignores it.
pub async fn projects(pool: &PgPool, login: &str) -> Result<Vec<Project>, sqlx::Error> {
    if !valid_login(login) {
        return Ok(vec![]);
    }
    let sql = format!(
        "select * from ({PROJECT_SELECT} where p.repo_key like $1) x
         order by theorems desc, name"
    );
    sqlx::query_as(&sql)
        .bind(format!("github.com/{}/%", login.to_ascii_lowercase()))
        .fetch_all(pool)
        .await
}

/// Every owner with at least one listed theorem, as its repositories write the login, with the
/// number of listed theorems. For the sitemap.
pub async fn listed(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        "select min(split_part(substr(p.repo_url, 20), '/', 1)) as login,
                sum(ps.verified + ps.conditional)::bigint as theorems
         from projects p join web_project_stats ps on ps.project_id = p.id
         where p.visibility = 'public' and p.repo_key like 'github.com/%'
           and p.repo_url like 'https://github.com/%'
         group by split_part(p.repo_key, '/', 2)
         having sum(ps.verified + ps.conditional) > 0
         order by 2 desc",
    )
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_come_from_github_addresses_only() {
        assert_eq!(
            github_owner("https://github.com/leanprover-community/mathlib4"),
            Some("leanprover-community")
        );
        assert_eq!(
            github_owner("https://github.com/OpenAI/x.git"),
            Some("OpenAI")
        );
        assert_eq!(github_owner("https://github.com/alice"), None);
        assert_eq!(github_owner("https://github.com/alice/"), None);
        assert_eq!(github_owner("https://gitlab.com/alice/x"), None);
        assert_eq!(
            github_owner("https://github.com.evil.example/alice/x"),
            None
        );
        assert_eq!(github_owner("https://github.com/-bad/x"), None);
        assert_eq!(github_owner("https://github.com/a_b/x"), None);
        assert_eq!(
            of(Some("https://github.com/lefttosolve2/open-math-agents")),
            Some(("lefttosolve2".into(), "/lefttosolve2".into()))
        );
        assert_eq!(page("Learn"), "/@learn");
        assert_eq!(page("Ada"), "/ada");
        assert_eq!(of(None), None);
    }

    #[test]
    fn logins_follow_github_rules() {
        assert!(valid_login("a"));
        assert!(valid_login("leanprover-community"));
        assert!(!valid_login(""));
        assert!(!valid_login("a--b"));
        assert!(!valid_login("a%"));
        assert!(!valid_login(&"a".repeat(40)));
    }
}
