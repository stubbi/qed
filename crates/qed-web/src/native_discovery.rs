//! Public discovery of theorems in exact QED releases.

use axum::{Json, extract::State};
use chrono::{DateTime, Utc};
use qed_core::read::{LISTED, native_search, search::SearchKey};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::{self, ApiError, ApiQuery};
use crate::state::{AppState, Shared};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    /// A Lean name or words from the statement, account or project.
    #[schemars(length(min = 1, max = 300))]
    q: String,
    #[schemars(extend("enum" = ["verified", "conditional"]))]
    status: Option<String>,
    #[schemars(range(min = 1, max = 100))]
    limit: Option<i64>,
    /// The cursor from the previous page, with the same query and status.
    cursor: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct Proof {
    release_id: Uuid,
    account: String,
    project: String,
    name: String,
    statement: String,
    status: String,
    verified_at: DateTime<Utc>,
    url: String,
    api_url: String,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct Page {
    items: Vec<Proof>,
    next_cursor: Option<String>,
    /// More proofs matched than QED ranked. Narrow the query to find other matches.
    capped: bool,
}

pub(crate) async fn get(
    State(state): State<Shared>,
    ApiQuery(query): ApiQuery<Request>,
) -> Result<Json<Page>, ApiError> {
    Ok(Json(find(&state, query).await?))
}

pub(crate) async fn find(state: &AppState, query: Request) -> Result<Page, ApiError> {
    let q = query.q.trim();
    if q.is_empty() || q.chars().count() > 300 {
        return Err(ApiError::bad_request(
            "The query is empty or too long.",
            "Give a Lean name or words in up to 300 characters.",
        ));
    }
    let status = query.status.as_deref();
    if status.is_some_and(|s| !LISTED.contains(&s)) {
        return Err(ApiError::bad_request(
            "The proof status is not listed.",
            "Use verified or conditional.",
        ));
    }
    let after = api::cursor_decode(query.cursor.as_deref(), 'p')?
        .map(|key| SearchKey::decode(&key).ok_or_else(api::bad_cursor))
        .transpose()?;
    let limit = api::limit_of(query.limit, 10)?;
    let page = native_search::search(&state.db, q, status, after, limit).await?;
    Ok(Page {
        items: page
            .proofs
            .into_iter()
            .map(|proof| Proof {
                url: state.cfg.url(&crate::proof_graph::path(
                    &proof.address,
                    proof.release_id,
                    &proof.name,
                )),
                api_url: state.cfg.url(&format!(
                    "/api/v1/native/releases/{}/theorems/{}",
                    proof.release_id,
                    crate::util::seg(&proof.name)
                )),
                release_id: proof.release_id,
                account: proof.account,
                project: proof.project,
                name: proof.name,
                statement: proof.statement,
                status: proof.status,
                verified_at: proof.verified_at,
            })
            .collect(),
        next_cursor: page.next.map(|key| api::cursor_encode('p', &key.encode())),
        capped: page.capped,
    })
}
