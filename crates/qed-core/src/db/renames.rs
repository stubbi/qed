//! Renames, derived from recorded runs (docs/web.md, "Renames and earlier statements").
//!
//! When a passing public run of a newer commit no longer declares a theorem the project lists, and
//! the same type continues under another name in that run, the old name is renamed: one row in
//! `theorem_renames`, and the old theorem's status becomes `renamed`, so its address answers 301 to
//! the new one and it leaves every list. It now rests on the run that showed the rename, so a re-check
//! of the older commit does not list it again; its last declaration stays the one that run had. The
//! runs, their declarations and their verdicts are never touched. A run of a newer commit that
//! declares the old name again lists it again.

use sqlx::{Postgres, Transaction};
use uuid::Uuid;

/// A rename found in a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rename {
    pub from_name: String,
    pub to_name: String,
}

/// A theorem the run moves past without declaring it.
#[derive(sqlx::FromRow)]
struct Gone {
    id: Uuid,
    name: String,
    type_sha256: String,
    replacement: Option<String>,
    declaration_id: Uuid,
}

/// A theorem of the run with a gone theorem's type.
#[derive(sqlx::FromRow)]
struct Successor {
    gone: Uuid,
    name: String,
    declaration_id: Uuid,
    deprecated: bool,
}

/// The name a gone theorem continues under, from the theorems of the run with its type: the one
/// its own `deprecated` attribute names, else the only one that is not deprecated, else the only
/// one. With two or more and nothing to choose between them, none: a redirect would be a guess.
fn choose<'a>(replacement: Option<&str>, found: &[&'a Successor]) -> Option<&'a Successor> {
    if let Some(r) = replacement
        && let Some(s) = found.iter().find(|s| s.name == r)
    {
        return Some(s);
    }
    let current: Vec<&&Successor> = found.iter().filter(|s| !s.deprecated).collect();
    match (current.as_slice(), found) {
        ([one], _) => Some(one),
        ([], [one]) => Some(one),
        _ => None,
    }
}

/// Find and record the renames a passing public run of `commit` shows, after its theorems were
/// listed. Theorems whose latest run is of a newer candidate than `candidate` are left alone, as the
/// listing leaves them (COR2-02), and so is every theorem when the run is of the commit they rest
/// on.
pub(crate) async fn derive(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    verification_id: Uuid,
    candidate_id: Option<Uuid>,
    commit: &str,
) -> anyhow::Result<Vec<Rename>> {
    let gone: Vec<Gone> = sqlx::query_as(
        "select t.id, t.name, d.type_sha256, d.deprecated_replacement as replacement, d.id as declaration_id
         from theorems t
         join declarations d on d.id = t.latest_declaration_id
         join verifications cur on cur.id = t.latest_verification_id
         left join builds cb on cb.id = cur.build_id
         left join candidates cc on cc.id = cur.candidate_id
         left join candidates nc on nc.id = $3
         where t.project_id = $1 and t.kind = 'declaration' and t.visibility = 'public'
           and t.status in ('verified', 'conditional')
           and t.latest_verification_id <> $2
           and cb.commit is distinct from $4
           and not (cc.id is not null and nc.id is not null and cc.id <> nc.id and cc.created_at > nc.created_at)
           and not exists (select 1 from declarations x where x.verification_id = $2 and x.name = t.name)",
    )
    .bind(project_id)
    .bind(verification_id)
    .bind(candidate_id)
    .bind(commit)
    .fetch_all(&mut **tx)
    .await?;
    if gone.is_empty() {
        return Ok(vec![]);
    }
    let ids: Vec<Uuid> = gone.iter().map(|g| g.id).collect();
    let names: Vec<String> = gone.iter().map(|g| g.name.clone()).collect();
    let types: Vec<String> = gone.iter().map(|g| g.type_sha256.clone()).collect();
    let found: Vec<Successor> = sqlx::query_as(
        "select g.id as gone, x.name, x.id as declaration_id, x.deprecated
         from unnest($1::uuid[], $2::text[], $3::text[]) as g(id, name, type_sha256)
         join declarations x on x.verification_id = $4 and x.type_sha256 = g.type_sha256
              and x.kind = 'theorem' and x.name <> g.name
         join theorems tn on tn.project_id = $5 and tn.name = x.name
              and tn.latest_verification_id = $4 and tn.status in ('verified', 'conditional')
         order by g.id, x.name",
    )
    .bind(&ids)
    .bind(&names)
    .bind(&types)
    .bind(verification_id)
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut out = Vec::new();
    for g in &gone {
        let mine: Vec<&Successor> = found.iter().filter(|s| s.gone == g.id).collect();
        let Some(to) = choose(g.replacement.as_deref(), &mine) else {
            continue;
        };
        sqlx::query(
            "insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                          to_declaration_id, verification_id)
             values ($1, $2, $3, $4, $5, $6, $7)
             on conflict (project_id, from_name, verification_id) do nothing",
        )
        .bind(project_id)
        .bind(&g.name)
        .bind(&to.name)
        .bind(&g.type_sha256)
        .bind(g.declaration_id)
        .bind(to.declaration_id)
        .bind(verification_id)
        .execute(&mut **tx)
        .await?;
        // The theorem now rests on this run, as a failed re-check's theorem rests on the failed run:
        // a later re-check of the older commit cannot list the old name again (COR2-02).
        sqlx::query(
            "update theorems set status = 'renamed', latest_verification_id = $2 where id = $1",
        )
        .bind(g.id)
        .bind(verification_id)
        .execute(&mut **tx)
        .await?;
        out.push(Rename {
            from_name: g.name.clone(),
            to_name: to.name.clone(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(name: &str, deprecated: bool) -> Successor {
        Successor {
            gone: Uuid::nil(),
            name: name.into(),
            declaration_id: Uuid::nil(),
            deprecated,
        }
    }

    #[test]
    fn the_successor_is_named_or_the_only_one() {
        let a = s("A.new", false);
        let b = s("A.other", false);
        let alias = s("A.alias", true);
        let pick = |r: Option<&str>, f: &[&Successor]| choose(r, f).map(|x| x.name.clone());
        assert_eq!(
            pick(Some("A.other"), &[&a, &b]).as_deref(),
            Some("A.other"),
            "the attribute names it"
        );
        assert_eq!(pick(None, &[&a]).as_deref(), Some("A.new"));
        assert_eq!(pick(None, &[&a, &b]), None, "two and nothing to choose");
        assert_eq!(
            pick(None, &[&alias, &a]).as_deref(),
            Some("A.new"),
            "a deprecated alias is never the current name"
        );
        assert_eq!(pick(None, &[&alias]).as_deref(), Some("A.alias"));
        assert_eq!(
            pick(Some("A.gone_elsewhere"), &[&a, &b]),
            None,
            "a replacement with another type is no successor"
        );
        assert_eq!(pick(None, &[]), None);
    }
}
