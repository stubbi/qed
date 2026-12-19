//! A pair read from a repository names its repository, commit and proof file on every surface,
//! from what the engine records: the attestation's origin and inputs, else the candidate's spec
//! (UX2-4). Needs `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

const REPO: &str = "https://github.com/example/catalogue";
const COMMIT: &str = "c1c9519b0e2a4f3d8b7c6a5e4d3c2b1a09f8e7d6";

async fn record(a: &App, pool: &sqlx::PgPool, project: &str, name: &str) -> (String, Value) {
    let path = theorem_page(pool, &format!("{project}/{name}")).await;
    let page = a.get(&path).await;
    assert_eq!(page.status, StatusCode::OK, "{path}");
    let r = a
        .req(
            "GET",
            &format!("/api/v1/theorems/{project}/{}", qed_web::util::seg(name)),
            &[],
            None,
        )
        .await;
    (page.body, serde_json::from_str(&r.body).expect("json"))
}

#[tokio::test]
async fn a_catalogue_pair_cites_its_commit_and_proof_file() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let pairs: Vec<(String, String, uuid::Uuid, uuid::Uuid)> = sqlx::query_as(
        "select p.slug, t.name, t.latest_verification_id, v.candidate_id from theorems t
         join projects p on p.id = t.project_id join verifications v on v.id = t.latest_verification_id
         where t.kind = 'pair' and t.status = 'verified' and v.candidate_id is not null
         order by t.slug limit 2",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(pairs.len(), 2, "the seed lists pairs");
    // The second pair's run is attested as the engine attests a catalogue pair.
    let (_, _, vid, _) = &pairs[1];
    sqlx::query(
        "update verifications set attestation = jsonb_set(attestation, '{subject}', $2) where id = $1",
    )
    .bind(vid)
    .bind(json!({"kind": "pair", "source": "corpus", "external_id": "zero",
        "origin": {"repo": REPO, "commit": COMMIT},
        "inputs": [
            {"role": "challenge", "module": "CatStatements.S_zero", "path": "statements/zero.lean", "sha256": "0", "bytes": 1},
            {"role": "solution", "module": "Submission", "path": "proofs/zero.lean", "sha256": "0", "bytes": 1}
        ],
        "target": "Cat.S_zero.main", "target_module": "CatStatements.S_zero", "candidates": []}))
    .execute(&pool)
    .await
    .unwrap();
    let a = app_seeded(&pool, |_| {}).await;

    for (k, (project, name, _, candidate)) in pairs.iter().enumerate() {
        let (repo, commit, proof) = if k == 1 {
            (
                REPO.to_string(),
                COMMIT.to_string(),
                "proofs/zero.lean".to_string(),
            )
        } else {
            let spec: Value =
                sqlx::query_scalar("select payload->'spec' from candidates where id = $1")
                    .bind(candidate)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            (
                spec["origin"]["repo"].as_str().unwrap().to_string(),
                spec["origin"]["commit"].as_str().unwrap().to_string(),
                spec["solution"]["path"].as_str().unwrap().to_string(),
            )
        };
        let (page, v) = record(&a, &pool, project, name).await;
        assert!(
            page.contains(&format!(">{}</a></li>", &commit[..7])),
            "{name}: the sidebar names the commit"
        );
        assert!(page.contains(&commit[..8]), "{name}: short commit");
        for placeholder in [
            "&lt;commit&gt;",
            "&lt;repository&gt;",
            "&lt;proof file&gt;",
            "commit }",
            "commit )",
        ] {
            assert!(!page.contains(placeholder), "{name}: {placeholder}");
        }
        let check = page
            .split("id=\"check\">")
            .nth(1)
            .and_then(|s| s.split("</pre>").next())
            .expect("the check commands")
            .replace("&#39;", "")
            .replace("&#x27;", "")
            .replace('\'', "");
        assert!(
            check.contains(&format!("git checkout {commit}")),
            "{name}: checkout: {check}"
        );
        assert!(
            check.contains(&format!("lake env lean {proof}")),
            "{name}: proof file: {check}"
        );
        assert!(page.contains(&repo), "{name}: repository");
        let source = page
            .split("<ul class=\"th-facts\">")
            .nth(1)
            .and_then(|s| s.split("</ul>").next())
            .expect("proof source");
        assert!(
            source.contains(&proof),
            "{name}: proof source names {proof}: {source}"
        );
        assert_eq!(v["commit"], commit.as_str(), "{v}");
        assert_eq!(v["pair_files"]["proof"]["path"], proof.as_str(), "{v}");
        assert!(
            v["repository"]["url"].is_string() || v["pair_files"]["proof"]["url"].is_string(),
            "{v}"
        );
        if k == 1 {
            assert_eq!(
                v["pair_files"]["statement"]["path"], "statements/zero.lean",
                "{v}"
            );
            assert!(
                v["pair_files"]["proof"]["url"]
                    .as_str()
                    .is_some_and(|u| u.contains(COMMIT) && u.ends_with("proofs/zero.lean")),
                "{v}"
            );
        }
    }
    db.drop().await;
}
