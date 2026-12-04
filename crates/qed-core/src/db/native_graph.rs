//! Relationships between published theorems from the same verification.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::native::ReleasedTheorem;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "NativeProofLink")]
pub struct ProofLink {
    pub name: String,
    pub status: String,
}

#[derive(Debug, Serialize, JsonSchema, sqlx::FromRow)]
#[schemars(rename = "NativeProofGraph")]
pub struct Graph {
    pub account: String,
    pub project: String,
    pub verified_at: DateTime<Utc>,
    pub withdrawn: bool,
    #[sqlx(json)]
    pub theorem: ReleasedTheorem,
    #[sqlx(json)]
    pub uses: Vec<ProofLink>,
    #[sqlx(json)]
    pub used_by: Vec<ProofLink>,
}

/// Each edge comes from the exact run and stays within the published results.
pub async fn get(
    pool: &PgPool,
    release_id: Uuid,
    name: &str,
) -> Result<Option<Graph>, sqlx::Error> {
    sqlx::query_as(
        "with evidence as (
             select r.account, r.project, r.verified_at, r.withdrawn, r.results, l.verification_id
             from native_public_releases r join native_releases l on l.id = r.id
             where r.id = $1
         ), proofs as (
             select d.name, d.uses, published.theorem, published.theorem->>'status' as status
             from evidence e
             cross join lateral jsonb_array_elements(e.results) as published(theorem)
             join declarations d on d.verification_id = e.verification_id
                               and d.name = published.theorem->>'name'
         )
         select e.account, e.project, e.verified_at, e.withdrawn, focus.theorem,
                coalesce((
                    select jsonb_agg(jsonb_build_object('name', p.name, 'status', p.status) order by p.name)
                    from proofs p where p.name <> focus.name and p.name = any(focus.uses)
                ), '[]'::jsonb) as uses,
                coalesce((
                    select jsonb_agg(jsonb_build_object('name', p.name, 'status', p.status) order by p.name)
                    from proofs p where p.name <> focus.name and focus.name = any(p.uses)
                ), '[]'::jsonb) as used_by
         from evidence e cross join proofs focus where focus.name = $2",
    )
    .bind(release_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}
