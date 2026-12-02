//! "Has this statement been proved already?"
//!
//! A statement is found by its hash: `statement_sha256` (the type and the closure of everything it
//! mentions, so equal hashes mean the same proposition about the same definitions) or
//! `type_sha256` (the type alone, names of the constants it mentions included). Both columns are
//! indexed. Only public declarations of passing QED runs are answered.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Proved {
    pub declaration_id: Uuid,
    pub verification_id: Uuid,
    pub name: String,
    pub kind: String,
    pub axioms: Vec<String>,
    pub environment_id: Option<String>,
    pub verified_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy)]
pub enum By {
    Statement,
    Type,
}

pub async fn proved(
    pool: &PgPool,
    by: By,
    sha256: &str,
    limit: i64,
) -> anyhow::Result<Vec<Proved>> {
    let column = match by {
        By::Statement => "d.statement_sha256",
        By::Type => "d.type_sha256",
    };
    let sql = format!(
        "select d.id as did, v.id as vid, d.name, d.kind, d.axioms, v.environment_id, v.finished_at
         from declarations d join verifications v on v.id = d.verification_id
         where {column} = $1 and v.result = 'pass' and v.runner = 'qed' and v.visibility = 'public'
         order by v.finished_at desc limit $2"
    );
    let rows = sqlx::query(&sql)
        .bind(sha256)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|r| {
            Ok(Proved {
                declaration_id: r.try_get("did")?,
                verification_id: r.try_get("vid")?,
                name: r.try_get("name")?,
                kind: r.try_get("kind")?,
                axioms: r.try_get("axioms")?,
                environment_id: r.try_get("environment_id")?,
                verified_at: r.try_get("finished_at")?,
            })
        })
        .collect()
}
