//! `/doi/{doi}`: where every QED DOI resolves (ADR 0002, docs/dois.md). It redirects to the record
//! the DOI names. A reserved DOI redirects too, because DataCite may resolve it already.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_doi::{DoiStore, EntryKind, PgDoiStore};

use super::PageError;
use crate::api::ApiError;
use crate::state::Shared;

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
        // While the theorem still states it, the DOI resolves to the theorem's page; after a
        // change, to the newest public run of the theorem's own project that passed a declaration
        // of that name and statement without `sorry` (SEC2-03).
        EntryKind::Theorem => {
            let found: Option<(String, String, Option<String>)> = sqlx::query_as(
                "select p.address, t.name, t.statement_sha256 from theorems t
                 join projects p on p.id = t.project_id
                 where t.id = $1 and t.visibility = 'public'",
            )
            .bind(row.entry.id)
            .fetch_optional(&st.db)
            .await?;
            match found {
                Some((address, name, Some(now))) if now == row.entry.subject => {
                    Some(qed_core::address::theorem_path(&address, &name))
                }
                Some(_) => sqlx::query_scalar::<_, uuid::Uuid>(
                    "select v.id from theorems t
                     join declarations d on d.statement_sha256 = $2
                          and (d.name = t.name or (t.kind = 'pair' and d.uses @> array[t.name]))
                          and not ('sorryAx' = any(d.axioms))
                     join verifications v on v.id = d.verification_id
                     left join candidates c on c.id = v.candidate_id
                     left join builds b on b.id = v.build_id
                     where t.id = $1 and v.result = 'pass' and v.visibility = 'public'
                       and coalesce(c.project_id, b.project_id) = t.project_id
                     order by v.finished_at desc limit 1",
                )
                .bind(row.entry.id)
                .bind(&row.entry.subject)
                .fetch_optional(&st.db)
                .await?
                .map(qed_core::address::run_path),
                None => None,
            }
        }
        // A repository at a commit: the newest run of that build.
        EntryKind::ProjectVersion => sqlx::query_scalar::<_, uuid::Uuid>(
            "select v.id from verifications v
             join builds b on b.id = v.build_id
             join projects p on p.id = b.project_id and p.visibility = 'public'
             where p.id = $1 and b.commit = $2
             order by v.finished_at desc limit 1",
        )
        .bind(row.entry.id)
        .bind(&row.entry.subject)
        .fetch_optional(&st.db)
        .await?
        .map(qed_core::address::run_path),
    };
    Ok(path)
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
                // The heading is also the page's title, which takes no full stop.
                PageError::not_found(message.trim_end_matches('.'), next)
                    .render(&st, &format!("/doi/{doi}"))
            }
        }
        Err(e) => e.render(&st, &format!("/doi/{doi}")),
    }
}
