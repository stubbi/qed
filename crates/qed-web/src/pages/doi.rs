//! `/doi/{doi}`: where every QED DOI resolves (ADR 0002, docs/dois.md). It redirects to the record
//! the DOI names. A reserved DOI redirects too, because DataCite may resolve it already.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_doi::{DoiStore, EntryKind, PgDoiStore};

use super::PageError;
use crate::api::ApiError;
use crate::state::Shared;
use crate::util::{seg, theorem_path};

/// The page a DOI names, if QED still shows it publicly.
pub async fn target(st: &Shared, doi: &str) -> Result<Option<String>, PageError> {
    let store = PgDoiStore::new(st.db.clone());
    let row = match store.by_doi(doi).await {
        Ok(Some(row)) => row,
        Ok(None) => return Ok(None),
        Err(e) => {
            tracing::error!(error = %e, doi, "reading a DOI failed");
            return Err(PageError::Db(sqlx::Error::Protocol(e.to_string())));
        }
    };
    let path = match row.entry.kind {
        // A DOI names a statement (ADR 0002: a changed statement is a new entry with a new DOI).
        // While the theorem still states it, the DOI resolves to the theorem's address. After a
        // rename, to the new name while that name states it. Otherwise to the version address of
        // that statement (docs/web.md, "Renames and earlier statements"), which shows the newest
        // public run of the theorem's own project that listed the name with that statement without
        // `sorry` (SEC2-03), and which `read::versions::record_run` finds for this resolver and for
        // the page alike.
        EntryKind::Theorem => theorem_target(st, row.entry.id, &row.entry.subject).await?,
        EntryKind::ProjectVersion => sqlx::query_scalar::<_, String>(
            "select slug from projects where id = $1 and visibility = 'public'",
        )
        .bind(row.entry.id)
        .fetch_optional(&st.db)
        .await?
        .map(|slug| format!("/p/{}/b/{}", seg(&slug), seg(&row.entry.subject))),
    };
    Ok(path)
}

/// Where a theorem's DOI for `statement` leads, if anywhere public.
async fn theorem_target(
    st: &Shared,
    id: uuid::Uuid,
    statement: &str,
) -> Result<Option<String>, PageError> {
    use qed_core::read::versions;
    let found: Option<(uuid::Uuid, String, String, String, Option<String>, String)> = sqlx::query_as(
        "select t.project_id, p.slug, t.name, t.status, t.statement_sha256, t.kind from theorems t
         join projects p on p.id = t.project_id and p.visibility = 'public'
         where t.id = $1 and t.visibility = 'public'",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?;
    let Some((project_id, project, name, status, now, kind)) = found else {
        return Ok(None);
    };
    if status != "renamed" && now.as_deref() == Some(statement) {
        return Ok(Some(theorem_path(&project, &name)));
    }
    // The statement may continue under another name: the name's own redirect, or a rename of the
    // name while it stated this statement (a later commit may have used the name again).
    let renamed_to = match status.as_str() {
        "renamed" => versions::current_name(&st.db, project_id, &name).await?,
        _ => None,
    };
    let carried = versions::statement_leads(&st.db, project_id, &name, statement)
        .await?
        .and_then(|l| l.end);
    for to in [renamed_to, carried].into_iter().flatten() {
        let states: Option<Option<String>> = sqlx::query_scalar(&format!(
            "select statement_sha256 from theorems where project_id = $1 and name = $2
               and status in {} and visibility = 'public'",
            qed_core::read::LISTED_SQL
        ))
        .bind(project_id)
        .bind(&to)
        .fetch_optional(&st.db)
        .await?;
        if states.flatten().as_deref() == Some(statement) {
            return Ok(Some(theorem_path(&project, &to)));
        }
    }
    let pair = kind == "pair";
    Ok(
        versions::record_run(&st.db, project_id, &name, statement, pair)
            .await?
            .map(|_| super::theorem::version_path(&project, &name, statement)),
    )
}

/// `GET /doi/{doi}`.
pub async fn resolve(
    State(st): State<Shared>,
    Path(doi): Path<String>,
    headers: HeaderMap,
) -> Response {
    let doi = doi.trim().to_ascii_lowercase();
    match target(&st, &doi).await {
        Ok(Some(path)) => {
            let mut r = StatusCode::FOUND.into_response();
            if let Ok(v) = HeaderValue::from_str(&path) {
                r.headers_mut().insert(header::LOCATION, v);
            }
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=300"),
            );
            r
        }
        Ok(None) => {
            let message = format!("QED has no record with the DOI {doi}.");
            let next = "Check the DOI for a typing mistake, or search the registry at /search.";
            let wants_json = headers
                .get(header::ACCEPT)
                .and_then(|a| a.to_str().ok())
                .is_some_and(|a| a.contains("application/json") && !a.contains("text/html"));
            if wants_json {
                ApiError::not_found(message, next).into_response()
            } else {
                PageError::not_found(message, next).render(&st, &format!("/doi/{doi}"))
            }
        }
        Err(e) => e.render(&st, &format!("/doi/{doi}")),
    }
}
