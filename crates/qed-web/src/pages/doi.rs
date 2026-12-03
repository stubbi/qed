//! `/doi/{doi}`: where every QED DOI resolves (ADR 0002, docs/dois.md). It redirects to the record
//! the DOI names. A reserved DOI redirects too, because DataCite may resolve it already.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_doi::{DoiStore, EntryKind, PgDoiStore};

use super::PageError;
use crate::api::ApiError;
use crate::state::Shared;
use crate::util::{build_path, seg, slug_path};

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
            let found: Option<(String, Option<String>)> = sqlx::query_as(
                "select slug, statement_sha256 from theorems where id = $1 and visibility = 'public'",
            )
            .bind(row.entry.id)
            .fetch_optional(&st.db)
            .await?;
            match found {
                Some((slug, Some(now))) if now == row.entry.subject => Some(slug_path(&slug)),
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
                .map(|v| format!("/v/{v}")),
                None => None,
            }
        }
        // A project version is a project at a commit. Its target is the build the DOI was
        // reserved for, named with its toolchain, so that a build made later with another
        // toolchain never takes the DOI (ADR 0002: a DOI's target never changes meaning).
        EntryKind::ProjectVersion => {
            match sqlx::query_scalar::<_, String>(
                "select slug from projects where id = $1 and visibility = 'public'",
            )
            .bind(row.entry.id)
            .fetch_optional(&st.db)
            .await?
            {
                Some(slug) => Some(
                    match qed_core::read::registry::doi_build_toolchain(
                        &st.db,
                        row.entry.id,
                        &row.entry.subject,
                    )
                    .await?
                    {
                        Some(t) => build_path(&slug, &row.entry.subject, &t),
                        None => format!("/p/{}/b/{}", seg(&slug), seg(&row.entry.subject)),
                    },
                ),
                None => None,
            }
        }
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
                PageError::not_found(message, next).render(&st, &format!("/doi/{doi}"))
            }
        }
        Err(e) => e.render(&st, &format!("/doi/{doi}")),
    }
}
