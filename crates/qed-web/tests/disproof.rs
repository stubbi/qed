//! A disproof is never shown as a proof of the statement it refutes, on any surface; and kernel
//! counts count only the kernels that decide. Needs `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn a_disproof_says_so_everywhere_and_advisory_kernels_do_not_count() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    // A listed theorem becomes a pair's disproof, recorded as the engine records one, with the
    // kernels of a v4.33.1 run: two counted, four advisory.
    let (slug, project, name): (String, String, String) = sqlx::query_as(
        "select t.slug, p.slug, t.name from theorems t join projects p on p.id = t.project_id
         where t.status = 'verified' and t.visibility = 'public' and t.name ~ '^[A-Za-z0-9_.]+$'
         order by t.first_verified_at desc limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update theorems set kind = 'pair', polarity = 'disproof', first_verified_at = now(), last_verified_at = now()
         where slug = $1",
    )
    .bind(&slug)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update declarations d set name = 'Cat.disproof', type_text = '¬∀ (n : Nat), n = 0', kernels = '{}'::jsonb
         from theorems t where t.slug = $1 and d.id = t.latest_declaration_id",
    )
    .bind(&slug)
    .execute(&pool)
    .await
    .unwrap();
    let kernels = serde_json::json!([
        {"name": "kernel:lean-4.33.1", "verdict": "ok", "counts": true},
        {"name": "kernel:lean4lean-4.33.1", "verdict": "ok", "counts": true},
        {"name": "kernel:lean-default-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:lean-paranoid-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:nanoda-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:con-leche-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:con-ron-4.36", "verdict": "ok", "counts": false}
    ]);
    sqlx::query(
        "update verifications v set kernels = $2 from theorems t where t.slug = $1 and v.id = t.latest_verification_id",
    )
    .bind(&slug)
    .bind(&kernels)
    .execute(&pool)
    .await
    .unwrap();
    let a = app_seeded(&pool, |_| {}).await;
    let label = format!("Disproof of {name}");
    let tpath = format!("/t/{project}/{}", qed_web::util::seg(&name));

    // The page.
    let page = a.get(&tpath).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Disproof verified by QED"), "lead");
    assert!(page.body.contains(&format!("<title>{label} · ")), "title");
    assert!(page.body.contains("theorem Cat.disproof"), "statement");
    assert!(page.body.contains("¬∀ (n : Nat), n = 0"), "statement");
    assert!(
        !page.body.contains("<b>Verified by QED</b>"),
        "never verified under the refuted name"
    );
    assert!(
        page.body
            .contains("2 of 2 counted kernels accepted; 4 advisory kernels also ran"),
        "verdict line counts counted kernels"
    );
    assert!(page.body.contains("class=\"k acc adv\""), "advisory marks");

    // The API and MCP.
    let api = format!("/api/v1/theorems/{project}/{}", qed_web::util::seg(&name));
    let r = a.req("GET", &api, &[], None).await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["polarity"], "disproof", "{v}");
    assert!(
        v["statement"]
            .as_str()
            .is_some_and(|s| s.starts_with("theorem Cat.disproof : ¬")),
        "{v}"
    );
    assert!(v["note"].as_str().is_some_and(|n| n.contains("disproof")));
    assert_eq!(
        (
            &v["kernels_accepted"],
            &v["kernels"],
            &v["kernels_advisory"]
        ),
        (
            &serde_json::json!(2),
            &serde_json::json!(2),
            &serde_json::json!(4)
        ),
        "{v}"
    );
    let counted: Vec<bool> = v["kernel_verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["counts"].as_bool().unwrap())
        .collect();
    assert_eq!(counted.iter().filter(|c| **c).count(), 2, "{v}");
    let runs = v["runs"].as_array().unwrap();
    assert!(!runs.is_empty());
    let run_counted = runs[0]["kernels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|k| k["counts"] == true)
        .count();
    assert_eq!(run_counted, 2, "runs agree with kernel_verdicts");
    let list = a
        .req(
            "GET",
            &format!("/api/v1/theorems?project={project}&limit=100"),
            &[],
            None,
        )
        .await;
    let l: serde_json::Value = serde_json::from_str(&list.body).expect("json");
    let item = l["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == name.as_str())
        .expect("listed");
    assert_eq!(item["polarity"], "disproof");
    assert_eq!(item["kernels"], 2);

    // Badge, feed, markdown, export.
    let badge = a
        .get(&format!(
            "/badge/{project}/{}.svg",
            qed_web::util::seg(&name)
        ))
        .await;
    assert!(badge.body.contains("QED: disproved"), "{}", badge.body);
    let feed = a.get("/feed.xml").await;
    assert!(
        feed.body.contains(&format!("<title>{label} (")),
        "feed title"
    );
    let md = a.get("/index.md").await;
    assert!(md.body.contains(&format!("[{label}]")), "index.md");
    let export = a.get("/data/theorems.jsonl").await;
    let line = export
        .body
        .lines()
        .find(|l| l.contains(&format!("\"slug\":\"{slug}\"")))
        .expect("exported");
    assert!(line.contains("\"polarity\":\"disproof\""), "{line}");
    let mdpage = a.get(&format!("{tpath}.md")).await;
    assert!(
        mdpage.body.starts_with(&format!("# {label}")),
        "{}",
        mdpage.body
    );
    db.drop().await;
}
