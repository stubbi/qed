//! The feed on Home and on profiles: what happened, newest first.
//!
//! Three kinds of event, each read by its own query and merged here:
//!
//! - **Verified**: results QED verified for the first time, one event per project and UTC day.
//! - **Checked again**: a QED run of a project that already had verified results, one event per
//!   run, described only by what the run itself recorded: its verdict and its toolchain.
//! - **Followed**: an account followed the reader.
//!
//! Each query reads events older than the cursor newest first through an index
//! (`migrations/0426_feed_events.sql`, `0103_web_scale.sql`) and stops after `limit + 1`;
//! `tests/site.rs` checks the plans. A count in an event stops at [`MAX_COUNT`].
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
use crate::db::follows::FOLLOWED_LOGINS;

/// Whose events a feed shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// From the owners and accounts the account follows, and follows of it by those it follows.
    Following(Uuid),
    /// Results verified in every public project.
    All,
    /// About the account's own projects (of the GitHub owners it claimed, and those it published on
    /// QED), and who followed it.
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
    /// When `more_than` is set there were more than [`MAX_COUNT`] and `count` is `MAX_COUNT`.
    /// `owner`, here and below, is the project's GitHub owner, or the handle of the account that
    /// published it on QED, or empty.
    Verified {
        owner: String,
        project: String,
        /// The project's address, which its page is built from ([`crate::address`]).
        address: String,
        repo_url: Option<String>,
        run_day: NaiveDate,
        count: i64,
        more_than: bool,
        first: Vec<TheoremRow>,
        at: DateTime<Utc>,
    },
    /// QED ran `project` again in the run `run_id` (the verification, `/runs/{run_id}`), which
    /// passed or did not.
    CheckedAgain {
        owner: String,
        project: String,
        repo_url: Option<String>,
        run_id: Uuid,
        passed: bool,
        toolchain: Option<String>,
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

/// Highest count of results an event states exactly.
pub const MAX_COUNT: i64 = 10_000;

impl Event {
    /// When it happened: the newest result of the day, the end of the run, the follow.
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
            Event::CheckedAgain { run_id, .. } => format!("c:{run_id}"),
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
        Kind::CheckedAgain => vec![checked_sql(scope)],
        Kind::Followed => vec![followed_sql(scope)],
    };
    let mut out = String::new();
    for (i, sql) in sqls.iter().enumerate() {
        let explain = format!("explain (format json) {sql}");
        let q = sqlx::query_scalar::<_, serde_json::Value>(&explain);
        // The second query of Verified reads the rows of the groups the first found.
        let q = if i == 0 {
            p.bind_scalar(q)
        } else {
            q.bind(vec![Uuid::nil()]).bind(vec![start.at])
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

/// The CTEs that name the projects in `scope` as `ps(pid, slug)`, ending with a comma. Your own
/// projects are those of the GitHub owners you claimed, and those you published on QED yourself
/// (`web_projects_owner`), as a profile counts them. Following has those of the owners and
/// accounts you follow, the same way.
fn scope_ctes(scope: Scope) -> String {
    let owned = |logins: &str, native: &str| {
        format!(
            "logins as materialized ({logins}),
             ps(pid, slug) as (
                 select p.id, p.slug from logins l
                 cross join lateral (
                     select p.id, p.slug from projects p
                     where p.repo_key like 'github.com/%'
                       and split_part(p.repo_key, '/', 2) = l.login
                       and p.visibility = 'public') p
                 union
                 {native}),"
        )
    };
    match scope {
        // The projects followed accounts published on QED themselves count with the owners.
        Scope::Following(_) => owned(
            FOLLOWED_LOGINS,
            "select p.id, p.slug from follows f
                 join projects p on p.owner_id = f.identity_id
                 where f.follower_id = $1 and p.visibility = 'public'",
        ),
        // Only the owners the account claimed: the login it signs in with is no claim until
        // GitHub confirms the account still holds it (ADR 0013).
        Scope::You(_) => owned(
            CLAIMED_LOGINS,
            "select p.id, p.slug from projects p
                 where p.owner_id = $1 and p.visibility = 'public'",
        ),
        // New across QED walks every listed result instead (`all_groups`).
        Scope::All => String::new(),
    }
}

/// The GitHub owners the account `$1` claimed, as a query of one column `login`: the same owners
/// its profile lists.
const CLAIMED_LOGINS: &str = "select login from owner_claims where identity_id = $1";

/// Whose the project `p` is: its GitHub owner, else the handle of the account that published it
/// on QED (one probe of `identities_pkey`), else empty text.
const OWNER: &str = "case when p.repo_key like 'github.com/%' then split_part(p.repo_key, '/', 2)
     else coalesce((select substr(i.handle, 5) from identities i
                    where i.id = p.owner_id and i.handle like 'qed:%'), '') end";

/// A recursive CTE `name(pid, slug, day, at, depth)`: for each project of `from(pid, slug)`, its
/// days with first verified results, newest first, from the day of the cursor, at most `depth`
/// days. `at` is the newest result of the day. Each step is one probe of
/// `web_theorems_project_listed_new`.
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

/// The groups `groups(pid, slug, day, at, key)` of an account's scope: two passes over its
/// projects. The first finds each project's newest day after the cursor; only the `$4` projects
/// with the newest such days can hold the next `$4` events, and the second pass walks their days.
fn scoped_groups(scope: Scope) -> String {
    let ctes = scope_ctes(scope);
    let heads = walk("heads", "ps", "2");
    let walked = walk("walked", "top", "$4 + 1");
    let key = day_key("v", "w.slug", "w.day");
    let newer = older("w.at", "k.key");
    format!(
        "{ctes}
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
             order by w.at desc, k.key collate \"C\" desc limit $4)"
    )
}

/// The groups `groups(pid, slug, day, at, key)` of New across QED, from one walk over every
/// listed public result, newest first, through `web_theorems_listed_public_new`. Each step skips
/// to the next (time, project) pair, so a run that verified many results at once costs one step.
/// The first pair of a project and day starts its group; the group's time is the newest result of
/// that day, one probe of `web_theorems_project_listed_new`; a pair of a group already seen
/// probes nothing. The walk stops after `$4` groups older than the cursor.
fn all_groups() -> String {
    let lp = listed("t");
    // `fresh` says whether the pair starts a group; only then are its project and time read.
    let head = |fresh: &str| {
        format!(
            "cross join lateral (select date_trunc('day', n.ts, 'UTC') as day,
                                        n.pid::text || ':' || (n.ts at time zone 'UTC')::date::text as gk) g
             cross join lateral (select {fresh} as fresh) f
             cross join lateral (
                 select p.slug, (
                     select t.first_verified_at from theorems t
                     where f.fresh and t.project_id = n.pid and {lp}
                       and t.first_verified_at < g.day + interval '24 hours'
                     order by t.first_verified_at desc nulls last, t.id desc limit 1) as at
                 from (select 1) one
                 left join projects p on f.fresh and p.id = n.pid and p.visibility = 'public') h
             cross join lateral (select {key} as key) k",
            key = day_key("v", "h.slug", "g.day")
        )
    };
    let ok = format!(
        "coalesce(h.slug is not null and h.at is not null and {}, false)",
        older("h.at", "k.key")
    );
    format!(
        "w(ts, pid, seen, found, fresh, valid, slug, day, at, key) as (
             select n.ts, n.pid, array[g.gk], ({ok})::int, true, {ok}, h.slug, g.day, h.at, k.key
             from (
                 select t.first_verified_at as ts, t.project_id as pid from theorems t
                 where {lp} and t.first_verified_at <= $2
                 order by t.first_verified_at desc, t.project_id desc limit 1) n
             {seed_head}
             union all
             select n.ts, n.pid,
                    case when f.fresh then w.seen || g.gk else w.seen end,
                    w.found + (f.fresh and {ok})::int, f.fresh, f.fresh and {ok},
                    h.slug, g.day, h.at, k.key
             from w
             cross join lateral (
                 select t.first_verified_at as ts, t.project_id as pid from theorems t
                 where {lp} and (t.first_verified_at, t.project_id) < (w.ts, w.pid)
                 order by t.first_verified_at desc, t.project_id desc limit 1) n
             {step_head}
             where w.found < $4),
         groups as (
             select pid, slug, day, at, key from w where valid
             order by at desc, key collate \"C\" desc limit $4)",
        seed_head = head("true"),
        step_head = head("not (g.gk = any(w.seen))"),
    )
}

/// Verified events: the groups of the scope, each with its project and its exact count up to
/// [`MAX_COUNT`].
fn verified_sql(scope: Scope) -> String {
    let groups = match scope {
        Scope::All => all_groups(),
        _ => scoped_groups(scope),
    };
    let l = listed("t");
    let cap = MAX_COUNT + 1;
    format!(
        "with recursive {groups}
         select g.pid, g.slug, g.day, (g.day at time zone 'UTC')::date as run_day, g.at,
                {OWNER} as owner, p.address, p.repo_url,
                (select count(*) from (
                     select 1 from theorems t
                     where t.project_id = g.pid and {l} and t.first_verified_at >= g.day
                       and t.first_verified_at < g.day + interval '24 hours'
                     -- The order of web_theorems_project_listed_new, which holds the range.
                     order by t.first_verified_at desc nulls last, t.id desc
                     limit {cap}) c) as count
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
    address: String,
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
                address: g.address,
                repo_url: g.repo_url,
                run_day: g.run_day,
                count: g.count.min(MAX_COUNT),
                more_than: g.count > MAX_COUNT,
                first,
                at: g.at,
            }
        })
        .collect())
}

/// Builds of a project read for Checked again: its newest, created before the cursor.
const BUILDS: i64 = 5;

/// The QED runs of each project of `from(pid, slug)` after the cursor, newest first, at most
/// `per` per project: from its newest [`BUILDS`] builds (`web_builds_project_recent`), each
/// build's newest runs with a verdict (`web_verifications_build_recent`). A run is kept when its
/// project had listed results first verified before it started (one probe of
/// `web_theorems_project_listed_new`).
fn project_runs(from: &str, per: &str) -> String {
    let l = listed("t");
    let newer = older("v.finished_at", "'c:' || v.id::text");
    format!(
        "select s.pid, s.slug, v.id as run_id, v.finished_at as at, v.passed, v.toolchain,
                v.environment_id
         from {from} s
         cross join lateral (
             select v.id, v.finished_at, v.started_at, v.result = 'pass' as passed,
                    b.toolchain, v.environment_id
             from (select b.id, b.toolchain from builds b
                   where b.project_id = s.pid and b.visibility = 'public' and b.created_at <= $2
                   order by b.created_at desc limit {BUILDS}) b
             cross join lateral (
                 select v.id, v.finished_at, v.started_at, v.result, v.environment_id
                 from verifications v
                 where v.build_id = b.id and v.runner = 'qed' and v.visibility = 'public'
                   and v.result in ('pass', 'fail') and v.finished_at <= $2 and {newer}
                 order by v.finished_at desc limit {per}) v
             order by v.finished_at desc, v.id desc limit {per}) v
         -- Newest first, the order of web_theorems_project_listed_new: one probe.
         where (select t.first_verified_at from theorems t
                where t.project_id = s.pid and {l} and t.first_verified_at < v.started_at
                order by t.first_verified_at desc nulls last, t.id desc limit 1) is not null"
    )
}

/// Runs that checked a project in scope again: public QED runs of a build with a verdict, of a
/// project that already had listed results when the run started. Read per project, never over
/// every run of QED, in two passes as Verified reads its days: the first finds each project's
/// newest such run after the cursor; only the `$4` projects with the newest can hold the next
/// `$4` events, and the second pass reads up to `$4` runs of each. Pairs are left out: each is
/// one result, and its runs are on its own page.
fn checked_sql(scope: Scope) -> String {
    let ctes = scope_ctes(scope);
    let heads = project_runs("ps", "1");
    let walked = project_runs("top", "$4");
    format!(
        "with {ctes}
         heads as ({heads}),
         top(pid, slug) as (
             select pid, slug from heads order by at desc, run_id desc limit $4),
         runs as ({walked}
             order by at desc, run_id desc limit $4)
         select r.slug, r.run_id, r.passed, r.at, {OWNER} as owner, p.repo_url,
                coalesce(r.toolchain, (select e.toolchain from environments e
                                       where e.id = r.environment_id)) as toolchain
         from runs r join projects p on p.id = r.pid
         order by r.at desc, r.run_id desc"
    )
}

#[derive(FromRow)]
struct CheckedRow {
    slug: String,
    repo_url: Option<String>,
    run_id: Uuid,
    passed: bool,
    toolchain: Option<String>,
    at: DateTime<Utc>,
    owner: String,
}

async fn checked_again(pool: &PgPool, scope: Scope, p: &Params<'_>) -> sqlx::Result<Vec<Event>> {
    let sql = checked_sql(scope);
    let rows: Vec<CheckedRow> = p.bind(sqlx::query_as(&sql)).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|r| Event::CheckedAgain {
            owner: r.owner,
            project: r.slug,
            repo_url: r.repo_url,
            run_id: r.run_id,
            passed: r.passed,
            toolchain: r.toolchain,
            at: r.at,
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
