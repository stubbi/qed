//! Owners: the GitHub account a project's repository belongs to. Until someone claims it, an
//! owner is known only from repository addresses, so it is shown as unclaimed and has no account.
//! Attribution follows the repository, never a name or an email address.

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::LISTED_SQL;
use super::registry::{PROJECT_SELECT, Project};
use super::theorems::{ROW_SELECT, TheoremRow};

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

/// The handles whose profiles QED indexes, as a query with the keyset bounds `$1 <= handle < $3`
/// (`$3` null for no upper bound) and the row limit `$2`. A profile is indexed when the summary
/// views show a verified result in the projects it owns (`OWNED`): a GitHub owner of one, an
/// account that claimed such an owner, or an account that published one itself. Each branch starts
/// from an index in handle order (`web_owner_stats_key`, `identities_handle_key`), tests the claims
/// and projects of each account with a semi-join, and stops at the limit. Nothing is sorted
/// before a limit, so a page costs in proportion to its size.
const INDEXED_HANDLES: &str = "
    (select o.login as handle from web_owner_stats o
     where o.verified > 0 and o.login >= $1 and (o.login < $3 or $3 is null)
     order by o.login limit $2)
    union
    (select substr(i.handle, 5) as handle from identities i
     where i.handle like 'qed:%'
       and i.handle >= 'qed:' || $1 and (i.handle < 'qed:' || $3 or $3 is null)
       and exists (select 1 from owner_claims c
                   join web_owner_stats o on o.login = lower(c.login) and o.verified > 0
                   where c.identity_id = i.id)
     order by i.handle limit $2)
    union
    (select substr(i.handle, 5) as handle from identities i
     where i.handle like 'qed:%'
       and i.handle >= 'qed:' || $1 and (i.handle < 'qed:' || $3 or $3 is null)
       and exists (select 1 from projects p
                   join web_project_stats s on s.project_id = p.id and s.verified > 0
                   where p.owner_id = i.id and p.visibility = 'public')
     order by i.handle limit $2)";

fn indexed_handles_sql() -> String {
    format!("select handle from ({INDEXED_HANDLES}) h order by handle limit $2")
}

/// The handles whose profiles QED indexes, from `from` up to but not including `to`, at most
/// `limit`, in handle order. Read from the summary views, never from a count over theorems.
pub async fn indexed_handles(
    pool: &PgPool,
    from: &str,
    to: Option<&str>,
    limit: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(&indexed_handles_sql())
        .bind(from)
        .bind(limit)
        .bind(to)
        .fetch_all(pool)
        .await
}

/// The first handle of each profile sitemap shard of `size` profiles, for the sitemap index.
pub async fn indexed_bounds(pool: &PgPool, size: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "select handle from (
             select handle, row_number() over (order by handle) as n
             from ({INDEXED_HANDLES}) h
         ) x where n % $4 = 1 order by handle"
    ))
    .bind("")
    .bind(i64::MAX)
    .bind(None::<&str>)
    .bind(size.max(1))
    .fetch_all(pool)
    .await
}

/// The plan of [`indexed_handles`] for the performance tests, as JSON text.
pub async fn indexed_handles_plan(conn: &mut PgConnection, limit: i64) -> sqlx::Result<String> {
    Ok(sqlx::query_scalar::<_, serde_json::Value>(&format!(
        "explain (format json) {}",
        indexed_handles_sql()
    ))
    .bind("")
    .bind(limit)
    .bind(None::<&str>)
    .fetch_one(conn)
    .await?
    .to_string())
}

/// The public projects of a profile, as a query of one column `id`: those whose GitHub
/// repositories belong to one of the lower-case logins `$1`, and those the account `$2` published
/// itself. Each half reads its own index (`web_projects_repo_owner`, `web_projects_owner`).
pub(crate) const OWNED: &str = "
    select p.id from projects p
    where p.repo_key like 'github.com/%' and split_part(p.repo_key, '/', 2) = any($1)
      and p.visibility = 'public'
    union
    select p.id from projects p where p.owner_id = $2 and p.visibility = 'public'";

pub(crate) fn lower(logins: &[String]) -> Vec<String> {
    logins.iter().map(|l| l.to_ascii_lowercase()).collect()
}

/// The numbers at the top of a profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Summary {
    /// Listed results QED verified without extra axioms.
    pub verified: i64,
    /// Listed results that hold under axioms beyond Lean's standard ones.
    pub conditional: i64,
    /// Uses of these results by other listed results.
    pub uses: i64,
    /// When a QED run of any of these projects last finished with a verdict, passed or failed.
    pub last_checked: Option<DateTime<Utc>>,
}

fn summary_sql() -> String {
    format!(
        "with ps as ({OWNED})
         select coalesce(sum(s.verified), 0)::int8 as verified,
                coalesce(sum(s.conditional), 0)::int8 as conditional,
                (select coalesce(sum(u.uses), 0)::int8 from web_project_usage u
                 where u.project_id in (select id from ps)) as uses,
                (select max(c.checked_at) from web_project_checks c
                 where c.project_id in (select id from ps)) as last_checked
         from ps join web_project_stats s on s.project_id = ps.id"
    )
}

/// The numbers of a profile: the GitHub owners `logins` and the projects the account
/// `native_owner` published. Read from the summary views, one row per project, so the cost does
/// not grow with the number of results.
pub async fn summary(
    pool: &PgPool,
    logins: &[String],
    native_owner: Option<Uuid>,
) -> sqlx::Result<Summary> {
    sqlx::query_as(&summary_sql())
        .bind(lower(logins))
        .bind(native_owner)
        .fetch_one(pool)
        .await
}

/// Most days the activity of a profile covers.
pub const ACTIVITY_DAYS: i64 = 365;

fn first_sql() -> String {
    format!(
        "with ps as ({OWNED})
         select min(f.day) from ps cross join lateral (
             select d.day from web_project_days d where d.project_id = ps.id
             order by d.day limit 1) f"
    )
}

fn days_sql() -> String {
    format!(
        "with ps as ({OWNED})
         select d.day, sum(d.n)::int8 as n
         from ps join web_project_days d on d.project_id = ps.id and d.day >= $3
         group by d.day order by d.day"
    )
}

/// Results first verified per UTC day, from the day of the profile's first result or a year
/// before today, whichever is later, to today: one entry per day, days without results too. Empty
/// when the profile has no result. Read from `web_project_days`, one row per project and day, so
/// no request counts results.
pub async fn activity(
    pool: &PgPool,
    logins: &[String],
    native_owner: Option<Uuid>,
) -> sqlx::Result<Vec<(NaiveDate, i64)>> {
    let logins = lower(logins);
    let first: Option<NaiveDate> = sqlx::query_scalar(&first_sql())
        .bind(&logins)
        .bind(native_owner)
        .fetch_one(pool)
        .await?;
    let Some(first) = first else {
        return Ok(Vec::new());
    };
    let today = Utc::now().date_naive();
    let start = first.max(today - TimeDelta::days(ACTIVITY_DAYS - 1));
    if start > today {
        return Ok(Vec::new());
    }
    let counted: Vec<(NaiveDate, i64)> = sqlx::query_as(&days_sql())
        .bind(&logins)
        .bind(native_owner)
        .bind(start)
        .fetch_all(pool)
        .await?;
    Ok(dense(start, today, &counted))
}

/// Every day from `start` to `end`, with the count `counted` gives it or zero.
fn dense(start: NaiveDate, end: NaiveDate, counted: &[(NaiveDate, i64)]) -> Vec<(NaiveDate, i64)> {
    start
        .iter_days()
        .take_while(|d| *d <= end)
        .map(|d| {
            let n = counted
                .binary_search_by_key(&d, |(day, _)| *day)
                .map(|i| counted[i].1)
                .unwrap_or(0);
            (d, n)
        })
        .collect()
}

fn most_used_sql() -> String {
    format!(
        "with ps as ({OWNED})
         select t.id from ps
         join web_project_usage w on w.project_id = ps.id
         cross join unnest(w.most_used, w.most_used_by) m(id, used_by)
         join theorems t on t.id = m.id
         where t.status in {LISTED_SQL} and t.visibility = 'public'
         order by m.used_by desc, t.name, t.id limit $3"
    )
}

/// The `n` most used results of a profile, most used first, from the six most used of each of
/// its projects.
pub async fn most_used(
    pool: &PgPool,
    logins: &[String],
    native_owner: Option<Uuid>,
    n: i64,
) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(&most_used_sql())
        .bind(lower(logins))
        .bind(native_owner)
        .bind(n)
        .fetch_all(pool)
        .await
}

/// The listed public results `ids`, in that order, each with the number of listed results that
/// use it. An id that is not listed and public is left out.
fn results_sql() -> String {
    format!(
        "{ROW_SELECT} where t.id = any($1) and t.status in {LISTED_SQL} and t.visibility = 'public'"
    )
}

const USES_SQL: &str = "select t.id, u.used_by from theorems t
     join web_usage_stats u on u.name = t.name where t.id = any($1)";

pub async fn results(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<(TheoremRow, i64)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<TheoremRow> = sqlx::query_as(&results_sql())
        .bind(ids)
        .fetch_all(pool)
        .await?;
    let uses: Vec<(Uuid, i64)> = sqlx::query_as(USES_SQL).bind(ids).fetch_all(pool).await?;
    Ok(ids
        .iter()
        .filter_map(|id| {
            let row = rows.iter().find(|r| r.id == *id)?.clone();
            let n = uses.iter().find(|(u, _)| u == id).map_or(0, |(_, n)| *n);
            Some((row, n))
        })
        .collect())
}

fn projects_sql() -> String {
    format!(
        "select * from ({PROJECT_SELECT} where p.id in ({OWNED})) x
         where theorems > 0 order by theorems desc, name"
    )
}

/// The public projects of a profile with at least one listed result, largest first.
pub async fn projects_of(
    pool: &PgPool,
    logins: &[String],
    native_owner: Option<Uuid>,
) -> sqlx::Result<Vec<Project>> {
    sqlx::query_as(&projects_sql())
        .bind(lower(logins))
        .bind(native_owner)
        .fetch_all(pool)
        .await
}

/// When QED last checked each of the projects `ids` (`web_project_checks`): a public QED run of it
/// finished with a verdict, passed or failed. Projects never checked are left out.
pub async fn checked(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<(Uuid, DateTime<Utc>)>> {
    sqlx::query_as(CHECKED_SQL).bind(ids).fetch_all(pool).await
}

const CHECKED_SQL: &str =
    "select project_id, checked_at from web_project_checks where project_id = any($1)";

/// The queries of a profile, for [`plan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    Summary,
    First,
    Days,
    MostUsed,
    /// The rows of chosen results, by id.
    Results,
    /// How often each chosen result is used.
    Uses,
    /// The projects tab.
    Projects,
    /// When each project was last checked.
    Checked,
}

/// The plan of `read` for the owner `login` and the account `owner`, as JSON text, for the
/// performance tests.
pub async fn plan(
    conn: &mut PgConnection,
    read: Read,
    login: &str,
    owner: Uuid,
) -> sqlx::Result<String> {
    let sql = match read {
        Read::Summary => summary_sql(),
        Read::First => first_sql(),
        Read::Days => days_sql(),
        Read::MostUsed => most_used_sql(),
        Read::Results => results_sql(),
        Read::Uses => USES_SQL.to_owned(),
        Read::Projects => projects_sql(),
        Read::Checked => CHECKED_SQL.to_owned(),
    };
    if matches!(read, Read::Results | Read::Uses | Read::Checked) {
        // Six ids, as a profile pins at most six results.
        let ids: Vec<Uuid> = (0..6).map(|_| Uuid::new_v4()).collect();
        return Ok(sqlx::query_scalar::<_, serde_json::Value>(&format!(
            "explain (format json) {sql}"
        ))
        .bind(ids)
        .fetch_one(conn)
        .await?
        .to_string());
    }
    let explain = format!("explain (format json) {sql}");
    let q = sqlx::query_scalar::<_, serde_json::Value>(&explain)
        .bind(vec![login.to_ascii_lowercase()])
        .bind(Some(owner));
    let q = match read {
        Read::Days => q.bind(Utc::now().date_naive() - TimeDelta::days(ACTIVITY_DAYS)),
        Read::MostUsed => q.bind(6_i64),
        _ => q,
    };
    Ok(q.fetch_one(conn).await?.to_string())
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
    fn activity_has_one_entry_per_day_with_zeros_between() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let got = dense(d(12, 1), d(12, 4), &[(d(12, 2), 3), (d(12, 4), 1)]);
        assert_eq!(
            got,
            vec![(d(12, 1), 0), (d(12, 2), 3), (d(12, 3), 0), (d(12, 4), 1)]
        );
        assert_eq!(dense(d(12, 1), d(12, 1), &[]), vec![(d(12, 1), 0)]);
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
