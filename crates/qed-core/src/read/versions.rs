//! Earlier statements of a theorem and the names it had before (docs/web.md, "Renames and earlier
//! statements"). Everything here is read from recorded public runs: a version is a statement that a
//! passing public run of the theorem's own project listed under its name, as the listing rule
//! judged it (verified or conditional), and a rename is a row the worker wrote when it recorded the
//! run that showed it (`db::renames`). A rename stops counting when a later failed run of the same
//! commit in the same environment takes its run back.
//!
//! A version address is `/t/{project}/{name}?statement={statement_sha256}`. The DOI of a statement
//! resolves there once the theorem states something else (ADR 0002), through [`record_run`], which
//! the site's DOI resolver and the version page share.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::theorems::{TheoremDetail, detail_sql};

/// The newest passing public QED run of the theorem's own project that listed a declaration of
/// `name` (or, for a pair, one that proves or refutes it) with `statement`, as the listing rule
/// judged it when the run was recorded (verified or conditional: never `sorry`, never unchecked), and
/// that no failed QED run of the same subject in the same environment recorded after it took back.
/// Its declaration and run, or `None`.
const RECORD_SQL: &str = "
    select d.id as declaration_id, v.id as verification_id, v.finished_at, d.listing as status,
           v.attestation->'claim'->>'polarity' as polarity,
           (select min(v2.finished_at) from declarations d2 join verifications v2 on v2.id = d2.verification_id
            left join candidates c2 on c2.id = v2.candidate_id left join builds b2 on b2.id = v2.build_id
            where d2.statement_sha256 = $3 and $NAME2 and d2.listing in ('verified', 'conditional')
              and v2.result = 'pass' and v2.runner = 'qed'
              and v2.visibility = 'public' and coalesce(c2.project_id, b2.project_id) = $1) as first_at
    from declarations d
    join verifications v on v.id = d.verification_id
    left join candidates c on c.id = v.candidate_id
    left join builds b on b.id = v.build_id
    where d.statement_sha256 = $3 and $NAME
      and d.listing in ('verified', 'conditional')
      and v.result = 'pass' and v.runner = 'qed' and v.visibility = 'public'
      and coalesce(c.project_id, b.project_id) = $1
      and not exists (select 1 from verifications f
                      where f.subject_sha256 = v.subject_sha256 and f.environment_id = v.environment_id
                        and f.result = 'fail' and f.runner = 'qed' and f.created_at > v.created_at)
    order by v.finished_at desc, v.created_at desc limit 1";

/// The record behind a version address.
#[derive(Debug, Clone, FromRow)]
pub struct Record {
    pub declaration_id: Uuid,
    pub verification_id: Uuid,
    pub finished_at: DateTime<Utc>,
    /// The listing rule's judgement: verified or conditional.
    pub status: String,
    /// A pair's polarity in that run, from its sealed claim.
    pub polarity: Option<String>,
    pub first_at: Option<DateTime<Utc>>,
}

/// The run that last listed `name` in a project with `statement` ([`RECORD_SQL`]). `pair` also
/// takes declarations that prove or refute `name`, as a pair's record does.
pub async fn record_run(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    statement: &str,
    pair: bool,
) -> Result<Option<Record>, sqlx::Error> {
    sqlx::query_as(
        &RECORD_SQL
            .replace("$NAME2", &by_name("d2", pair))
            .replace("$NAME", &by_name("d", pair)),
    )
    .bind(project_id)
    .bind(name)
    .bind(statement)
    .fetch_optional(pool)
    .await
}

/// The declarations of `$2` in the table aliased `d`: by name, and for a pair also those that use
/// it. Two texts, so that each query can use its index (`web_declarations_name`, and the GIN index
/// on `uses` for a pair) in a generic plan too.
fn by_name(d: &str, pair: bool) -> String {
    if pair {
        format!("({d}.name = $2 or {d}.uses @> array[$2]::text[]) and {d}.kind = 'theorem'")
    } else {
        format!("{d}.name = $2 and {d}.kind = 'theorem'")
    }
}

/// A theorem as it was when it stated `statement`: the theorem's page data with the declaration and
/// run of [`record_run`], the status the listing rule gave that declaration, its title from that
/// docstring, and its first and last dates from the runs that listed that statement. `None` when the
/// theorem is not public or no run listed that statement.
pub async fn version_detail(
    pool: &PgPool,
    slug: &str,
    statement: &str,
) -> Result<Option<TheoremDetail>, sqlx::Error> {
    let Some(t) = super::theorems::detail(pool, slug).await? else {
        return Ok(None);
    };
    let pair = t.kind_is_pair();
    let Some(r) = record_run(pool, t.project_id, &t.name, statement, pair).await? else {
        return Ok(None);
    };
    let found: Option<TheoremDetail> = sqlx::query_as(&format!(
        "{} where t.slug = $1 and t.visibility = 'public'",
        detail_sql("$2::uuid", "$3::uuid")
    ))
    .bind(slug)
    .bind(r.declaration_id)
    .bind(r.verification_id)
    .fetch_optional(pool)
    .await?;
    Ok(found.map(|mut v| {
        v.status = r.status.clone();
        if pair {
            v.polarity = r.polarity.clone();
        }
        v.title = v
            .docstring
            .as_deref()
            .and_then(|d| d.trim().split("\n\n").next())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from);
        v.first_verified_at = r.first_at;
        v.last_verified_at = Some(r.finished_at);
        v
    }))
}

/// An earlier statement of a theorem.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Version {
    pub statement_sha256: String,
    pub type_text: String,
    /// The listing rule's judgement: verified or conditional.
    pub status: String,
    /// The last run that listed it, and the commit that run checked.
    pub verification_id: Uuid,
    pub finished_at: DateTime<Utc>,
    pub commit: Option<String>,
}

/// The statements a theorem had in passing public runs of its own project, other than `current`,
/// newest first, at most `limit`, each with the listing rule's judgement: each one's version address
/// shows it. The same rules as [`record_run`]; the name index `web_declarations_name` finds the
/// declarations.
pub async fn earlier(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    current: Option<&str>,
    pair: bool,
    limit: i64,
) -> Result<Vec<Version>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select statement_sha256, type_text, status, verification_id, finished_at, commit from (
            select distinct on (d.statement_sha256) d.statement_sha256, d.type_text, d.listing as status,
                   v.id as verification_id, v.finished_at, b.commit
            from declarations d
            join verifications v on v.id = d.verification_id
            left join candidates c on c.id = v.candidate_id
            left join builds b on b.id = v.build_id
            where {} and d.statement_sha256 is distinct from $3 and d.statement_sha256 <> ''
              and d.listing in ('verified', 'conditional')
              and v.result = 'pass' and v.runner = 'qed' and v.visibility = 'public'
              and coalesce(c.project_id, b.project_id) = $1
              and not exists (select 1 from verifications f
                              where f.subject_sha256 = v.subject_sha256 and f.environment_id = v.environment_id
                                and f.result = 'fail' and f.runner = 'qed' and f.created_at > v.created_at)
            order by d.statement_sha256, v.finished_at desc, v.created_at desc
         ) x order by finished_at desc limit $4",
        by_name("d", pair)
    ))
    .bind(project_id)
    .bind(name)
    .bind(current)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// A rename into or out of a theorem, as `theorem_renames` records it, from a public run.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct RenameRow {
    pub id: Uuid,
    pub project_slug: String,
    pub from_name: String,
    pub to_name: String,
    pub type_sha256: String,
    /// The statement the old name had, and the statement the new name has in the run.
    pub from_statement_sha256: Option<String>,
    pub to_statement_sha256: Option<String>,
    /// The commit the old name was last listed at, and the commit of the run that showed the rename.
    pub from_commit: Option<String>,
    pub commit: Option<String>,
    pub verification_id: Uuid,
    /// The log position of that run: the order of the list.
    pub log_seq: i64,
    pub recorded_at: DateTime<Utc>,
    /// The old name's status now: `renamed` while its address redirects, a listed status once a
    /// later commit declares it again or the rename was taken back.
    pub from_status: Option<String>,
    /// The statement the old name has now.
    pub from_current_statement_sha256: Option<String>,
    /// A later failed run of the same commit in the same environment took the run back.
    pub taken_back: bool,
    /// This is the rename the old name's address follows now: the old name is `renamed` and rests
    /// on this rename's run.
    pub standing: bool,
}

/// True when a later failed QED run of the same subject in the same environment took back the run
/// of the rename `r` (with its run `v`).
const TAKEN_BACK_SQL: &str =
    "exists (select 1 from verifications f join log_entries fl on fl.verification_id = f.id
     where f.subject_sha256 = v.subject_sha256 and f.environment_id = v.environment_id
       and f.result = 'fail' and f.runner = 'qed' and fl.seq > r.log_seq)";

fn rename_select() -> String {
    format!(
        "select r.id, p.slug as project_slug, r.from_name, r.to_name, r.type_sha256,
               fd.statement_sha256 as from_statement_sha256, td.statement_sha256 as to_statement_sha256,
               fb.commit as from_commit, b.commit, r.verification_id, r.log_seq, r.recorded_at,
               ft.status as from_status, ft.statement_sha256 as from_current_statement_sha256,
               {TAKEN_BACK_SQL} as taken_back,
               coalesce(ft.status = 'renamed' and ft.latest_verification_id = r.verification_id, false)
                 as standing
        from theorem_renames r
        join projects p on p.id = r.project_id and p.visibility = 'public'
        join verifications v on v.id = r.verification_id and v.visibility = 'public'
        left join builds b on b.id = v.build_id
        join declarations fd on fd.id = r.from_declaration_id
        join verifications fv on fv.id = fd.verification_id and fv.visibility = 'public'
        left join builds fb on fb.id = fv.build_id
        left join declarations td on td.id = r.to_declaration_id
        left join theorems ft on ft.project_id = r.project_id and ft.name = r.from_name and ft.visibility = 'public'"
    )
}

/// Where a renamed theorem's address leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leads {
    /// The name the rename gives: for an address, its standing rename (the theorem is `renamed`
    /// and rests on that rename's run, which is public and not taken back).
    pub first: String,
    /// The commit of the run that recorded that rename.
    pub commit: Option<String>,
    /// The name a later rename with the same type carries it to, as far as renames go: a listed
    /// theorem with that type, reached from `first` through later renames with that type. `None`
    /// when no rename carries the type to a listed theorem (a name on the way states something
    /// else now, or is not listed, and no later rename with the type leaves it): the old address
    /// then shows its own record. Only renames count; a theorem that has the type under another
    /// name without a rename is not followed.
    pub end: Option<String>,
}

/// [`Leads`] of `name`, or `None` when it has no standing rename. At most 16 steps, never in a
/// circle; each step is a rename recorded after the one before it.
pub async fn leads(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
) -> Result<Option<Leads>, sqlx::Error> {
    let standing: Option<(String, String, i64, Option<String>)> = sqlx::query_as(&format!(
        "select r.to_name, r.type_sha256, r.log_seq, b.commit from theorem_renames r
         join verifications v on v.id = r.verification_id and v.visibility = 'public'
         left join builds b on b.id = v.build_id
         join theorems ft on ft.project_id = r.project_id and ft.name = r.from_name
              and ft.visibility = 'public' and ft.status = 'renamed'
              and ft.latest_verification_id = r.verification_id
         where r.project_id = $1 and r.from_name = $2 and not {TAKEN_BACK_SQL}
         order by r.log_seq desc, r.id desc limit 1"
    ))
    .bind(project_id)
    .bind(name)
    .fetch_optional(pool)
    .await?;
    match standing {
        Some((first, ty, seq, commit)) => Ok(Some(
            follow(pool, project_id, name, first, &ty, seq, commit).await?,
        )),
        None => Ok(None),
    }
}

/// Where the statement `statement` that `name` had continues after a rename, whatever `name` is
/// now (a later commit may use the name again): the latest rename of `name` from a public run, not
/// taken back, whose old declaration (in a public run) stated it, followed as [`leads`] follows.
/// `None` when no such rename exists.
pub async fn statement_leads(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    statement: &str,
) -> Result<Option<Leads>, sqlx::Error> {
    let row: Option<(String, String, i64, Option<String>)> = sqlx::query_as(&format!(
        "select r.to_name, r.type_sha256, r.log_seq, b.commit from theorem_renames r
         join verifications v on v.id = r.verification_id and v.visibility = 'public'
         left join builds b on b.id = v.build_id
         join declarations fd on fd.id = r.from_declaration_id
         join verifications fv on fv.id = fd.verification_id and fv.visibility = 'public'
         where r.project_id = $1 and r.from_name = $2 and fd.statement_sha256 = $3
           and not {TAKEN_BACK_SQL}
         order by r.log_seq desc, r.id desc limit 1"
    ))
    .bind(project_id)
    .bind(name)
    .bind(statement)
    .fetch_optional(pool)
    .await?;
    match row {
        Some((first, ty, seq, commit)) => Ok(Some(
            follow(pool, project_id, name, first, &ty, seq, commit).await?,
        )),
        None => Ok(None),
    }
}

/// From the rename of `name` to `first` (type `type_sha256`, log position `seq`), the listed
/// theorem that has the type, through later renames with it.
async fn follow(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    first: String,
    type_sha256: &str,
    mut seq: i64,
    commit: Option<String>,
) -> Result<Leads, sqlx::Error> {
    let here_sql = "select t.status, d.type_sha256 from theorems t
         left join declarations d on d.id = t.latest_declaration_id
         where t.project_id = $1 and t.name = $2 and t.visibility = 'public'";
    let next_sql = format!(
        "select r.to_name, r.log_seq from theorem_renames r
         join verifications v on v.id = r.verification_id and v.visibility = 'public'
         where r.project_id = $1 and r.from_name = $2 and r.type_sha256 = $3 and r.log_seq > $4
           and not {TAKEN_BACK_SQL}
         order by r.log_seq desc, r.id desc limit 1"
    );
    let mut seen = vec![name.to_string(), first.clone()];
    let mut at = first.clone();
    for _ in 0..16 {
        let here: Option<(String, Option<String>)> = sqlx::query_as(here_sql)
            .bind(project_id)
            .bind(&at)
            .fetch_optional(pool)
            .await?;
        if let Some((status, Some(ty))) = &here
            && super::LISTED.contains(&status.as_str())
            && ty == type_sha256
        {
            return Ok(Leads {
                first,
                commit,
                end: Some(at),
            });
        }
        let next: Option<(String, i64)> = sqlx::query_as(&next_sql)
            .bind(project_id)
            .bind(&at)
            .bind(type_sha256)
            .bind(seq)
            .fetch_optional(pool)
            .await?;
        match next {
            Some((to, s)) if !seen.contains(&to) => {
                seen.push(to.clone());
                at = to;
                seq = s;
            }
            _ => break,
        }
    }
    Ok(Leads {
        first,
        commit,
        end: None,
    })
}

/// Where a renamed theorem's address redirects: [`Leads::end`]. `None` when it has no standing
/// rename or its type does not continue.
pub async fn current_name(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
) -> Result<Option<String>, sqlx::Error> {
    Ok(leads(pool, project_id, name).await?.and_then(|l| l.end))
}

/// The names a theorem had before, from renames into it (public, not taken back), each name once
/// with its latest rename, newest first.
pub async fn former_names(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    limit: i64,
) -> Result<Vec<RenameRow>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select * from ({} where r.project_id = $1 and r.to_name = $2 and not {TAKEN_BACK_SQL}
           order by r.from_name, r.log_seq desc, r.id desc) x
         order by x.log_seq desc, x.id desc limit $3",
        rename_select().replacen("select ", "select distinct on (r.from_name) ", 1)
    ))
    .bind(project_id)
    .bind(name)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Where a list of renames continues: after this log position and id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenameKey {
    pub seq: i64,
    pub id: Uuid,
}

impl RenameKey {
    pub fn of(r: &RenameRow) -> RenameKey {
        RenameKey {
            seq: r.log_seq,
            id: r.id,
        }
    }

    /// The key after every rename of the runs logged at or before `seq`: every rename of one run
    /// shares its log position and becomes visible with it.
    pub fn after_log(seq: i64) -> RenameKey {
        RenameKey {
            seq,
            id: Uuid::max(),
        }
    }

    /// `<log position>_<uuid>`.
    pub fn encode(&self) -> String {
        format!("{}_{}", self.seq, self.id)
    }

    pub fn decode(s: &str) -> Option<RenameKey> {
        let (seq, id) = s.split_once('_')?;
        Some(RenameKey {
            seq: seq.parse().ok()?,
            id: id.parse().ok()?,
        })
    }
}

/// Every rename from a public run, in log order, in one project or all, after `after`: what a mirror
/// follows. A recording transaction holds the log's lock until it commits, so rows become visible in
/// this order and a cursor never skips one. Pages by keyset on `theorem_renames_seq`.
pub async fn page(
    pool: &PgPool,
    project: Option<Uuid>,
    after: Option<RenameKey>,
    limit: i64,
) -> Result<Vec<RenameRow>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{} where ($1::uuid is null or r.project_id = $1)
           and ($2::bigint is null or (r.log_seq, r.id) > ($2, $3))
         order by r.log_seq, r.id limit $4",
        rename_select()
    ))
    .bind(project)
    .bind(after.map(|k| k.seq))
    .bind(after.map(|k| k.id))
    .bind(limit)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::RenameKey;

    #[test]
    fn rename_keys_round_trip() {
        let k = RenameKey {
            seq: 1_234,
            id: uuid::Uuid::nil(),
        };
        assert_eq!(RenameKey::decode(&k.encode()), Some(k));
        assert_eq!(RenameKey::decode("x"), None);
    }
}
