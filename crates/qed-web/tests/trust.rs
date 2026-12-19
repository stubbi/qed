//! DOIs and model reviews as the site shows them: `/doi/{doi}` resolves to the record, the record
//! names its DOI, and model reviews sit beside the status without changing it (ADR 0001, 0002).

mod common;

use axum::http::{StatusCode, header};
use common::*;
use serde_json::Value;

const DOI: &str = "10.82995/qed.2612.t3st0";

#[tokio::test]
async fn dois_resolve_and_reviews_stay_opinions() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, slug, hash): (uuid::Uuid, String, String) = sqlx::query_as(
        "update theorems set statement_sha256 = repeat('ab', 32)
         where id = (select id from theorems where status = 'verified' and visibility = 'public'
                     order by slug limit 1)
         returning id, slug, statement_sha256",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a verified theorem");
    sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at,
                           registered_at, updated_at)
         values (gen_random_uuid(), $1, 'theorem', $2, $3, 'registered', now(), now(), now(), now())",
    )
    .bind(DOI)
    .bind(id)
    .bind(&hash)
    .execute(&db.pool)
    .await
    .expect("doi");
    for (provider, faithful) in [("anthropic", "yes"), ("openai", "no")] {
        let request: uuid::Uuid = sqlx::query_scalar(
            "insert into review_requests (id, theorem_id, statement_sha256, provider, model, prompt_version,
                                          state, next_attempt_at, created_at, updated_at)
             values (gen_random_uuid(), $1, $2, $3, $3 || '-model', 'statement-review/1', 'done', now(), now(), now())
             returning id",
        )
        .bind(id)
        .bind(&hash)
        .bind(provider)
        .fetch_one(&db.pool)
        .await
        .expect("request");
        sqlx::query(
            "insert into reviews (id, request_id, theorem_id, statement_sha256, provider, model, model_version,
                                  prompt_version, prompt_sha256, inputs_sha256, outcome, faithful, output,
                                  raw_output, input_tokens, output_tokens, cost_micro_usd, started_at, completed_at)
             values (gen_random_uuid(), $1, $2, $3, $4, $4 || '-model', $4 || '-model-1', 'statement-review/1',
                     repeat('0', 64), repeat('1', 64), 'valid', $5,
                     jsonb_build_object('faithful', $5, 'summary', 'A summary by ' || $4, 'issues', '[]'::jsonb,
                                        'confidence', 'high'),
                     '{}', 10, 10, 1, now(), now())",
        )
        .bind(request)
        .bind(id)
        .bind(&hash)
        .bind(provider)
        .bind(faithful)
        .execute(&db.pool)
        .await
        .expect("review");
    }
    let path = theorem_page(&db.pool, &slug).await;

    let r = a.get(&format!("/doi/{DOI}")).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert_eq!(
        r.headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(path.as_str())
    );
    let r = a.get(&format!("/doi/{}", DOI.to_uppercase())).await;
    assert_eq!(r.status, StatusCode::FOUND, "DOIs are case-insensitive");

    // A DOI of a statement the theorem no longer has resolves to the run that listed that
    // statement, never to the page of a different statement.
    let (other, vid): (uuid::Uuid, uuid::Uuid) = sqlx::query_as(
        "select t.id, t.latest_verification_id from theorems t
         where t.status = 'verified' and t.visibility = 'public' and t.id <> $1
           and t.latest_declaration_id is not null and t.latest_verification_id is not null
         order by t.slug limit 1",
    )
    .bind(id)
    .fetch_one(&db.pool)
    .await
    .expect("another verified theorem");
    let old = "ef".repeat(32);
    sqlx::query(
        "update declarations d set statement_sha256 = $2, name = t.name from theorems t
         where t.id = $1 and d.id = t.latest_declaration_id",
    )
    .bind(other)
    .bind(&old)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("update verifications set result = 'pass', visibility = 'public' where id = $1")
        .bind(vid)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("update theorems set statement_sha256 = repeat('cd', 32) where id = $1")
        .bind(other)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at,
                           registered_at, updated_at)
         values (gen_random_uuid(), '10.82995/qed.2612.old01', 'theorem', $1, $2, 'registered', now(), now(), now(), now())",
    )
    .bind(other)
    .bind(&old)
    .execute(&db.pool)
    .await
    .expect("doi of the old statement");
    let r = a.get("/doi/10.82995/qed.2612.old01").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert_eq!(
        r.headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some(qed_core::address::run_path(vid).as_str())
    );
    // SEC2-03: a newer passing run with a declaration of that name and statement counts only in
    // the theorem's own project, and only without `sorry`.
    for (same_project, axioms) in [(false, vec![]), (true, vec!["sorryAx".to_string()])] {
        let candidate: uuid::Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, project_id, state)
             select p.source_id, 'decoy-' || gen_random_uuid(), 'build', p.id, 'verified'
             from projects p, theorems t
             where t.id = $1 and (p.id = t.project_id) = $2
             limit 1
             returning id",
        )
        .bind(other)
        .bind(same_project)
        .fetch_one(&db.pool)
        .await
        .expect("a decoy candidate");
        let decoy: uuid::Uuid = sqlx::query_scalar(
            "insert into verifications (candidate_id, environment_id, verifier_version, started_at,
                                        finished_at, result, attestation, attestation_sha256, visibility)
             select $2, v.environment_id, 'test', now() + interval '1 day', now() + interval '1 day',
                    'pass', '{}', md5(random()::text), 'public'
             from verifications v where v.id = $1
             returning id",
        )
        .bind(vid)
        .bind(candidate)
        .fetch_one(&db.pool)
        .await
        .expect("a decoy run");
        sqlx::query(
            "insert into declarations (verification_id, name, kind, type_text, type_sha256,
                                       statement_sha256, axioms)
             select $1, t.name, 'theorem', 'decoy', repeat('0', 64), $3, $4 from theorems t where t.id = $2",
        )
        .bind(decoy)
        .bind(other)
        .bind(&old)
        .bind(&axioms)
        .execute(&db.pool)
        .await
        .expect("a decoy declaration");
        let r = a.get("/doi/10.82995/qed.2612.old01").await;
        assert_eq!(
            r.headers
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some(qed_core::address::run_path(vid).as_str()),
            "a decoy in the same project: {same_project}, axioms {axioms:?}"
        );
    }
    let r = a
        .req(
            "GET",
            "/doi/10.82995/qed.2612.zzzzz",
            &[("accept", "application/json")],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("not_found"), "{}", r.body);
    // SEO3-8: the page's title is a name, not a sentence with its full stop.
    let r = a.get("/doi/10.82995/qed.2612.zzzzz").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body.contains(
            "<title>QED has no record with the DOI 10.82995/qed.2612.zzzzz · QED</title>"
        ),
        "{}",
        r.body
    );

    let page = a.get(&theorem_page(&db.pool, &slug).await).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains(&format!("https://doi.org/{DOI}")));
    assert!(page.body.contains("name=\"DC.identifier\""));
    assert!(
        !page.body.contains("citation_"),
        "pages carry no citation_* tags (ADR 0002)"
    );
    assert!(page.body.contains(&format!("doi          = {{{DOI}}}")));
    let reviews = page
        .body
        .split("id=\"h-reviews\"")
        .nth(1)
        .and_then(|s| s.split("</section>").next())
        .expect("a model review section");
    assert!(reviews.contains("The models disagree"));
    assert!(reviews.contains("anthropic anthropic-model (anthropic-model-1)"));
    assert!(reviews.contains("does not appear to match"));
    for word in ["verified", "confirmed", " checked"] {
        assert!(!reviews.contains(word), "the review section says {word}");
    }

    let (project, name) = slug.split_once('/').expect("slug");
    let r = a
        .req(
            "GET",
            &format!("/api/v1/theorems/{project}/{}", qed_web::util::seg(name)),
            &[("accept", "application/json")],
            None,
        )
        .await;
    let v: Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(
        v["status"], "verified",
        "a review does not change the status"
    );
    assert_eq!(v["doi"], DOI);
    assert_eq!(v["model_reviews"]["agree"], false);
    assert_eq!(
        v["model_reviews"]["items"].as_array().map(Vec::len),
        Some(2)
    );
    assert!(
        v["status"].is_string(),
        "reviews are beside the status, not in it"
    );
    db.drop().await;
}

/// SEO3-4: the author's docstring is the author's. The page labels it so; the structured data that
/// search engines read must not give it as QED's own headline.
#[tokio::test]
async fn the_authors_docstring_is_not_in_qeds_structured_data() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let claim = "This solves the Collatz conjecture and proves that every number is interesting.";
    let (project, name): (String, String) = sqlx::query_as(
        "select p.slug, t.name from theorems t join projects p on p.id = t.project_id
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null
         order by t.slug limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update declarations d set docstring = $2 from theorems t
         where t.name = $1 and d.id = t.latest_declaration_id",
    )
    .bind(&name)
    .bind(claim)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update theorems set title = $2 where name = $1")
        .bind(&name)
        .bind(claim)
        .execute(&pool)
        .await
        .unwrap();
    let a = app_seeded(&pool, |_| {}).await;
    let page = a
        .get(&theorem_page(&pool, &format!("{project}/{name}")).await)
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("title=\"From the docstring in the source\"")
            && page
                .body
                .contains("<span class=\"sr-only\">Docstring: </span>"),
        "the page labels it"
    );
    let ld = page
        .body
        .split("<script type=\"application/ld+json\">")
        .nth(1)
        .and_then(|s| s.split("</script>").next())
        .expect("JSON-LD");
    let v: serde_json::Value = serde_json::from_str(ld).expect("JSON-LD parses");
    assert!(!ld.contains("alternativeHeadline"), "{v}");
    assert!(
        !ld.contains("Collatz"),
        "the docstring is in QED's metadata: {v}"
    );
    // SEO3-7: a list row names the text as the docstring it is, as the page does.
    // The start of the name lists it; the whole name would open its page.
    let rows = a
        .get(&format!(
            "/explore?q={}",
            qed_web::util::seg(&name[..name.len() - 2])
        ))
        .await;
    assert!(rows.body.contains(claim), "the search lists it");
    assert!(
        rows.body.contains(
            "title=\"From the docstring in the source\"><span class=\"sr-only\">Docstring: </span>"
        ),
        "the row's label"
    );
    assert!(!rows.body.contains("the author's title"), "the row's label");
    db.drop().await;
}

/// SEO3-8: an axiom a theorem rests on is shown under Axioms with its statement, not again under
/// the definitions it uses.
#[tokio::test]
async fn an_axiom_is_not_listed_as_a_definition() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let (slug, project, name, vid): (String, String, String, uuid::Uuid) = sqlx::query_as(
        "select t.slug, p.slug, t.name, d.verification_id from theorems t
         join projects p on p.id = t.project_id join declarations d on d.id = t.latest_declaration_id
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null
           and t.name ~ '^[A-Za-z0-9_.]+$'
         order by t.slug limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let ax = format!("{name}._native.native_decide.ax_1_1");
    sqlx::query(
        "insert into declarations (verification_id, name, kind, type_text, type_sha256, value_sha256, axioms, uses)
         values ($1, $2, 'axiom', 'Decidable.decide (2 ^ 64 % 7 = 2) = Bool.true', $3, null, '{}', '{}')",
    )
    .bind(vid)
    .bind(&ax)
    .bind("a".repeat(64))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update declarations d set uses = array_append(coalesce(d.uses, '{}'), $2),
                axioms = array_append(coalesce(d.axioms, '{}'), $2)
         from theorems t where t.slug = $1 and d.id = t.latest_declaration_id",
    )
    .bind(&slug)
    .bind(&ax)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update theorems set status = 'conditional' where slug = $1")
        .bind(&slug)
        .execute(&pool)
        .await
        .unwrap();
    let a = app_seeded(&pool, |_| {}).await;
    let page = a
        .get(&theorem_page(&pool, &format!("{project}/{name}")).await)
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains(&format!("axiom {ax}")),
        "the axiom and its statement"
    );
    if let Some(defs) = page.body.split("aria-labelledby=\"h-defs\"").nth(1) {
        let defs = defs.split("</section>").next().unwrap_or_default();
        assert!(!defs.contains(&ax), "listed again as a definition: {defs}");
    }
    let more = page
        .body
        .split("more constants without a QED page")
        .nth(1)
        .unwrap_or_default();
    assert!(
        !more
            .split("</details>")
            .next()
            .unwrap_or_default()
            .contains(&ax),
        "listed again as a constant without a page"
    );
    db.drop().await;
}
