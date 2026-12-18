//! The feed on Home and on profiles: what happened, newest first.
//!
//! Three kinds of event, each read by its own query and merged here:
//!
//! - **Verified**: results QED verified for the first time, one event per project and UTC day.
//! - **Checked again**: a QED run of a project that already had verified results, one event per
//!   project and UTC day. A pair counts when the same pair passed a run before.
//! - **Followed**: an account followed the reader.
//!
//! Each query reads at most `limit + 1` events older than the cursor, through the indexes of
//! `migrations/0426_feed_events.sql` and `0103_web_scale.sql`; `tests/site.rs` checks the plans.
//! Days are UTC days. An event sorts by its time and then by its key, so a page ends at a
//! well-defined place even when two events share a time.

use std::cmp::Ordering;
use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

use super::LISTED_SQL;
use super::theorems::{ROW_SELECT, TheoremRow};
use crate::db::follows::{FOLLOWED_LOGINS, OWN_LOGINS};

/// Whose events a feed shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// From the owners and accounts the account follows, and follows of it by those it follows.
    Following(Uuid),
    /// Results verified in every public project.
    All,
    /// About the account's own projects, and who followed it.
    You(Uuid),
}

/// The three queries behind the feed, for [`plan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Verified,
    CheckedAgain,
    Followed,
}

/// One entry of the feed.
#[derive(Debug, Clone)]
pub enum Event {
    /// `count` results of `project` were first verified on `run_day`; `first` holds the newest two.
    Verified {
        owner: String,
        project: String,
        repo_url: Option<String>,
        run_day: NaiveDate,
        count: i64,
        first: Vec<TheoremRow>,
        at: DateTime<Utc>,
    },
    /// QED ran `project` again. `still` results it had verified before passed again; `changed`
    /// holds results it had verified before that are no longer listed after the run.
    CheckedAgain {
        owner: String,
        project: String,
        toolchain: Option<String>,
        still: i64,
        changed: Vec<TheoremRow>,
        at: DateTime<Utc>,
    },
    /// The account with handle `by` followed the reader.
    Followed { by: String, at: DateTime<Utc> },
}

/// Where a page of the feed ends. Shown to clients as opaque base64url text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub at: DateTime<Utc>,
    pub key: String,
}

/// Most events one call returns.
pub const MAX_LIMIT: i64 = 100;

/// Most changed results one event names.
const MAX_CHANGED: usize = 10;

impl Event {
    /// When it happened: the newest result of the day, the end of the newest run, the follow.
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Event::Verified { at, .. }
            | Event::CheckedAgain { at, .. }
            | Event::Followed { at, .. } => *at,
        }
    }

    /// The cursor that ends a page at this event.
    pub fn cursor(&self) -> Cursor {
        let key = match self {
            Event::Verified {
                project, run_day, ..
            } => format!("v:{project}:{run_day}"),
            Event::CheckedAgain { project, at, .. } => {
                format!("c:{project}:{}", at.date_naive())
            }
            Event::Followed { by, .. } => format!("f:{by}"),
        };
        Cursor { at: self.at(), key }
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let raw = format!("{}.{}", self.at.timestamp_micros(), self.key);
        f.write_str(&B64.encode(raw))
    }
}

impl Cursor {
    /// The cursor `to_string` wrote, or `None` for anything else.
    pub fn parse(s: &str) -> Option<Cursor> {
        if s.len() > 400 {
            return None;
        }
        let raw = String::from_utf8(B64.decode(s).ok()?).ok()?;
        let (micros, key) = raw.split_once('.')?;
        let at = DateTime::from_timestamp_micros(micros.parse().ok()?)?;
        let known = ["v:", "c:", "f:"].iter().any(|k| key.starts_with(k));
        (known && key.is_ascii() && !key.chars().any(|c| c.is_ascii_control())).then(|| Cursor {
            at,
            key: key.to_string(),
        })
    }

    /// Before every event: where the first page starts.
    fn start() -> Cursor {
        Cursor {
            at: Utc
                .with_ymd_and_hms(9999, 12, 31, 0, 0, 0)
                .single()
                .unwrap_or(DateTime::<Utc>::MAX_UTC),
            key: String::new(),
        }
    }
}

/// Newest first: by time, then by key, bytewise as Postgres compares under `collate "C"`.
fn newest_first(a: &Event, b: &Event) -> Ordering {
    let (a, b) = (a.cursor(), b.cursor());
    b.at.cmp(&a.at)
        .then_with(|| b.key.as_bytes().cmp(a.key.as_bytes()))
}

/// The page of events in `scope` that come after `before`, newest first, at most `limit` (up to
/// [`MAX_LIMIT`]), and the cursor of the next page when there is one.
pub async fn events(
    pool: &PgPool,
    scope: Scope,
    before: Option<&Cursor>,
    limit: i64,
) -> sqlx::Result<(Vec<Event>, Option<Cursor>)> {
    let limit = limit.clamp(0, MAX_LIMIT);
    if limit == 0 {
        return Ok((Vec::new(), None));
    }
    let start = Cursor::start();
    let p = Params {
        account: account(scope),
        before: before.unwrap_or(&start),
        n: limit + 1,
    };
    let mut all = verified(pool, scope, &p).await?;
    if scope != Scope::All {
        all.extend(checked_again(pool, scope, &p).await?);
        all.extend(followed(pool, scope, &p).await?);
    }
    all.sort_by(newest_first);
    let more = all.len() as i64 > limit;
    all.truncate(limit as usize);
    let next = if more {
        all.last().map(Event::cursor)
    } else {
        None
    };
    Ok((all, next))
}

/// The plan of the queries behind `kind` in `scope`, as JSON text, for the performance tests.
pub async fn plan(conn: &mut PgConnection, kind: Kind, scope: Scope) -> sqlx::Result<String> {
    let start = Cursor::start();
    let p = Params {
        account: account(scope),
        before: &start,
        n: 21,
    };
    let sqls = match kind {
        Kind::Verified => vec![verified_sql(scope), first_sql()],
        Kind::CheckedAgain => vec![checked_sql(scope), changed_sql()],
        Kind::Followed => vec![followed_sql(scope)],
    };
    let mut out = String::new();
    for (i, sql) in sqls.iter().enumerate() {
        let explain = format!("explain (format json) {sql}");
        let q = sqlx::query_scalar::<_, serde_json::Value>(&explain);
        // The second query of a kind reads rows of the groups the first found.
        let q = if i == 0 {
            p.bind_scalar(q)
        } else if kind == Kind::Verified {
            q.bind(vec![Uuid::nil()]).bind(vec![start.at])
        } else {
            q.bind(vec![Uuid::nil()])
        };
        out.push_str(&q.fetch_one(&mut *conn).await?.to_string());
    }
    Ok(out)
}

struct Params<'a> {
    account: Uuid,
    before: &'a Cursor,
    n: i64,
}

impl Params<'_> {
    /// `$1` the account, `$2` and `$3` the cursor, `$4` how many to read.
    fn bind<'q, O>(
        &self,
        q: sqlx::query::QueryAs<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments>,
    ) -> sqlx::query::QueryAs<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments> {
        q.bind(self.account)
            .bind(self.before.at)
            .bind(self.before.key.clone())
            .bind(self.n)
    }

    fn bind_scalar<'q, O>(
        &self,
        q: sqlx::query::QueryScalar<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments>,
    ) -> sqlx::query::QueryScalar<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments> {
        q.bind(self.account)
            .bind(self.before.at)
            .bind(self.before.key.clone())
            .bind(self.n)
    }
}

fn account(scope: Scope) -> Uuid {
    match scope {
        Scope::Following(id) | Scope::You(id) => id,
        Scope::All => Uuid::nil(),
    }
}

/// A listed, public result `t`.
fn listed(t: &str) -> String {
    format!("{t}.status in {LISTED_SQL} and {t}.visibility = 'public'")
}

/// `x` comes after the cursor `($2, $3)`, newest first.
fn older(at: &str, key: &str) -> String {
    format!("({at} < $2 or {at} = $2 and ({key}) collate \"C\" < $3)")
}

/// The CTEs that name the projects in `scope` as `ps(pid, slug)`, ending with a comma.
fn scope_ctes(scope: Scope) -> String {
    let owned = |logins: &str| {
        format!(
            "logins as ({logins}),
             ps(pid, slug) as (
                 select p.id, p.slug from projects p
                 where p.visibility = 'public' and p.repo_key like 'github.com/%'
                   and split_part(p.repo_key, '/', 2) in (select login from logins)),"
        )
    };
    match scope {
        Scope::Following(_) => owned(FOLLOWED_LOGINS),
        Scope::You(_) => owned(OWN_LOGINS),
        Scope::All => {
            "ps(pid, slug) as (select p.id, p.slug from projects p where p.visibility = 'public'),"
                .to_string()
        }
    }
}

/// The GitHub owner of the project `p`, or empty text for a project elsewhere.
const OWNER: &str =
    "case when p.repo_key like 'github.com/%' then split_part(p.repo_key, '/', 2) else '' end";

/// A recursive CTE `name(pid, slug, day, at, depth)`: for each project of `from(pid, slug)`, its
/// days with first verified results, newest first, from the day of the cursor, at most `depth`
/// days. `at` is the newest result of the day. Each step is one probe of
/// `web_theorems_project_new`.
fn walk(name: &str, from: &str, depth: &str) -> String {
    let l = listed("t");
    format!(
        "{name}(pid, slug, day, at, depth) as (
             select s.pid, s.slug, d.day, h.at, 1
             from {from} s
             cross join lateral (
                 select t.first_verified_at as ts from theorems t
                 where t.project_id = s.pid and {l} and t.first_verified_at <= $2
                 order by t.first_verified_at desc nulls last, t.id desc limit 1) r
             cross join lateral (select date_trunc('day', r.ts, 'UTC') as day) d
             cross join lateral (
                 select t.first_verified_at as at from theorems t
                 where t.project_id = s.pid and {l}
                   and t.first_verified_at < d.day + interval '24 hours'
                 order by t.first_verified_at desc nulls last, t.id desc limit 1) h
             union all
             select w.pid, w.slug, date_trunc('day', n.ts, 'UTC'), n.ts, w.depth + 1
             from {name} w
             cross join lateral (
                 select t.first_verified_at as ts from theorems t
                 where t.project_id = w.pid and {l} and t.first_verified_at < w.day
                 order by t.first_verified_at desc nulls last, t.id desc limit 1) n
             where w.depth < {depth})"
    )
}

/// The key of a day group of kind `kind` (`v` or `c`).
fn day_key(kind: &str, slug: &str, day: &str) -> String {
    format!("'{kind}:' || {slug} || ':' || to_char({day} at time zone 'UTC', 'YYYY-MM-DD')")
}

/// Verified events: two passes over the projects in scope. The first finds each project's newest
/// day after the cursor; only the `$4` projects with the newest such days can hold the next `$4`
/// events, and the second pass walks their days.
fn verified_sql(scope: Scope) -> String {
    let ctes = scope_ctes(scope);
    let heads = walk("heads", "ps", "2");
    let walked = walk("walked", "top", "$4 + 1");
    let key = day_key("v", "w.slug", "w.day");
    let newer = older("w.at", "k.key");
    let l = listed("t");
    format!(
        "with recursive {ctes}
         {heads},
         keyed as (
             select w.pid, w.slug, w.at, k.key from heads w
             cross join lateral (select {key} as key) k where {newer}),
         top(pid, slug) as (
             select pid, slug from (
                 select distinct on (pid) pid, slug, at, key from keyed
                 order by pid, at desc, key collate \"C\" desc) x
             order by at desc, key collate \"C\" desc limit $4),
         {walked},
         groups as (
             select w.pid, w.slug, w.day, w.at, k.key from walked w
             cross join lateral (select {key} as key) k where {newer}
             order by w.at desc, k.key collate \"C\" desc limit $4)
         select g.pid, g.slug, g.day, (g.day at time zone 'UTC')::date as run_day, g.at,
                {OWNER} as owner, p.repo_url,
                (select count(*) from theorems t
                 where t.project_id = g.pid and {l} and t.first_verified_at >= g.day
                   and t.first_verified_at < g.day + interval '24 hours') as count
         from groups g join projects p on p.id = g.pid"
    )
}

/// The newest two results of each group `($1[i], $2[i])`: project and day.
fn first_sql() -> String {
    let l = listed("t2");
    format!(
        "{ROW_SELECT}
         where t.id in (
             select x.id from unnest($1::uuid[], $2::timestamptz[]) g(pid, day)
             cross join lateral (
                 select t2.id from theorems t2
                 where t2.project_id = g.pid and {l} and t2.first_verified_at >= g.day
                   and t2.first_verified_at < g.day + interval '24 hours'
                 order by t2.first_verified_at desc nulls last, t2.id desc limit 2) x)
         order by t.first_verified_at desc, t.id desc"
    )
}

#[derive(FromRow)]
struct VerifiedRow {
    pid: Uuid,
    slug: String,
    day: DateTime<Utc>,
    run_day: NaiveDate,
    at: DateTime<Utc>,
    owner: String,
    repo_url: Option<String>,
    count: i64,
}

async fn verified(pool: &PgPool, scope: Scope, p: &Params<'_>) -> sqlx::Result<Vec<Event>> {
    let sql = verified_sql(scope);
    let groups: Vec<VerifiedRow> = p.bind(sqlx::query_as(&sql)).fetch_all(pool).await?;
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let pids: Vec<Uuid> = groups.iter().map(|g| g.pid).collect();
    let days: Vec<DateTime<Utc>> = groups.iter().map(|g| g.day).collect();
    let rows: Vec<TheoremRow> = sqlx::query_as(&first_sql())
        .bind(pids)
        .bind(days)
        .fetch_all(pool)
        .await?;
    Ok(groups
        .into_iter()
        .map(|g| {
            let first = rows
                .iter()
                .filter(|t| {
                    t.project_slug == g.slug
                        && t.first_verified_at.map(|at| at.date_naive()) == Some(g.run_day)
                })
                .take(2)
                .cloned()
                .collect();
            Event::Verified {
                owner: g.owner,
                project: g.slug,
                repo_url: g.repo_url,
                run_day: g.run_day,
                count: g.count,
                first,
                at: g.at,
            }
        })
        .collect())
}

/// Runs that checked a project in scope again, one group per project and day, with what they
/// found. A project run counts when the project had listed results first verified before it
/// started; a pair run when the same pair passed before it. `still` adds, for the newest project
/// run of the day, the declarations it recorded less those it verified for the first time and
/// those it took off the list, and the pairs that passed again that day.
fn checked_sql(scope: Scope) -> String {
    let ctes = scope_ctes(scope);
    let l = listed("t");
    let key = day_key("c", "x.slug", "x.day");
    let newer = older("x.at", "x.key");
    let qed = "v.runner = 'qed' and v.visibility = 'public' and v.result in ('pass', 'fail')
               and v.finished_at < date_trunc('day', $2::timestamptz, 'UTC') + interval '24 hours'";
    format!(
        "with {ctes}
         runs as (
             select s.pid, s.slug, v.id as vid, v.started_at, v.finished_at as at, v.result,
                    coalesce(b.toolchain, e.toolchain) as toolchain, false as pair, null::uuid as cand
             from ps s
             join builds b on b.project_id = s.pid and b.visibility = 'public'
             join verifications v on v.build_id = b.id
             left join environments e on e.id = v.environment_id
             where {qed}
               and exists (select 1 from theorems t where t.project_id = s.pid and {l}
                           and t.first_verified_at < v.started_at)
             union all
             select s.pid, s.slug, v.id, v.started_at, v.finished_at, v.result, e.toolchain, true, c.id
             from ps s
             join candidates c on c.project_id = s.pid and c.visibility = 'public'
             join verifications v on v.candidate_id = c.id and v.build_id is null
             left join environments e on e.id = v.environment_id
             where {qed}
               and exists (select 1 from verifications b4 where b4.candidate_id = c.id
                           and b4.runner = 'qed' and b4.result = 'pass' and b4.visibility = 'public'
                           and b4.finished_at < v.started_at)),
         days as (
             select pid, slug, date_trunc('day', at, 'UTC') as day, max(at) as at,
                    (array_agg(toolchain order by at desc, vid desc))[1] as toolchain,
                    (array_agg(vid order by at desc, vid desc) filter (where not pair))[1] as build_vid,
                    (array_agg(started_at order by at desc, vid desc) filter (where not pair))[1] as build_started,
                    (array_agg(at order by at desc, vid desc) filter (where not pair))[1] as build_at,
                    count(distinct cand) filter (where pair and result = 'pass') as pairs_passed,
                    array_agg(vid) as vids
             from runs group by pid, slug, date_trunc('day', at, 'UTC')),
         groups as (
             select x.*, {key} as key from days x),
         page as (
             select x.* from groups x where {newer}
             order by x.at desc, x.key collate \"C\" desc limit $4)
         select x.slug, x.at, x.toolchain, x.vids, {OWNER} as owner,
                x.pairs_passed + case when x.build_vid is null then 0 else
                    (select count(*) from declarations d where d.verification_id = x.build_vid)
                    - (select count(*) from theorems t where t.project_id = x.pid and {l}
                       and t.first_verified_at >= x.build_started and t.first_verified_at <= x.build_at)
                    - (select count(*) from theorems t where t.latest_verification_id = x.build_vid
                       and t.status not in {LISTED_SQL} and t.first_verified_at is not null)
                end as still
         from page x join projects p on p.id = x.pid"
    )
}

/// Results that runs `$1` took off the list, having been verified before: at most
/// [`MAX_CHANGED`] for each run.
fn changed_sql() -> String {
    format!(
        "{ROW_SELECT}
         where t.id in (
             select x.id from unnest($1::uuid[]) g(vid)
             cross join lateral (
                 select t2.id from theorems t2
                 where t2.latest_verification_id = g.vid and t2.status not in {LISTED_SQL}
                   and t2.first_verified_at is not null
                 limit {MAX_CHANGED}) x)
         order by t.name, t.id"
    )
}

#[derive(FromRow)]
struct CheckedRow {
    slug: String,
    at: DateTime<Utc>,
    toolchain: Option<String>,
    vids: Vec<Uuid>,
    owner: String,
    still: i64,
}

async fn checked_again(pool: &PgPool, scope: Scope, p: &Params<'_>) -> sqlx::Result<Vec<Event>> {
    let sql = checked_sql(scope);
    let groups: Vec<CheckedRow> = p.bind(sqlx::query_as(&sql)).fetch_all(pool).await?;
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let vids: Vec<Uuid> = groups.iter().flat_map(|g| g.vids.clone()).collect();
    let rows: Vec<TheoremRow> = sqlx::query_as(&changed_sql())
        .bind(vids)
        .fetch_all(pool)
        .await?;
    Ok(groups
        .into_iter()
        .map(|g| {
            let changed = rows
                .iter()
                .filter(|t| t.verification_id.is_some_and(|v| g.vids.contains(&v)))
                .take(MAX_CHANGED)
                .cloned()
                .collect();
            Event::CheckedAgain {
                owner: g.owner,
                project: g.slug,
                toolchain: g.toolchain,
                still: g.still,
                changed,
                at: g.at,
            }
        })
        .collect())
}

/// Follows of the account, each follower once, at its first follow; in Following only by those
/// the account follows. The key is the follower's handle.
fn followed_sql(scope: Scope) -> String {
    let theirs = match scope {
        Scope::Following(_) => {
            "and f.follower_id in (select g.identity_id from follows g
                                   where g.follower_id = $1 and g.identity_id is not null)"
        }
        _ => "",
    };
    let newer = older("f.created_at", "'f:' || substr(i.handle, 5)");
    format!(
        "select substr(i.handle, 5) as by, f.created_at as at
         from follows f join identities i on i.id = f.follower_id
         where f.identity_id = $1 and f.follower_id <> $1 and i.handle like 'qed:%' {theirs}
           and {newer}
           and not exists (select 1 from follows e
                           where e.follower_id = f.follower_id and e.identity_id = f.identity_id
                             and (e.created_at, e.handle) < (f.created_at, f.handle))
         order by f.created_at desc, ('f:' || substr(i.handle, 5)) collate \"C\" desc
         limit $4"
    )
}

#[derive(FromRow)]
struct FollowedRow {
    by: String,
    at: DateTime<Utc>,
}

async fn followed(pool: &PgPool, scope: Scope, p: &Params<'_>) -> sqlx::Result<Vec<Event>> {
    let sql = followed_sql(scope);
    let rows: Vec<FollowedRow> = p.bind(sqlx::query_as(&sql)).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|r| Event::Followed { by: r.by, at: r.at })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_reads_back_and_rejects_anything_else() {
        let c = Cursor {
            at: DateTime::from_timestamp_micros(1_766_000_000_123_456).unwrap(),
            key: "v:mathlib:2026-12-01".into(),
        };
        assert_eq!(Cursor::parse(&c.to_string()), Some(c.clone()));
        assert!(!c.to_string().contains(['+', '/', '=']));
        for bad in ["", "x", "%%%", &B64.encode("12.k:x"), &B64.encode("a.v:x")] {
            assert_eq!(Cursor::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn events_sort_newest_first_then_by_key() {
        let at = DateTime::from_timestamp_micros(1_766_000_000_000_000).unwrap();
        let f = |by: &str| Event::Followed { by: by.into(), at };
        let mut es = [f("a"), f("b")];
        es.sort_by(newest_first);
        assert_eq!(es[0].cursor().key, "f:b");
    }
}
