//! The course: its pages, guest progress, checks of proofs, sign-in that keeps progress,
//! certificates and the badge on a profile.

mod common;

use std::sync::Arc;

use axum::http::{StatusCode, header};
use common::{App, Resp, app, app_with, check_head, fresh_db};
use serde_json::{Value, json};
use uuid::Uuid;

const COURSE: &str = "/learn/lean-4-from-scratch";
const FORM: (&str, &str) = ("content-type", "application/x-www-form-urlencoded");
const ORIGIN: (&str, &str) = ("origin", "https://qedsquare.com");
const JSON: (&str, &str) = ("accept", "application/json");

fn cookie(r: &Resp, name: &str) -> Option<String> {
    r.headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))
        .map(|v| v.split(';').next().unwrap_or("").to_string())
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

async fn post(site: &App, path: &str, cookies: &str, pairs: &[(&str, &str)]) -> Resp {
    let mut h = vec![FORM, ORIGIN, JSON];
    if !cookies.is_empty() {
        h.push(("cookie", cookies));
    }
    site.req("POST", path, &h, Some(&form(pairs))).await
}

async fn get_json(site: &App, path: &str, cookies: &str) -> (Resp, Value) {
    let mut h = vec![JSON];
    if !cookies.is_empty() {
        h.push(("cookie", cookies));
    }
    let r = site.req("GET", path, &h, None).await;
    let v = serde_json::from_str(&r.body).unwrap_or(Value::Null);
    (r, v)
}

/// What QED's worker writes when a file passes: a private verification whose attestation counts
/// two kernels of different families, and the theorem with its axioms and exported type.
async fn verify(
    pool: &sqlx::PgPool,
    candidate: Uuid,
    theorem: &str,
    axioms: &[&str],
    ty: &str,
) -> anyhow::Result<()> {
    let step = |idx: u32, name: &str, own: bool| {
        json!({
            "idx": idx, "name": format!("kernel:{name}"), "kind": "kernel", "command": [name],
            "image": "local:abc", "sandbox": "bwrap", "started_at": "2026-12-06T10:00:00Z",
            "finished_at": "2026-12-06T10:00:01Z", "wall_ms": 1000, "cpu_ms": 900,
            "peak_memory_bytes": 1048576, "exit_code": 0, "signal": null, "verdict": "ok",
            "counts": true, "reason": "", "log": null,
            "outputs": {"family": name, "own": own}
        })
    };
    let digest = qed_core::sha256_hex(candidate.as_bytes());
    let attestation = json!({
        "schema": qed_core::attestation::SCHEMA,
        "subject": {"kind": "source", "revision_sha256": digest, "toolchain": common::TOOLCHAIN,
            "input": {"role": "source", "module": "Main", "path": "Main.lean", "sha256": digest, "bytes": 1},
            "lakefile_sha256": "", "manifest_sha256": ""},
        "environment": {"id": "v4.36.0", "toolchain": common::TOOLCHAIN, "lean_githash": "611c117",
            "packages": {}, "images": {}, "tools": [], "verifier": "qed-verify", "verifier_sha256": "00",
            "kernel_profile": "lean-4.36"},
        "steps": [step(0, "lean4", true), step(1, "nanoda", false)],
        "evidence": {"exports": [], "declarations": {"count": 1, "sha256": ""},
            "reference_constants": 0, "reference_sha256": ""},
        "claim": {"result": "pass", "reason": "", "axioms": [], "conditional": false,
            "kernels": {}, "comparisons": []},
        "run": {"runner": "qed", "operated_by": "qed", "run_id": "r", "started_at": "2026-12-06T10:00:00Z",
            "finished_at": "2026-12-06T10:00:02Z", "host": "local", "limits": {}},
        "attestation_sha256": ""
    });
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications
            (candidate_id, verifier_version, started_at, finished_at, result,
             attestation, attestation_sha256, visibility, kind, subject_sha256)
         values ($1, 'test', now(), now(), 'pass', $2, $3, 'private', 'project', $3)
         returning id",
    )
    .bind(candidate)
    .bind(&attestation)
    .bind(&digest)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "insert into declarations
            (verification_id, name, kind, type_text, type_sha256, statement_sha256, axioms)
         values ($1, $2, 'theorem', '', $3, 's:' || $3, $4)",
    )
    .bind(verification)
    .bind(theorem)
    .bind(ty)
    .bind(axioms.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    .execute(pool)
    .await?;
    sqlx::query("update candidates set state = 'verified' where id = $1")
        .bind(candidate)
        .execute(pool)
        .await?;
    Ok(())
}

async fn verified(pool: &sqlx::PgPool, candidate: Uuid) -> anyhow::Result<bool> {
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(candidate)
        .fetch_one(pool)
        .await?;
    Ok(state == "verified")
}

/// The worker verifies a check's file and the task's reference file (the statement with
/// `sorry`). The learner's theorem has exported type `ty`; the reference's is `T`.
async fn pass_as(
    pool: &sqlx::PgPool,
    check: Uuid,
    theorem: &str,
    axioms: &[&str],
    ty: &str,
) -> anyhow::Result<()> {
    let (candidate, reference): (Uuid, Uuid) =
        sqlx::query_as("select candidate_id, reference_id from learner_checks where id = $1")
            .bind(check)
            .fetch_one(pool)
            .await?;
    if reference != candidate && !verified(pool, reference).await? {
        verify(pool, reference, theorem, &["sorryAx"], "T").await?;
    }
    if !verified(pool, candidate).await? {
        verify(pool, candidate, theorem, axioms, ty).await?;
    }
    Ok(())
}

async fn pass(
    pool: &sqlx::PgPool,
    check: Uuid,
    theorem: &str,
    axioms: &[&str],
) -> anyhow::Result<()> {
    pass_as(pool, check, theorem, axioms, "T").await
}

fn id_of(r: &Resp) -> anyhow::Result<Uuid> {
    Ok(serde_json::from_str::<Value>(&r.body)?["id"]
        .as_str()
        .unwrap_or("")
        .parse()?)
}

/// A signed-in session for a new account, as `/auth` gives one.
async fn sign_in(_site: &App, pool: &sqlx::PgPool, name: &str) -> anyhow::Result<String> {
    let id: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2) returning id",
    )
    .bind(format!("qed:{name}"))
    .bind(name)
    .fetch_one(pool)
    .await?;
    let secret = format!("{:0>64}", name.len());
    let session = qed_core::sha256_hex(secret.as_bytes());
    qed_core::db::signin::start_session(pool, id, &qed_core::sha256_hex(b"x"), &session, None)
        .await?;
    Ok(format!("__Host-qed-workspace={secret}"))
}

/// The course page as a first visit sees it (docs/superpowers/specs/2026-12-18-course-page-design.md):
/// one primary button to `first`, nothing above the title, no questions or certificate section,
/// and exactly one Up next row, on `first`, whose button says `go`.
fn course_page_for_a_guest(body: &str, first: &str, go: &str) {
    assert_eq!(
        body.matches("xp-btn solid").count(),
        1,
        "one primary button"
    );
    assert!(body.contains(&format!(">Start episode {first}</a>")));
    let hero = body.split("<h1").next().unwrap_or("");
    let main = hero.split("<main").nth(1).unwrap_or("");
    assert!(!main.contains("lr-label"), "nothing above the title");
    for gone in [
        "<details",
        "lr-faq",
        "Questions</h2>",
        "The certificate</h2>",
        "How it works",
        "lr-pills",
        "Sign in</a> to keep",
        "lr-sq",
    ] {
        assert!(
            !body
                .replace(
                    "lr-sq done\" aria-hidden=\"true\"></span><span>Your progress",
                    ""
                )
                .contains(gone),
            "{gone} is not on the course page"
        );
    }
    assert_eq!(body.matches("lr-row next").count(), 1, "one Up next row");
    let row = body
        .split("lr-row next")
        .nth(1)
        .and_then(|r| r.split("</a>").next())
        .unwrap_or("");
    assert!(row.contains(&format!("data-ep=\"{first}\"")), "{row}");
    assert!(
        row.contains("<span class=\"lr-up\">Up next</span>"),
        "{row}"
    );
    assert!(row.contains(&format!(">{go}</span>")), "{row}");
    assert!(body.contains("Sample certificate: Your name"));
    assert!(body.contains("data-sample>Sample</span>"));
    assert!(body.contains("/certificates/L4-7Q2M"));
}

#[tokio::test]
async fn the_course_and_its_episodes_are_public_pages() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course pages");
        return Ok(());
    };
    let site = app(&db.pool).await;

    let learn = site.get("/learn").await;
    assert!(learn.status.is_redirection());
    assert_eq!(learn.headers[header::LOCATION], COURSE);

    let course = site.get(COURSE).await;
    check_head(COURSE, &course, true);
    assert!(course.body.contains("\"@type\":\"Course\""));
    course_page_for_a_guest(&course.body, "0.1", "Start");
    // Every number comes from the course file: its episodes and the tasks of the certificate.
    let c = qed_web::course::Course::builtin();
    let tasks = c.parts()[0].tasks.len();
    assert!(course.body.contains(&format!(
        "A free video course in {} episodes<",
        c.episodes.len()
    )));
    assert!(course.body.contains(&format!(">{tasks} tasks solved<")));
    // The description promises video only once the course file has one.
    let video = c.episodes.iter().any(|e| e.released());
    let neutral = format!(
        "content=\"A free Lean 4 course in {} episodes with tasks QED checks.",
        c.episodes.len()
    );
    assert_eq!(course.body.contains(&neutral), !video);
    assert_eq!(course.body.contains("content=\"A free video course"), video);
    // Status words: nothing out is a row without a link; tasks without a video say so.
    assert!(course.body.contains(
        "<span class=\"lr-row off\"><span class=\"lr-code\">0.0</span><span class=\"lr-t\">Why learn Lean now</span><span class=\"lr-st\">Not out yet</span></span>"
    ));
    assert!(course.body.contains("data-ep=\"0.2\""));
    assert!(
        course
            .body
            .split("data-ep=\"0.2\"")
            .nth(1)
            .is_some_and(|r| r
                .split("</a>")
                .next()
                .is_some_and(|r| r.contains("<span class=\"lr-st\">Video soon</span>")))
    );
    assert!(!course.body.contains("style="));
    assert!(
        course.headers[header::CACHE_CONTROL]
            .to_str()?
            .starts_with("public")
    );

    // The footer links the course; the header does not.
    let home = site.get("/about").await;
    let footer = home.body.split("<footer").nth(1).unwrap_or("");
    let header_nav = home.body.split("<footer").next().unwrap_or("");
    assert!(footer.contains("href=\"/learn\""));
    assert!(!header_nav.contains("href=\"/learn"));

    // The short address a video shows.
    let short = site.get("/learn/1.1").await;
    assert_eq!(short.headers[header::LOCATION], format!("{COURSE}/1.1"));

    // An episode without its video yet is a page to work on, not one to index.
    let ep = site.get(&format!("{COURSE}/1.1")).await;
    assert_eq!(ep.status, StatusCode::OK);
    assert!(ep.body.contains("theorem ex1 : 2 * 3 + 1 = 7 := by"));
    assert!(
        ep.body
            .contains("The video for episode 1.1 is not out yet.")
    );
    assert!(ep.headers["x-robots-tag"].to_str()?.contains("noindex"));
    assert!(!ep.body.contains("style="));
    let csp = ep.headers["content-security-policy"].to_str()?;
    assert!(csp.contains("frame-src https://www.youtube-nocookie.com"));
    let about_csp = home.headers["content-security-policy"].to_str()?;
    assert!(!about_csp.contains("frame-src"));

    // Each task has its own page, numbered from 1; any other number names the count.
    let n = qed_web::course::Course::builtin()
        .episode("1.1")
        .map(|e| e.tasks.len())
        .unwrap_or(0);
    assert!(n > 0);
    for i in 1..=n {
        let task = site.get(&format!("{COURSE}/1.1/{i}")).await;
        assert_eq!(task.status, StatusCode::OK, "task {i}");
        assert!(task.body.contains(&format!("Task {i} of {n}")));
        assert!(
            task.body.contains(&format!(
                "<link rel=\"canonical\" href=\"https://qedsquare.com{COURSE}/1.1/{i}\">"
            )),
            "canonical of task {i}"
        );
        assert!(
            task.body.contains("live.lean-lang.org/#code="),
            "the playground link"
        );
        // Like its episode, a task without a video is not indexed.
        assert!(task.headers["x-robots-tag"].to_str()?.contains("noindex"));
    }
    for bad in [
        "0".to_string(),
        (n + 1).to_string(),
        "01".into(),
        "x".into(),
    ] {
        let r = site.get(&format!("{COURSE}/1.1/{bad}")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{bad}");
        assert!(
            r.body.contains(&format!("Episode 1.1 has {n} tasks")),
            "{bad}"
        );
        assert!(r.body.contains(&format!("href=\"{COURSE}/1.1\"")), "{bad}");
    }
    let file = site.get(&format!("{COURSE}/1.1/assignment.lean")).await;
    assert!(file.body.contains("theorem ex5"));
    assert!(
        file.headers[header::CONTENT_DISPOSITION]
            .to_str()?
            .contains(".lean")
    );

    let missing = site.get(&format!("{COURSE}/9.9")).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let og = site.get("/og/learn/1.1.png").await;
    assert_eq!(og.headers[header::CONTENT_TYPE], "image/png");

    let sitemap = site.get("/sitemaps/pages.xml").await;
    assert!(
        sitemap
            .body
            .contains("https://qedsquare.com/learn/lean-4-from-scratch</loc>")
    );
    assert!(!sitemap.body.contains("/learn/lean-4-from-scratch/1.1"));

    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_guest_checks_proofs_and_keeps_them_after_signing_in() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = app(&db.pool).await;

    let (_, nothing) = get_json(&site, &format!("{COURSE}/progress"), "").await;
    assert_eq!(nothing["signed_in"], false);
    assert_eq!(nothing["solved"], json!([]));

    // A form from another site is refused, and no cookie is set.
    let foreign = site
        .req(
            "POST",
            &format!("{COURSE}/checks"),
            &[FORM, ("origin", "https://example.test"), JSON],
            Some(&form(&[("task", "1.1.1"), ("proof", "  rfl")])),
        )
        .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    assert!(cookie(&foreign, "__Host-qed-learner").is_none());

    // The first check makes this browser a guest.
    let proof = "  induction n with\n  | zero => rfl\n  | succ k ih => rw [← Nat.add_assoc, ih]";
    let sent = post(
        &site,
        &format!("{COURSE}/checks"),
        "",
        &[("task", "1.1.1"), ("proof", proof)],
    )
    .await;
    assert_eq!(sent.status, StatusCode::ACCEPTED, "{}", sent.body);
    let guest = cookie(&sent, "__Host-qed-learner").expect("a guest cookie");
    let set = sent.headers[header::SET_COOKIE].to_str()?;
    assert!(set.contains("HttpOnly") && set.contains("Secure") && set.contains("SameSite=Lax"));
    let id = id_of(&sent)?;

    // The file QED checks has the course's statement with the proof under it.
    let source: String = sqlx::query_scalar(
        "select d.payload #>> '{spec,revision,source,lean}' from learner_checks c
         join candidates d on d.id = c.candidate_id where c.id = $1",
    )
    .bind(id)
    .fetch_one(&db.pool)
    .await?;
    assert!(
        source.contains("theorem ex1 : 2 * 3 + 1 = 7 := by\n  induction n with"),
        "{source}"
    );

    let (r, queued) = get_json(&site, &format!("{COURSE}/checks/{id}"), &guest).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(queued["state"], "queued", "{queued}");
    // A learner waits at the screen: the check goes before batch work, with nothing ahead.
    assert_eq!(queued["ahead"], 0, "{queued}");
    assert_eq!(
        queued["ahead_text"],
        "No check is ahead of yours. Checks run before QED's other work."
    );
    let priority: i32 = sqlx::query_scalar(
        "select j.priority from learner_checks c
         join jobs j on j.idempotency_key = 'verify:' || c.candidate_id || ':native'
         where c.id = $1",
    )
    .bind(id)
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(priority, qed_core::db::jobs::INTERACTIVE_PRIORITY);
    assert_eq!(r.headers[header::CACHE_CONTROL], "private, no-store");
    let (stranger, _) = get_json(&site, &format!("{COURSE}/checks/{id}"), "").await;
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    pass(&db.pool, id, "ex1", &[]).await?;
    let (_, done) = get_json(&site, &format!("{COURSE}/checks/{id}"), &guest).await;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["outcome"], "solved", "{done}");

    // A sweep verifies the draft again in a new environment; the draft keeps its verdict. Sending
    // the same file again waits for nothing, so the sweep's job stays batch work.
    let solved: Uuid = sqlx::query_scalar("select candidate_id from learner_checks where id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await?;
    let resweep = format!("verify:{solved}:sweep-env:generation-1");
    sqlx::query(
        "insert into jobs (kind, payload, priority, idempotency_key, cost_class)
         values ('verify', $1, 200, $2, 'S')",
    )
    .bind(json!({"candidate": solved, "input_generation": 1, "environment": "next"}))
    .bind(&resweep)
    .execute(&db.pool)
    .await?;
    let resent = post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.1.1"), ("proof", proof)],
    )
    .await;
    assert_eq!(resent.status, StatusCode::ACCEPTED, "{}", resent.body);
    let priority: i32 = sqlx::query_scalar("select priority from jobs where idempotency_key = $1")
        .bind(&resweep)
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(priority, 200, "a draft with its verdict is not raised");
    let (_, repeat) = get_json(
        &site,
        &format!("{COURSE}/checks/{}", id_of(&resent)?),
        &guest,
    )
    .await;
    assert_eq!(repeat["state"], "done", "{repeat}");

    // A proof that leans on sorry does not count.
    let sorry = post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.1.2"), ("proof", "  sorry")],
    )
    .await;
    let sorry_id = id_of(&sorry)?;
    pass(&db.pool, sorry_id, "ex2", &["sorryAx"]).await?;
    let (_, s) = get_json(&site, &format!("{COURSE}/checks/{sorry_id}"), &guest).await;
    assert_eq!(s["outcome"], "sorry", "{s}");

    // A file that declares the theorem with another statement does not count, even when it
    // builds and passes every kernel.
    let escape = "  exact sorry\ntheorem other : True := trivial";
    let changed = post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.1.3"), ("proof", escape)],
    )
    .await;
    let changed_id = id_of(&changed)?;
    let (_, waiting) = get_json(&site, &format!("{COURSE}/checks/{changed_id}"), &guest).await;
    assert_ne!(
        waiting["state"], "done",
        "the check waits for the task's reference"
    );
    pass_as(&db.pool, changed_id, "ex3", &[], "U").await?;
    let (_, c) = get_json(&site, &format!("{COURSE}/checks/{changed_id}"), &guest).await;
    assert_eq!(c["outcome"], "changed", "{c}");

    // A draft whose every attempt faulted is queued again when someone sends it.
    let again = post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.1.3"), ("proof", "  omega")],
    )
    .await;
    let candidate: Uuid =
        sqlx::query_scalar("select candidate_id from learner_checks where id = $1")
            .bind(id_of(&again)?)
            .fetch_one(&db.pool)
            .await?;
    sqlx::query("update candidates set state = 'fault' where id = $1")
        .bind(candidate)
        .execute(&db.pool)
        .await?;
    // A job ends `failed` after an error on its last attempt. This one was queued as batch work,
    // as course checks were before they became interactive.
    sqlx::query(
        "update jobs set state = 'failed', attempts = 5, priority = 300 where idempotency_key = $1",
    )
    .bind(format!("verify:{candidate}:native"))
    .execute(&db.pool)
    .await?;
    post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.1.3"), ("proof", "  omega")],
    )
    .await;
    let (state, job): (String, String) = sqlx::query_as(
        "select c.state, j.state from candidates c, jobs j
         where c.id = $1 and j.idempotency_key = 'verify:' || $1 || ':native'",
    )
    .bind(candidate)
    .fetch_one(&db.pool)
    .await?;
    assert_eq!((state.as_str(), job.as_str()), ("queued", "queued"));
    let priority: i32 = sqlx::query_scalar("select priority from jobs where idempotency_key = $1")
        .bind(format!("verify:{candidate}:native"))
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(
        priority,
        qed_core::db::jobs::INTERACTIVE_PRIORITY,
        "a draft queued again is interactive"
    );

    // It faults again, after a run. The fault sweep (`retry_faults`) queues it under its own key
    // as batch work, and the draft is `queued`. The page says so, with no steps of the earlier
    // run.
    sqlx::query(
        "insert into runs (id, candidate_id, kind, state, visibility, result, finished_at)
         values (gen_random_uuid(), $1, 'project', 'finished', 'private', 'fault', now())",
    )
    .bind(candidate)
    .execute(&db.pool)
    .await?;
    sqlx::query("update jobs set state = 'done', finished_at = now() where idempotency_key = $1")
        .bind(format!("verify:{candidate}:native"))
        .execute(&db.pool)
        .await?;
    sqlx::query(
        "insert into jobs (kind, payload, priority, idempotency_key, max_attempts, cost_class)
         values ('verify', $1, 150, $2, 1, 'S')",
    )
    .bind(json!({"candidate": candidate, "input_generation": 0}))
    .bind(format!("verify:{candidate}:sweep-test:0"))
    .execute(&db.pool)
    .await?;
    sqlx::query("update candidates set state = 'queued' where id = $1")
        .bind(candidate)
        .execute(&db.pool)
        .await?;
    let swept = id_of(&again)?;
    let (_, batch) = get_json(&site, &format!("{COURSE}/checks/{swept}"), &guest).await;
    assert_eq!(batch["state"], "queued", "{batch}");
    assert_eq!(batch["steps"], json!([]), "{batch}");
    assert!(
        batch["ahead"].is_null(),
        "batch work counts nothing: {batch}"
    );
    // The learner sends it again: the sweep's job is interactive now, behind other checks only.
    post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.1.3"), ("proof", "  omega")],
    )
    .await;
    let (priority, course): (i32, bool) = sqlx::query_as(
        "select priority, payload @> '{\"course\": true}' from jobs where idempotency_key = $1",
    )
    .bind(format!("verify:{candidate}:sweep-test:0"))
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(
        (priority, course),
        (qed_core::db::jobs::INTERACTIVE_PRIORITY, true),
        "the sweep's job runs as a course check, which asks for the graph"
    );
    // The drafts of this test's earlier checks are still queued, all before it.
    let earlier: i64 = sqlx::query_scalar(
        "select count(*) from jobs where kind = 'verify' and state = 'queued' and priority < 0
           and idempotency_key <> $1",
    )
    .bind(format!("verify:{candidate}:sweep-test:0"))
    .fetch_one(&db.pool)
    .await?;
    let (_, raised) = get_json(&site, &format!("{COURSE}/checks/{swept}"), &guest).await;
    assert_eq!(raised["state"], "queued", "{raised}");
    assert_eq!(raised["ahead"], earlier, "{raised}");
    assert!(raised["waiting"].is_null(), "{raised}");
    // While that job waits out a backoff, the page says so rather than that nothing is ahead.
    sqlx::query(
        "update jobs set run_after = now() + interval '1 minute', attempts = 1
         where idempotency_key = $1",
    )
    .bind(format!("verify:{candidate}:sweep-test:0"))
    .execute(&db.pool)
    .await?;
    let (_, backoff) = get_json(&site, &format!("{COURSE}/checks/{swept}"), &guest).await;
    assert_eq!(backoff["waiting"], "retry", "{backoff}");
    assert_eq!(
        backoff["ahead_text"],
        "QED's sandbox failed on the last attempt. QED tries again after a short wait."
    );
    sqlx::query("update jobs set state = 'done', finished_at = now() where idempotency_key = $1")
        .bind(format!("verify:{candidate}:sweep-test:0"))
        .execute(&db.pool)
        .await?;

    // One address makes at most 20 guests an hour, whatever cookie it sends.
    let mut limited = false;
    for i in 0..25 {
        let made_up = format!("__Host-qed-learner={:064x}", i);
        let r = post(
            &site,
            &format!("{COURSE}/watched"),
            &made_up,
            &[("episode", "1.1")],
        )
        .await;
        limited |= r.status == StatusCode::TOO_MANY_REQUESTS;
    }
    assert!(limited, "made-up guest cookies are limited too");

    // Without the script, errors are pages.
    let page = site
        .req(
            "POST",
            &format!("{COURSE}/checks"),
            &[FORM, ("origin", "https://example.test")],
            Some("task=1.1.1&proof=rfl"),
        )
        .await;
    assert_eq!(page.status, StatusCode::FORBIDDEN);
    assert!(
        page.headers[header::CONTENT_TYPE]
            .to_str()?
            .starts_with("text/html")
    );

    let watched = post(
        &site,
        &format!("{COURSE}/watched"),
        &guest,
        &[("episode", "1.1")],
    )
    .await;
    assert_eq!(watched.status, StatusCode::OK);
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &guest).await;
    assert_eq!(p["solved"], json!(["1.1.1"]));
    assert_eq!(p["watched"], json!(["1.1"]));

    // Signing in moves the browser's progress to the account and drops the guest cookie.
    let session = sign_in(&site, &db.pool, "noor").await?;
    let both = format!("{session}; {guest}");
    let (r, mine) = get_json(&site, &format!("{COURSE}/progress"), &both).await;
    assert_eq!(mine["signed_in"], true);
    assert_eq!(mine["solved"], json!(["1.1.1"]));
    assert_eq!(mine["merged"]["solved"], 1);
    let cleared = cookie(&r, "__Host-qed-learner").expect("the guest cookie is cleared");
    assert_eq!(cleared, "__Host-qed-learner=");
    let (_, again) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(again["solved"], json!(["1.1.1"]));
    assert!(again["merged"].is_null());

    // Sign-in from a course page returns to it.
    let auth = site.get("/auth?next=/learn/lean-4-from-scratch/1.1").await;
    let next = cookie(&auth, "__Host-qed-next").expect("a next cookie");
    assert_eq!(next, "__Host-qed-next=/learn/lean-4-from-scratch/1.1");
    let evil = site.get("/auth?next=//example.test/x").await;
    assert!(cookie(&evil, "__Host-qed-next").is_none());
    let signed = site
        .req(
            "GET",
            "/auth?next=/learn/lean-4-from-scratch/1.1",
            &[("cookie", &session)],
            None,
        )
        .await;
    assert_eq!(
        signed.headers[header::LOCATION],
        "/learn/lean-4-from-scratch/1.1"
    );

    db.drop().await;
    Ok(())
}

const SMALL: &str = r#"{
  "slug": "lean-4-from-scratch", "title": "Lean 4 from Scratch", "season": "Season 1",
  "toolchain": "leanprover/lean4:v4.36.0", "summary": "A short test course.",
  "certificate": {"open": true},
  "modules": [{"id": "0", "name": "Getting started", "kind": "core", "quiz": [
    {"prompt": "What does rfl prove?", "code": "", "options": ["Equalities that hold by definition", "Anything"], "answer": 0, "explanation": "rfl closes a goal a = a up to definitions."}
  ]}],
  "episodes": [{"code": "0.1", "module": "0", "title": "First steps", "outcome": "Write a first proof",
    "assignment": "", "stars": 1, "minutes": 6, "youtube": "dQw4w9WgXcQ", "published": "2026-12-06",
    "chapters": [["0:00", "Start"], ["1:30", "The proof"]],
    "tasks": [{"stars": 1, "title": "Two and two",
      "given": "theorem two_add_two : 2 + 2 = 4 := by", "starter": "  sorry",
      "expect": ["two_add_two"], "hints": ["Try rfl."]}]}]
}"#;

#[tokio::test]
async fn a_finished_course_gives_a_certificate_and_a_badge() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for certificates");
        return Ok(());
    };
    let site = app_with(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(SMALL).expect("the test course"));
    })
    .await;
    let session = sign_in(&site, &db.pool, "noor").await?;

    // The course page: a released video is Up next with its length; the certificate counts the
    // course file's one task.
    let page = site.get(COURSE).await;
    course_page_for_a_guest(&page.body, "0.1", "Play, 6 min");
    assert!(page.body.contains("<span class=\"lr-st v\">6 min</span>"));
    assert!(page.body.contains("A free video course in 1 episode<"));
    // This course's one episode has its video, so the description may say so.
    assert!(
        page.body
            .contains("content=\"A free video course on Lean 4 with exercises QED checks.")
    );
    assert!(page.body.contains(">1 task solved<"));
    // The holder is fetched only for the course page's hero.
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(p["name"], Value::Null);
    let (_, p) = get_json(&site, &format!("{COURSE}/progress?hero=1"), &session).await;
    assert_eq!(
        p["name"], "noor",
        "a learner without a display name has their handle"
    );
    assert_eq!(p["certificate"], Value::Null);
    assert_eq!(p["modules"], json!([{"id": "0", "done": false}]));

    // A released episode is indexable and plays from YouTube's privacy-enhanced domain.
    let ep = site.get(&format!("{COURSE}/0.1")).await;
    check_head(&format!("{COURSE}/0.1"), &ep, true);
    assert!(ep.body.contains("data-yt=\"dQw4w9WgXcQ\""));
    assert!(ep.body.contains("\"@type\":\"VideoObject\""));
    assert!(ep.body.contains("Quiz for module 0"));

    let claim = site
        .req(
            "GET",
            &format!("{COURSE}/certificate"),
            &[("cookie", &session)],
            None,
        )
        .await;
    assert!(claim.body.contains("0 of 1"), "{}", claim.body);
    // A task left to solve links its own page.
    assert!(
        claim
            .body
            .contains(&format!("<a href=\"{COURSE}/0.1/1\">Task 0.1.1</a>")),
        "{}",
        claim.body
    );
    let early = post(
        &site,
        &format!("{COURSE}/certificate"),
        &session,
        &[
            ("part", "course"),
            ("holder", "Noor Haddad"),
            ("ai_use", "none"),
        ],
    )
    .await;
    assert_eq!(early.status, StatusCode::UNPROCESSABLE_ENTITY);

    let sent = post(
        &site,
        &format!("{COURSE}/checks"),
        &session,
        &[("task", "0.1.1"), ("proof", "  rfl")],
    )
    .await;
    pass(&db.pool, id_of(&sent)?, "two_add_two", &[]).await?;

    // The quiz still stands between the tasks and the certificate.
    let wrong = post(
        &site,
        &format!("{COURSE}/quiz"),
        &session,
        &[("module", "0"), ("answers", "1")],
    )
    .await;
    let wrong: Value = serde_json::from_str(&wrong.body)?;
    assert_eq!(wrong["passed"], false);
    assert!(
        wrong["results"][0].get("answer").is_none(),
        "a wrong try does not give the answer away"
    );
    assert_eq!(wrong["results"][0]["explanation"], "");
    let form = site
        .req(
            "POST",
            &format!("{COURSE}/quiz"),
            &[FORM, ORIGIN, ("cookie", &session)],
            Some("module=0&q1=1"),
        )
        .await;
    assert_eq!(form.status, StatusCode::OK);
    assert!(form.body.contains("Not passed yet"));
    let not_yet = post(
        &site,
        &format!("{COURSE}/certificate"),
        &session,
        &[
            ("part", "course"),
            ("holder", "Noor Haddad"),
            ("ai_use", "none"),
        ],
    )
    .await;
    assert_eq!(not_yet.status, StatusCode::UNPROCESSABLE_ENTITY);
    let right = post(
        &site,
        &format!("{COURSE}/quiz"),
        &session,
        &[("module", "0"), ("answers", "0")],
    )
    .await;
    assert_eq!(serde_json::from_str::<Value>(&right.body)?["passed"], true);
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(p["modules"], json!([{"id": "0", "done": true}]));
    assert_eq!(p["parts"][0]["solved"], 1);
    // Before the claim, the form says what the public certificate shows beyond the tasks.
    let form = site
        .req(
            "GET",
            &format!("{COURSE}/certificate"),
            &[("cookie", &session)],
            None,
        )
        .await;
    assert!(
        form.body.contains(
            "Anyone with the link to the certificate sees your final project's statements in \
             Lean, when you worked, how many checks you ran and how many Lean tasks passed on \
             the first check."
        ),
        "{}",
        form.body
    );

    let no_statement = post(
        &site,
        &format!("{COURSE}/certificate"),
        &session,
        &[("part", "course"), ("holder", "Noor Haddad")],
    )
    .await;
    assert_eq!(no_statement.status, StatusCode::UNPROCESSABLE_ENTITY);
    let issued = post(
        &site,
        &format!("{COURSE}/certificate"),
        &session,
        &[
            ("part", "course"),
            ("holder", "  Noor   Haddad "),
            ("ai_use", "none"),
            ("shown", "1"),
        ],
    )
    .await;
    assert!(issued.status.is_redirection(), "{}", issued.body);
    let at = issued.headers[header::LOCATION].to_str()?.to_string();
    assert!(
        at.starts_with("/certificates/") && at.len() == "/certificates/".len() + 9,
        "{at}"
    );
    let twice = post(
        &site,
        &format!("{COURSE}/certificate"),
        &session,
        &[
            ("part", "course"),
            ("holder", "Someone Else"),
            ("ai_use", "some"),
        ],
    )
    .await;
    assert_eq!(twice.headers[header::LOCATION].to_str()?, at);
    // The course page's certificate is now theirs: their name and its ID. The sample's ID
    // names no certificate.
    let (_, p) = get_json(&site, &format!("{COURSE}/progress?hero=1"), &session).await;
    assert!(
        qed_core::db::learn::certificate(&db.pool, qed_web::pages::learn::SAMPLE_ID)
            .await?
            .is_none()
    );
    assert_eq!(p["name"], "Noor Haddad");
    assert_eq!(p["certificate"], at.trim_start_matches("/certificates/"));

    // Anyone can open it; it is not indexed.
    let page = site.get(&at).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Noor Haddad"));
    assert!(page.body.contains("I wrote these proofs without AI tools."));
    assert!(
        page.body
            .contains("https://www.linkedin.com/profile/add?startTask=CERTIFICATION_NAME")
    );
    assert!(page.body.contains("EducationalOccupationalCredential"));
    assert!(!page.body.contains("Only you see this"));
    assert!(page.headers["x-robots-tag"].to_str()?.contains("noindex"));
    let lower = site.get(&at.to_lowercase().replace('-', "")).await;
    assert_eq!(lower.headers[header::LOCATION].to_str()?, at);
    let png = site.get(&format!("{at}.png")).await;
    assert_eq!(png.headers[header::CONTENT_TYPE], "image/png");

    // The holder sees the controls, and the badge is on their profile.
    let own = site.req("GET", &at, &[("cookie", &session)], None).await;
    assert!(own.body.contains("Only you see this"));
    assert_eq!(own.headers[header::CACHE_CONTROL], "private, no-store");
    let profile = site.get("/noor?tab=certificates").await;
    assert!(profile.body.contains("pf-badges"), "{}", profile.body);
    assert!(
        site.get("/noor")
            .await
            .body
            .contains("href=\"/noor?tab=certificates\"")
    );
    assert!(profile.body.contains(&format!("href=\"{at}\"")));

    let hide = site
        .req(
            "POST",
            &at,
            &[FORM, ORIGIN, ("cookie", &session)],
            Some("shown=0"),
        )
        .await;
    assert!(hide.status.is_redirection());
    assert!(
        !site
            .get("/noor?tab=certificates")
            .await
            .body
            .contains("pf-badges")
    );
    let stranger = site
        .req("POST", &at, &[FORM, ORIGIN], Some("shown=1"))
        .await;
    assert!(stranger.status.is_redirection());
    assert!(
        stranger.headers[header::LOCATION]
            .to_str()?
            .starts_with("/auth?next=")
    );

    // A task whose statement changed is solved again.
    let edited = SMALL.replace("2 + 2 = 4 := by", "2 + 2 = 4 ∧ True := by");
    let site2 = common::app_seeded(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(&edited).expect("the edited course"));
    })
    .await;
    let (_, p) = get_json(&site2, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(p["solved"], json!([]), "{p}");
    db.drop().await;
    Ok(())
}

/// A course whose tasks state requirements (`qed_core::learn_rules`).
const RULES: &str = r##"{
  "slug": "lean-4-from-scratch", "title": "Lean 4 from Scratch", "season": "Season 1",
  "toolchain": "leanprover/lean4:v4.36.0", "summary": "A short test course.",
  "certificate": {"open": false},
  "modules": [{"id": "0", "name": "Getting started", "kind": "core"}],
  "episodes": [{"code": "0.1", "module": "0", "title": "Rules", "outcome": "Meet each rule",
    "assignment": "", "stars": 1,
    "tasks": [
      {"stars": 1, "title": "Plan", "hints": ["h"],
       "starter": "theorem step : True := sorry\ntheorem main : True := sorry",
       "require": {"sorry": true, "min_theorems": 1}},
      {"stars": 2, "title": "Project", "hints": ["h"], "starter": "-",
       "require": {"plan_of": "0.1.1"}},
      {"stars": 1, "title": "Error", "hints": ["h"],
       "starter": "def a := 1\ndef b := 2\n#check foo\n#check bar",
       "require": {"error": "unknown identifier 'foo'", "max_declarations": 1}},
      {"stars": 1, "title": "Double", "hints": ["h"], "given": "def double (n : Nat) : Nat :=",
       "starter": "  sorry", "after": "theorem double_two : double 2 = 4 := by\n  rfl",
       "expect": ["double_two"], "require": {"forbid": ["Nat.add"], "varies": ["double"]}}
    ]}]
}"##;

/// A declaration as the worker records it: name, kind, exported type, axioms, uses, line.
type D<'a> = (&'a str, &'a str, &'a str, &'a [&'a str], &'a [&'a str], i32);

/// What the worker writes when a draft's verification ends: `pass` with two counting kernels
/// and the declarations, or `fail` with the build step's log.
async fn record(
    pool: &sqlx::PgPool,
    candidate: Uuid,
    result: &str,
    declarations: &[D<'_>],
    build_log: &str,
) -> anyhow::Result<()> {
    let step = |idx: u32, name: &str, kind: &str, verdict: &str, own: bool| {
        json!({
            "idx": idx, "name": name, "kind": kind, "command": [name],
            "image": "local:abc", "sandbox": "bwrap", "started_at": "2026-12-06T10:00:00Z",
            "finished_at": "2026-12-06T10:00:01Z", "wall_ms": 1000, "cpu_ms": 900,
            "peak_memory_bytes": 1048576, "exit_code": 0, "signal": null, "verdict": verdict,
            "counts": true, "reason": "", "log": null,
            "outputs": {"family": name, "own": own}
        })
    };
    let steps = if result == "pass" {
        json!([
            step(0, "kernel:lean4", "kernel", "ok", true),
            step(1, "kernel:nanoda", "kernel", "ok", false)
        ])
    } else {
        let mut build = step(0, "build:project", "build", "rejected", false);
        build["log"] = json!(build_log);
        json!([build])
    };
    let digest = qed_core::sha256_hex(candidate.as_bytes());
    let attestation = json!({
        "schema": qed_core::attestation::SCHEMA,
        "subject": {"kind": "source", "revision_sha256": digest, "toolchain": common::TOOLCHAIN,
            "input": {"role": "source", "module": "Main", "path": "Main.lean", "sha256": digest, "bytes": 1},
            "lakefile_sha256": "", "manifest_sha256": ""},
        "environment": {"id": "v4.36.0", "toolchain": common::TOOLCHAIN, "lean_githash": "611c117",
            "packages": {}, "images": {}, "tools": [], "verifier": "qed-verify", "verifier_sha256": "00",
            "kernel_profile": "lean-4.36"},
        "steps": steps,
        "evidence": {"exports": [], "declarations": {"count": declarations.len(), "sha256": ""},
            "reference_constants": 0, "reference_sha256": ""},
        "claim": {"result": result, "reason": "", "axioms": [], "conditional": false,
            "kernels": {}, "comparisons": []},
        "run": {"runner": "qed", "operated_by": "qed", "run_id": "r", "started_at": "2026-12-06T10:00:00Z",
            "finished_at": "2026-12-06T10:00:02Z", "host": "local", "limits": {}},
        "attestation_sha256": ""
    });
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications
            (candidate_id, verifier_version, started_at, finished_at, result,
             attestation, attestation_sha256, visibility, kind, subject_sha256)
         values ($1, 'test', now(), now(), $2, $3, $4, 'private', 'project', $4)
         returning id",
    )
    .bind(candidate)
    .bind(result)
    .bind(&attestation)
    .bind(&digest)
    .fetch_one(pool)
    .await?;
    // As for a course draft: closure hashes, and the graph of the file's constants.
    let mut graph = serde_json::Map::new();
    for (name, kind, ty, axioms, uses, line) in declarations {
        let strings = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        graph.insert(name.to_string(), json!(strings(uses)));
        sqlx::query(
            "insert into declarations
                (verification_id, name, kind, type_text, type_sha256, statement_sha256, axioms,
                 uses, line, closure_sha256)
             values ($1, $2, $3, '', $4, 's:' || $4, $5, $6, $7,
                     encode(sha256(convert_to('c:' || $4, 'UTF8')), 'hex'))",
        )
        .bind(verification)
        .bind(name)
        .bind(kind)
        .bind(ty)
        .bind(strings(axioms))
        .bind(strings(uses))
        .bind(line)
        .execute(pool)
        .await?;
    }
    if result == "pass" {
        sqlx::query("insert into module_graphs (verification_id, graph) values ($1, $2)")
            .bind(verification)
            .bind(json!({"refs": graph, "cut": false}))
            .execute(pool)
            .await?;
    }
    sqlx::query("update candidates set state = $2 where id = $1")
        .bind(candidate)
        .bind(if result == "pass" {
            "verified"
        } else {
            "failed"
        })
        .execute(pool)
        .await?;
    Ok(())
}

/// A check's drafts and the first line of the learner's region.
async fn drafts(pool: &sqlx::PgPool, check: Uuid) -> anyhow::Result<(Uuid, Option<Uuid>, i32)> {
    Ok(sqlx::query_as(
        "select candidate_id, reference_id, proof_line from learner_checks where id = $1",
    )
    .bind(check)
    .fetch_one(pool)
    .await?)
}

async fn rules_site(pool: &sqlx::PgPool) -> App {
    app_with(pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(RULES).expect("the rules course"));
    })
    .await
}

/// Send a region for a task and return the check's ID and the cookie it runs under.
async fn send(
    site: &App,
    cookies: &str,
    task: &str,
    region: &str,
) -> anyhow::Result<(Uuid, String)> {
    let r = post(
        site,
        &format!("{COURSE}/checks"),
        cookies,
        &[("task", task), ("proof", region)],
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let cookie = cookie(&r, "__Host-qed-learner").unwrap_or_else(|| cookies.to_string());
    Ok((id_of(&r)?, cookie))
}

async fn outcome(site: &App, cookies: &str, check: Uuid) -> Value {
    get_json(site, &format!("{COURSE}/checks/{check}"), cookies)
        .await
        .1
}

#[tokio::test]
async fn a_check_waits_for_its_reference() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = rules_site(&db.pool).await;
    let (id, guest) = send(&site, "", "0.1.4", "  2 * n").await?;
    let (candidate, reference, line) = drafts(&db.pool, id).await?;
    let reference = reference.expect("a task with expected names has a reference");
    record(
        &db.pool,
        candidate,
        "pass",
        &[
            ("double", "def", "F", &[], &["Nat.mul"], line - 1),
            (
                "double_two",
                "theorem",
                "T",
                &["propext"],
                &["double"],
                line + 2,
            ),
        ],
        "",
    )
    .await?;
    let waiting = outcome(&site, &guest, id).await;
    assert_ne!(waiting["state"], "done", "{waiting}");
    record(
        &db.pool,
        reference,
        "pass",
        &[
            ("double", "def", "F", &["sorryAx"], &["sorryAx"], line - 1),
            (
                "double_two",
                "theorem",
                "T",
                &["sorryAx"],
                &["double"],
                line + 2,
            ),
        ],
        "",
    )
    .await?;
    let done = outcome(&site, &guest, id).await;
    assert_eq!(done["outcome"], "solved", "{done}");
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &guest).await;
    assert_eq!(p["solved"], json!(["0.1.4"]));

    // The forbidden constant reached through the learner's own definition.
    let (id, _) = send(&site, &guest, "0.1.4", "  n + n").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "pass",
        &[
            (
                "double",
                "def",
                "F",
                &[],
                &["Nat.add", "HAdd.hAdd"],
                line - 1,
            ),
            (
                "double_two",
                "theorem",
                "T",
                &["propext"],
                &["double"],
                line + 2,
            ),
        ],
        "",
    )
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "forbidden", "{o}");
    let detail = o["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("Nat.add") && detail.contains("double"),
        "{detail}"
    );

    // Through a helper QED does not list (`instance (priority := low) Foo.mk`), which only
    // the module graph follows.
    let (id, _) = send(&site, &guest, "0.1.4", "  (Foo.mk).default n").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "pass",
        &[
            ("double", "def", "F", &[], &["Foo.mk"], line - 1),
            (
                "double_two",
                "theorem",
                "T",
                &["propext"],
                &["double"],
                line + 2,
            ),
        ],
        "",
    )
    .await?;
    sqlx::query(
        "update module_graphs set graph = jsonb_set(graph, '{refs,Foo.mk}', '[\"Nat.add\"]')
         where verification_id = (select id from verifications where candidate_id = $1)",
    )
    .bind(candidate)
    .execute(&db.pool)
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "forbidden", "{o}");
    assert_eq!(
        o["detail"],
        "double uses Nat.add through Foo.mk. The task asks you to do without Nat.add."
    );

    // Without the graph, QED cannot follow the file and fails closed.
    let (id, _) = send(&site, &guest, "0.1.4", "  n * 2").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    let course: Option<bool> = sqlx::query_scalar(
        "select (payload->>'course')::boolean from jobs where payload->>'candidate' = $1::text",
    )
    .bind(candidate)
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(
        course,
        Some(true),
        "a course draft's job asks for the graph"
    );
    record(
        &db.pool,
        candidate,
        "pass",
        &[
            ("double", "def", "F", &[], &["Nat.mul"], line - 1),
            (
                "double_two",
                "theorem",
                "T",
                &["propext"],
                &["double"],
                line + 2,
            ),
        ],
        "",
    )
    .await?;
    sqlx::query(
        "delete from module_graphs
         where verification_id = (select id from verifications where candidate_id = $1)",
    )
    .bind(candidate)
    .execute(&db.pool)
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "fault", "{o}");

    // A failed build reports Lean's first error by the line of the learner's code.
    let (id, _) = send(&site, &guest, "0.1.4", "  n +").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    let log = format!(
        "✖ [2/3] Building Main\nerror: ./././Main.lean:{line}:5: unexpected token\nerror: Lean exited with code 1"
    );
    record(&db.pool, candidate, "fail", &[], &log).await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "failed", "{o}");
    assert_eq!(o["detail"], "Line 1 of your code: unexpected token");

    // An environment sweep verifies the failed draft again: its job at 200, and the draft
    // `queued`, as `sweep::enqueue_verify` leaves them. The draft has its verdict, so the same file
    // sent again gets it at once, and the sweep's job stays batch work. It asks for the graph.
    sqlx::query("update jobs set state = 'done', finished_at = now() where idempotency_key = $1")
        .bind(format!("verify:{candidate}:native"))
        .execute(&db.pool)
        .await?;
    let sweep = format!("verify:{candidate}:sweep-env:generation-0");
    sqlx::query(
        "insert into jobs (kind, payload, priority, idempotency_key, cost_class)
         values ('verify', $1, 200, $2, 'S')",
    )
    .bind(json!({"candidate": candidate, "input_generation": 0, "environment": "next"}))
    .bind(&sweep)
    .execute(&db.pool)
    .await?;
    sqlx::query("update candidates set state = 'queued' where id = $1")
        .bind(candidate)
        .execute(&db.pool)
        .await?;
    let (again, _) = send(&site, &guest, "0.1.4", "  n +").await?;
    assert_eq!(
        drafts(&db.pool, again).await?.0,
        candidate,
        "the same draft"
    );
    let (priority, course): (i32, bool) = sqlx::query_as(
        "select priority, payload @> '{\"course\": true}' from jobs where idempotency_key = $1",
    )
    .bind(&sweep)
    .fetch_one(&db.pool)
    .await?;
    assert_eq!((priority, course), (200, true));
    let o = outcome(&site, &guest, again).await;
    assert_eq!(o["outcome"], "failed", "the verdict it has: {o}");
    db.drop().await;
    Ok(())
}

/// One learner sends four checks, then another learner one. The first learner's share goes
/// first, then the second learner's check, then the first learner's other two.
#[tokio::test]
async fn one_learners_checks_do_not_hold_back_anothers() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = rules_site(&db.pool).await;
    let project = "theorem step : True := trivial\ntheorem main : True := step";
    let mut guest = String::new();
    let mut busy = Vec::new();
    for n in 0..4 {
        let (id, cookie) = send(&site, &guest, "0.1.2", &format!("{project}\n-- {n}")).await?;
        guest = cookie;
        busy.push(id);
    }
    let (other, newcomer) = send(&site, "", "0.1.2", &format!("{project}\n-- other")).await?;
    let priority = |check: Uuid| {
        let pool = db.pool.clone();
        async move {
            let (candidate, _, _) = drafts(&pool, check).await.unwrap();
            sqlx::query_scalar::<_, i32>(
                "select priority from jobs where idempotency_key = 'verify:' || $1 || ':native'",
            )
            .bind(candidate.to_string())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let (i, o) = (
        qed_core::db::jobs::INTERACTIVE_PRIORITY,
        qed_core::db::jobs::OVERFLOW_PRIORITY,
    );
    let mut priorities = Vec::new();
    for &id in &busy {
        priorities.push(priority(id).await);
    }
    assert_eq!(priorities, [i, i, o, o]);
    assert_eq!(priority(other).await, i);
    let (_, c) = get_json(&site, &format!("{COURSE}/checks/{other}"), &newcomer).await;
    assert_eq!(
        c["ahead"], 2,
        "only the first learner's share is ahead: {c}"
    );
    let (_, c) = get_json(&site, &format!("{COURSE}/checks/{}", busy[3]), &guest).await;
    assert_eq!(
        c["ahead"], 4,
        "past the share, after the other learner: {c}"
    );
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_plan_check_compares_with_the_learners_own_plan() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = rules_site(&db.pool).await;
    let project = "theorem step : True := trivial\ntheorem main : True := step";

    // No plan yet.
    let (id, guest) = send(&site, "", "0.1.2", project).await?;
    let (candidate, reference, line) = drafts(&db.pool, id).await?;
    assert!(
        reference.is_none(),
        "a task without expected names has no reference"
    );
    let solved_project: &[D<'_>] = &[
        ("step", "theorem", "A", &[], &[], line),
        ("main", "theorem", "M", &[], &["step"], line + 1),
    ];
    record(&db.pool, candidate, "pass", solved_project, "").await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "plan_changed", "{o}");
    assert!(o["detail"].as_str().unwrap_or("").contains("0.1.1"), "{o}");

    // The plan, with sorry allowed.
    let (id, _) = send(
        &site,
        &guest,
        "0.1.1",
        "theorem step : True := sorry\ntheorem main : True := sorry",
    )
    .await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "pass",
        &[
            ("step", "theorem", "A", &["sorryAx"], &["sorryAx"], line),
            ("main", "theorem", "M", &["sorryAx"], &["sorryAx"], line + 1),
        ],
        "",
    )
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "solved", "{o}");

    // The project keeps every theorem of that plan with its statement. (The first file stays
    // settled; the same text again would share its verification.)
    let finished = "theorem step : True := trivial\n\ntheorem main : True := step";
    let (id, _) = send(&site, &guest, "0.1.2", finished).await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "pass",
        &[
            ("step", "theorem", "A", &[], &[], line),
            ("main", "theorem", "M", &[], &["step"], line + 2),
        ],
        "",
    )
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "solved", "{o}");
    let (id, _) = send(&site, &guest, "0.1.2", "theorem main : 1 = 1 := rfl").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "pass",
        &[("main", "theorem", "M2", &[], &[], line)],
        "",
    )
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "plan_changed", "{o}");

    // Someone else's plan is not this learner's: the same file, verified once, is judged
    // against each learner's own plan.
    let (id, other) = send(&site, "", "0.1.2", finished).await?;
    let o = outcome(&site, &other, id).await;
    assert_eq!(o["outcome"], "plan_changed", "{o}");
    db.drop().await;
    Ok(())
}

/// A final project of three episodes, as the course has it: a plan, a project built on it, and
/// the submission that counts.
const PROJECT: &str = r##"{
  "slug": "lean-4-from-scratch", "title": "Lean 4 from Scratch", "season": "Season 1",
  "toolchain": "leanprover/lean4:v4.36.0", "summary": "A short test course.",
  "certificate": {"open": false},
  "modules": [{"id": "C", "name": "Final project", "kind": "project"}],
  "episodes": [
    {"code": "C.1", "module": "C", "title": "Plan", "outcome": "Plan", "assignment": "",
     "stars": 1, "tasks": [{"stars": 1, "title": "Write your plan", "hints": ["h"],
       "starter": "-", "require": {"sorry": true, "min_theorems": 1}}]},
    {"code": "C.2", "module": "C", "title": "Build", "outcome": "Build", "assignment": "",
     "stars": 1, "tasks": [{"stars": 2, "title": "Build your project", "hints": ["h"],
       "starter": "-", "require": {"sorry": true, "plan_of": "C.1.1"}}]},
    {"code": "C.3", "module": "C", "title": "Submit", "outcome": "Submit", "assignment": "",
     "stars": 1, "tasks": [{"stars": 2, "title": "Submit your project", "hints": ["h"],
       "starter": "-", "require": {"plan_of": "C.1.1"}}]}]
}"##;

/// Send a region and settle its check on the given declarations, each `(name, type, line in the
/// region)`. A file sent before shares its verification, which is recorded once.
async fn check_with(
    site: &App,
    pool: &sqlx::PgPool,
    cookies: &str,
    task: &str,
    region: &str,
    theorems: &[(&str, &str, i32)],
) -> anyhow::Result<(Value, String)> {
    let (id, cookie) = send(site, cookies, task, region).await?;
    let (candidate, _, line) = drafts(pool, id).await?;
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(candidate)
        .fetch_one(pool)
        .await?;
    if state != "verified" {
        let axioms: &[&str] = if region.contains("sorry") {
            &["sorryAx"]
        } else {
            &[]
        };
        let decls: Vec<D<'_>> = theorems
            .iter()
            .map(|&(n, ty, at)| (n, "theorem", ty, axioms, axioms, line + at))
            .collect();
        record(pool, candidate, "pass", &decls, "").await?;
    }
    Ok((outcome(site, &cookie, id).await, cookie))
}

#[tokio::test]
async fn a_final_project_counts_for_one_learner_only() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = project_site(&db.pool).await;
    let pool = &db.pool;
    let plan = "theorem step : True := sorry\ntheorem main : True := sorry";
    let both = [("step", "A", 0), ("main", "M", 1)];
    let project = "theorem step : True := trivial\ntheorem main : True := step";

    // The first learner plans and submits.
    let (o, first) = check_with(&site, pool, "", "C.1.1", plan, &both).await?;
    assert_eq!(o["outcome"], "solved", "{o}");
    let (o, _) = check_with(&site, pool, &first, "C.3.1", project, &both).await?;
    assert_eq!(o["outcome"], "solved", "{o}");
    let when: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("select project_submitted_at from learner_solved where task = 'C.3.1'")
            .fetch_one(pool)
            .await?;

    // A second learner with the same statements: the project builds, and the submission does
    // not count. The page does not say who the first learner is.
    let (o, second) = check_with(&site, pool, "", "C.1.1", plan, &both).await?;
    assert_eq!(o["outcome"], "solved", "{o}");
    let (o, _) = check_with(&site, pool, &second, "C.2.1", project, &both).await?;
    assert_eq!(
        o["outcome"], "solved",
        "only the final submission compares projects: {o}"
    );
    let (o, _) = check_with(&site, pool, &second, "C.3.1", project, &both).await?;
    assert_eq!(o["outcome"], "same_project", "{o}");
    assert_eq!(
        o["detail"],
        format!(
            "This project's statements match a final project that another learner submitted on \
             {}. Final projects must be your own. Change or extend the statements and check again.",
            when.format("%-d %B %Y")
        )
    );
    let solved: i64 =
        sqlx::query_scalar("select count(*) from learner_solved where task = 'C.3.1'")
            .fetch_one(pool)
            .await?;
    assert_eq!(solved, 1, "a copied project is not recorded as solved");

    // As the message says, one more statement makes it another project. The plan stays.
    let (o, _) = check_with(
        &site,
        pool,
        &second,
        "C.3.1",
        "theorem step : True := trivial\ntheorem main : True := step\ntheorem more : 2 = 2 := rfl",
        &[("step", "A", 0), ("main", "M", 1), ("more", "B", 2)],
    )
    .await?;
    assert_eq!(o["outcome"], "solved", "{o}");

    // The first learner may submit their own project again.
    let again = "theorem step : True := trivial\n\ntheorem main : True := step";
    let (o, _) = check_with(
        &site,
        pool,
        &first,
        "C.3.1",
        again,
        &[("step", "A", 0), ("main", "M", 2)],
    )
    .await?;
    assert_eq!(o["outcome"], "solved", "{o}");

    // Other statements are another project.
    let own = [("own", "O", 0)];
    let (o, third) = check_with(
        &site,
        pool,
        "",
        "C.1.1",
        "theorem own : 1 = 1 := sorry",
        &own,
    )
    .await?;
    assert_eq!(o["outcome"], "solved", "{o}");
    let (o, _) = check_with(
        &site,
        pool,
        &third,
        "C.3.1",
        "theorem own : 1 = 1 := rfl",
        &own,
    )
    .await?;
    assert_eq!(o["outcome"], "solved", "{o}");

    // The same statements in another order are the same project.
    let swapped = [("main", "M", 0), ("step", "A", 1)];
    let (o, fourth) = check_with(
        &site,
        pool,
        "",
        "C.1.1",
        "theorem main : True := sorry\ntheorem step : True := sorry",
        &swapped,
    )
    .await?;
    assert_eq!(o["outcome"], "solved", "{o}");
    let (o, _) = check_with(
        &site,
        pool,
        &fourth,
        "C.3.1",
        "theorem main : True := trivial\ntheorem step : True := main",
        &swapped,
    )
    .await?;
    assert_eq!(o["outcome"], "same_project", "{o}");
    db.drop().await;
    Ok(())
}

async fn project_site(pool: &sqlx::PgPool) -> App {
    app_with(pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(PROJECT).expect("the project course"));
    })
    .await
}

#[tokio::test]
async fn the_earlier_submission_of_a_project_counts() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = project_site(&db.pool).await;
    let pool = &db.pool;
    let plan = "theorem step : True := sorry\ntheorem main : True := sorry";
    let both = [("step", "A", 0), ("main", "M", 1)];
    let project = "theorem step : True := trivial\ntheorem main : True := step";
    let (_, first) = check_with(&site, pool, "", "C.1.1", plan, &both).await?;
    let (_, second) = check_with(&site, pool, "", "C.1.1", plan, &both).await?;

    // The first learner sends the project and does not look; the second sends it later and
    // looks at once. Both files share one verification.
    let (sent_first, _) = send(&site, &first, "C.3.1", project).await?;
    let (sent_second, _) = send(&site, &second, "C.3.1", project).await?;
    let (candidate, _, line) = drafts(pool, sent_first).await?;
    record(
        pool,
        candidate,
        "pass",
        &[
            ("step", "theorem", "A", &[], &[], line),
            ("main", "theorem", "M", &[], &["step"], line + 1),
        ],
        "",
    )
    .await?;
    let o = outcome(&site, &second, sent_second).await;
    assert_eq!(
        o["outcome"], "solved",
        "nobody sent it earlier and solved: {o}"
    );
    // The first learner sent it earlier, so the later check settling first does not lock them
    // out. Both stand.
    let o = outcome(&site, &first, sent_first).await;
    assert_eq!(o["outcome"], "solved", "{o}");

    // A third learner who sends it now is told the date the first learner sent it.
    let (_, third) = check_with(&site, pool, "", "C.1.1", plan, &both).await?;
    let (o, _) = check_with(&site, pool, &third, "C.3.1", project, &both).await?;
    assert_eq!(o["outcome"], "same_project", "{o}");
    let when: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("select created_at from learner_checks where id = $1")
            .bind(sent_first)
            .fetch_one(pool)
            .await?;
    let date = when.format("%-d %B %Y").to_string();
    assert!(
        o["detail"].as_str().is_some_and(|d| d.contains(&date)),
        "{o}"
    );
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn an_expected_error_counts_only_when_minimal() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = rules_site(&db.pool).await;
    let fail_with = |line: i32, extra: &str| {
        format!(
            "✖ [2/3] Building Main\n{extra}error: ./././Main.lean:{line}:7: unknown identifier 'foo'\n\
             error: Lean exited with code 1\nSome required builds logged failures:"
        )
    };

    let (id, guest) = send(&site, "", "0.1.3", "#check foo").await?;
    let (candidate, reference, line) = drafts(&db.pool, id).await?;
    assert!(reference.is_none());
    record(&db.pool, candidate, "fail", &[], &fail_with(line, "")).await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "solved", "{o}");

    // The same error after more declarations than the task allows.
    let (id, _) = send(&site, &guest, "0.1.3", "def a := 1\ndef b := 2\n#check foo").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(&db.pool, candidate, "fail", &[], &fail_with(line + 2, "")).await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "not_minimal", "{o}");

    // Another error, a file that builds, and an error a learner printed before a real one.
    let (id, _) = send(&site, &guest, "0.1.3", "#check bar").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    let log = format!("error: ./././Main.lean:{line}:7: unknown identifier 'bar'");
    record(&db.pool, candidate, "fail", &[], &log).await?;
    assert_eq!(outcome(&site, &guest, id).await["outcome"], "other_error");

    let (id, _) = send(&site, &guest, "0.1.3", "def a := 1").await?;
    let (candidate, ..) = drafts(&db.pool, id).await?;
    record(&db.pool, candidate, "pass", &[], "").await?;
    assert_eq!(outcome(&site, &guest, id).await["outcome"], "other_error");

    // Fix round 1, A2: text that writes the expected error itself is new text, and an error
    // task takes only deletions from its starter.
    for forged in [
        "example : True := by fail \"unknown identifier 'foo'\"",
        "run_cmd Lean.logErrorAt (← `(foo)) \"unknown identifier 'foo'\"",
        "#check foo\nexample : True := by throwError \"x\"",
    ] {
        let r = post(
            &site,
            &format!("{COURSE}/checks"),
            &guest,
            &[("task", "0.1.3"), ("proof", forged)],
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{forged}: {}", r.body);
        let body: Value = serde_json::from_str(&r.body)?;
        assert_eq!(body["error"], "not_a_deletion", "{body}");
        assert!(
            body["message"]
                .as_str()
                .unwrap_or("")
                .starts_with("Only delete lines from the file; this line is new: "),
            "{body}"
        );
    }
    db.drop().await;
    Ok(())
}

/// A course with one task of every other shape: questions, a registry trace, a pull request, a
/// task that needs Mathlib, and a Lean task that prints with `#eval`.
const SHAPES: &str = r##"{
  "slug": "lean-4-from-scratch", "title": "Lean 4 from Scratch", "season": "Season 1",
  "toolchain": "leanprover/lean4:v4.36.0", "summary": "A short test course.",
  "certificate": {"open": false},
  "modules": [{"id": "0", "name": "Getting started", "kind": "core"}],
  "episodes": [{"code": "0.1", "module": "0", "title": "Shapes", "outcome": "Meet each shape",
    "assignment": "", "stars": 1,
    "tasks": [
      {"stars": 1, "title": "Questions", "hints": ["h"], "kind": "questions", "questions": [
        {"prompt": "Which one?", "options": ["first", "second", "third"], "answer": 1,
         "explanation": "The second is right.",
         "explanations": ["Not the first.", "The second, yes.", "Not the third."]},
        {"prompt": "And this?", "options": ["yes", "no"], "answer": 0,
         "explanation": "Yes."}]},
      {"stars": 1, "title": "Trace", "hints": ["h"], "kind": "registry",
       "registry": {"fields": ["axioms", "status", "kernels"]}},
      {"stars": 1, "title": "Review", "hints": ["h"], "kind": "pullrequest",
       "pull_request": {"repository": "leanprover-community/mathlib4",
                        "roles": ["opened", "reviewed"]}},
      {"stars": 1, "title": "Mathlib", "hints": ["h"], "needs": "mathlib",
       "given": "theorem m : True := by", "starter": "  trivial", "expect": ["m"]},
      {"stars": 1, "title": "Eval", "hints": ["h"],
       "starter": "#eval 2 ^ 10\ntheorem e : True := trivial",
       "require": {"contains": ["#eval 2 ^ 10"], "min_theorems": 1}},
      {"stars": 1, "title": "Proof", "hints": ["h"],
       "given": "theorem early (m n : Nat) : m + n = n + m := by", "starter": "  sorry",
       "require": {"min_theorems": 1}}
    ]}]
}"##;

/// GitHub as the tests want it: up or down, with one pull request.
#[derive(Default)]
struct FakePulls {
    down: std::sync::atomic::AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
    /// How long GitHub takes to answer, in milliseconds.
    delay: std::sync::atomic::AtomicU64,
}

#[async_trait::async_trait]
impl qed_web::pulls::PullRequests for FakePulls {
    async fn pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<qed_web::pulls::PullRequest>, qed_web::identity::ServiceError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let delay = self.delay.load(std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(qed_web::identity::ServiceError::Unavailable("GitHub"));
        }
        if owner != "leanprover-community" || repo != "mathlib4" {
            return Ok(None);
        }
        Ok(match number {
            1 => Some(qed_web::pulls::PullRequest {
                author: "Octo".into(),
                reviewers: vec!["someone".into()],
            }),
            2 => Some(qed_web::pulls::PullRequest {
                author: "someone".into(),
                reviewers: vec!["octo".into()],
            }),
            3 => Some(qed_web::pulls::PullRequest {
                author: "someone".into(),
                reviewers: vec![],
            }),
            _ => None,
        })
    }
}

async fn shapes_site(pool: &sqlx::PgPool, pulls: Arc<FakePulls>) -> App {
    app_with(pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(SHAPES).expect("the shapes course"));
        st.pulls = pulls;
    })
    .await
}

/// A request that comes from a form without the script: no `Accept: application/json`.
async fn post_form(site: &App, path: &str, cookies: &str, pairs: &[(&str, &str)]) -> Resp {
    let mut h = vec![FORM, ORIGIN, ("accept", "text/html")];
    if !cookies.is_empty() {
        h.push(("cookie", cookies));
    }
    site.req("POST", path, &h, Some(&form(pairs))).await
}

#[tokio::test]
async fn answers_to_a_changed_task_do_not_count() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course answers");
        return Ok(());
    };
    let site = shapes_site(&db.pool, Arc::default()).await;
    let answers = format!("{COURSE}/answers");

    // One wrong: the page says which, never which option is right, and records nothing.
    let r = post(
        &site,
        &answers,
        "",
        &[("task", "0.1.1"), ("q0", "2"), ("q1", "0")],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["right"], false, "{v}");
    assert_eq!(v["wrong"], json!([1]), "{v}");
    assert!(!r.body.contains("second"), "{}", r.body);
    assert!(!r.body.contains("The second"), "{}", r.body);
    assert_eq!(v["results"][0]["explanation"], "", "{v}");
    assert!(
        cookie(&r, "__Host-qed-learner").is_none(),
        "nothing to record"
    );

    // Without the script: a page with the choices kept and the wrong one named.
    let page = post_form(
        &site,
        &answers,
        "",
        &[("task", "0.1.1"), ("q0", "2"), ("q1", "0")],
    )
    .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("Question 1"), "{}", page.body);
    assert!(
        page.body.contains(r#"name="q0" value="2" checked"#),
        "{}",
        page.body
    );
    assert!(
        page.body.contains(r#"name="q1" value="0" checked"#),
        "{}",
        page.body
    );
    assert!(!page.body.contains("The second, yes."), "{}", page.body);

    // All right: recorded with the task's version, and the explanations are shown.
    let r = post(
        &site,
        &answers,
        "",
        &[("task", "0.1.1"), ("q0", "1"), ("q1", "0")],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["right"], true, "{v}");
    assert_eq!(v["results"][0]["options"][1], "The second, yes.", "{v}");
    let guest = cookie(&r, "__Host-qed-learner").expect("a guest cookie");
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &guest).await;
    assert_eq!(p["answered"], json!(["0.1.1"]), "{p}");
    assert_eq!(p["parts"][0]["solved"], 1, "{p}");
    // The task that needs Mathlib counts toward no part.
    assert_eq!(p["parts"][0]["tasks"], 5, "{p}");

    // Not a questions task.
    let r = post(&site, &answers, &guest, &[("task", "0.1.2"), ("q0", "0")]).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    // Signing in keeps the answers.
    let session = sign_in(&site, &db.pool, "lin").await?;
    let both = format!("{guest}; {session}");
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &both).await;
    assert_eq!(p["answered"], json!(["0.1.1"]), "{p}");
    assert_eq!(p["merged"]["solved"], 1, "{p}");
    let guest = session;

    // An edited question asks for the answers again.
    let edited = SHAPES.replace("\"Which one?\"", "\"Which one now?\"");
    let site2 = common::app_seeded(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(&edited).expect("the edited course"));
    })
    .await;
    let (_, p) = get_json(&site2, &format!("{COURSE}/progress"), &guest).await;
    assert_eq!(p["answered"], json!([]), "{p}");
    assert_eq!(p["parts"][0]["solved"], 0, "{p}");
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_trace_is_compared_with_the_record_shown() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course findings");
        return Ok(());
    };
    let site = shapes_site(&db.pool, Arc::default()).await;
    let findings = format!("{COURSE}/findings");
    let slug = "mathlib/Nat.Prime.two_le";
    let shown: Uuid =
        sqlx::query_scalar("select latest_verification_id from theorems where slug = $1")
            .bind(slug)
            .fetch_one(&db.pool)
            .await?;
    let six = [
        "Lean default",
        "Lean paranoid",
        "nanoda",
        "lean4lean",
        "con-leche",
        "con-ron",
    ];
    let trace = |subject: &'static str, axioms: &'static str| {
        let mut f = vec![
            ("task", "0.1.2"),
            ("subject", subject),
            ("axioms", axioms),
            ("status", "Verified"),
        ];
        f.extend(six.iter().map(|k| ("kernels", *k)));
        f
    };

    // By the entry's address: every field matches the record its page shows.
    let r = post(
        &site,
        &findings,
        "",
        &trace(
            "https://qedsquare.com/leanprover-community/mathlib4/Nat.Prime.two_le",
            "propext",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["state"], "solved", "{v}");
    assert_eq!(v["verification_id"], json!(shown), "{v}");
    let guest = cookie(&r, "__Host-qed-learner").expect("a guest cookie");
    let first = v["id"].as_str().unwrap_or("").to_string();

    // By the declaration's name, with an axiom too many: the field that differs is named.
    let r = post(
        &site,
        &findings,
        &guest,
        &trace("Nat.Prime.two_le", "propext, Classical.choice"),
    )
    .await;
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["state"], "wrong", "{v}");
    assert_eq!(v["differs"], json!(["axioms"]), "{v}");

    // The entry is verified again and one kernel now rejects it. The earlier trace keeps the
    // record it was compared with; a new one is compared with the new record.
    let again: Uuid = sqlx::query_scalar(
        "insert into verifications
            (candidate_id, build_id, verifier_version, started_at, finished_at, result,
             attestation, attestation_sha256, visibility, kind, subject_sha256, kernels)
         select candidate_id, build_id, verifier_version, now(), now(), result, attestation,
                encode(sha256(convert_to(attestation_sha256 || ':again', 'UTF8')), 'hex'),
                visibility, kind, subject_sha256,
                jsonb_set(kernels, '{5,verdict}', '\"rejected\"')
         from verifications where id = $1 returning id",
    )
    .bind(shown)
    .fetch_one(&db.pool)
    .await?;
    sqlx::query("update theorems set latest_verification_id = $2 where slug = $1")
        .bind(slug)
        .bind(again)
        .execute(&db.pool)
        .await?;
    let r = post(
        &site,
        &findings,
        &guest,
        &trace("/t/mathlib/Nat.Prime.two_le", "propext"),
    )
    .await;
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["state"], "wrong", "{v}");
    assert_eq!(v["differs"], json!(["kernels"]), "{v}");
    assert_eq!(v["verification_id"], json!(again), "{v}");
    // A form that names the run its page showed is compared with that run, even after a
    // later one.
    // (The seeded run's attestation is a fixture note; give it a real one to judge from.)
    let digest = qed_core::sha256_hex(shown.as_bytes());
    let kernel = |idx: u32, name: &str, own: bool| {
        json!({
            "idx": idx, "name": format!("kernel:{name}"), "kind": "kernel", "command": [name],
            "image": "local:abc", "sandbox": "bwrap", "started_at": "2026-12-06T10:00:00Z",
            "finished_at": "2026-12-06T10:00:01Z", "wall_ms": 1000, "cpu_ms": 900,
            "peak_memory_bytes": 1048576, "exit_code": 0, "signal": null, "verdict": "ok",
            "counts": true, "reason": "", "log": null, "outputs": {"family": name, "own": own}
        })
    };
    sqlx::query("update verifications set attestation = $2 where id = $1")
        .bind(shown)
        .bind(json!({
            "schema": qed_core::attestation::SCHEMA,
            "subject": {"kind": "source", "revision_sha256": digest, "toolchain": common::TOOLCHAIN,
                "input": {"role": "source", "module": "Main", "path": "Main.lean", "sha256": digest, "bytes": 1},
                "lakefile_sha256": "", "manifest_sha256": ""},
            "environment": {"id": "v4.36.0", "toolchain": common::TOOLCHAIN, "lean_githash": "611c117",
                "packages": {}, "images": {}, "tools": [], "verifier": "qed-verify", "verifier_sha256": "00",
                "kernel_profile": "lean-4.36"},
            "steps": [kernel(0, "lean4", true), kernel(1, "nanoda", false)],
            "evidence": {"exports": [], "declarations": {"count": 1, "sha256": ""},
                "reference_constants": 0, "reference_sha256": ""},
            "claim": {"result": "pass", "reason": "", "axioms": [], "conditional": false,
                "kernels": {}, "comparisons": []},
            "run": {"runner": "qed", "operated_by": "qed", "run_id": "r", "started_at": "2026-12-06T10:00:00Z",
                "finished_at": "2026-12-06T10:00:02Z", "host": "local", "limits": {}},
            "attestation_sha256": ""
        }))
        .execute(&db.pool)
        .await?;
    let mut with_run = trace("/t/mathlib/Nat.Prime.two_le", "propext");
    let shown_id = shown.to_string();
    with_run.push(("verification", shown_id.as_str()));
    let r = post(&site, &findings, &guest, &with_run).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["state"], "solved", "{v}");
    assert_eq!(v["verification_id"], json!(shown), "{v}");
    let mut stranger = trace("/t/mathlib/Nat.Prime.two_le", "propext");
    let other = Uuid::new_v4().to_string();
    stranger.push(("verification", other.as_str()));
    let r = post(&site, &findings, &guest, &stranger).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["error"], "no_run", "{v}");

    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &guest).await;
    let kept = p["findings"]
        .as_array()
        .and_then(|a| a.iter().find(|f| f["id"] == first.as_str()).cloned())
        .unwrap_or(Value::Null);
    assert_eq!(kept["state"], "solved", "{p}");
    assert_eq!(kept["verification_id"], json!(shown), "{p}");
    assert_eq!(p["parts"][0]["solved"], 1, "{p}");

    // An entry QED does not have.
    let r = post(
        &site,
        &findings,
        &guest,
        &trace("No.Such.theorem", "propext"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["error"], "no_entry", "{v}");

    // A pasted address without its scheme names the entry on QED's own host only.
    let r = post(
        &site,
        &findings,
        &guest,
        &trace(
            "qedsquare.com/leanprover-community/mathlib4/Nat.Prime.two_le",
            "propext",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for elsewhere in [
        "https://example.com/leanprover-community/mathlib4/Nat.Prime.two_le",
        "https://example.com/t/mathlib/Nat.Prime.two_le",
    ] {
        let r = post(&site, &findings, &guest, &trace(elsewhere, "propext")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{elsewhere}: {}", r.body);
    }

    // Without the script, the result is a page.
    let page = post_form(&site, &findings, &guest, &trace(slug, "propext")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("kernels"), "{}", page.body);
    assert!(
        page.body.contains("/learn/lean-4-from-scratch/0.1/2"),
        "{}",
        page.body
    );
    db.drop().await;
    Ok(())
}

/// Give an account a GitHub identity, as signing in with GitHub does.
async fn link_github(pool: &sqlx::PgPool, name: &str, login: &str) -> anyhow::Result<()> {
    sqlx::query(
        "insert into account_logins (provider, subject, identity_id, login)
         select 'github', '4242', id, $2 from identities where handle = $1",
    )
    .bind(format!("qed:{name}"))
    .bind(login)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_pull_request_needs_a_github_identity() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course findings");
        return Ok(());
    };
    let pulls = Arc::new(FakePulls::default());
    let site = shapes_site(&db.pool, pulls.clone()).await;
    let findings = format!("{COURSE}/findings");
    let pr = |n: &'static str| [("task", "0.1.3"), ("subject", n)];
    let url = "https://github.com/leanprover-community/mathlib4/pull/1";

    let session = sign_in(&site, &db.pool, "ada").await?;
    for who in ["", session.as_str()] {
        let r = post(&site, &findings, who, &pr(url)).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
        let v: Value = serde_json::from_str(&r.body)?;
        assert_eq!(v["error"], "github_required", "{v}");
        assert_eq!(
            v["message"], "Sign in with GitHub to check a pull request.",
            "{v}"
        );
        assert!(v["next"].as_str().unwrap_or("").contains("GitHub"), "{v}");
    }
    assert_eq!(pulls.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    link_github(&db.pool, "ada", "octo").await?;
    let check = |subject: &'static str| {
        let session = session.clone();
        let site = &site;
        let findings = findings.clone();
        async move {
            let r = post(
                site,
                &findings,
                &session,
                &[("task", "0.1.3"), ("subject", subject)],
            )
            .await;
            (
                r.status,
                serde_json::from_str::<Value>(&r.body).unwrap_or(Value::Null),
            )
        }
    };
    // Opened by them, in any letter case; reviewed by them; neither.
    let (status, v) = check(url).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["state"], "solved", "{v}");
    let (_, v) = check("https://github.com/leanprover-community/mathlib4/pull/2/files").await;
    assert_eq!(v["state"], "solved", "{v}");
    let (_, v) = check("https://github.com/leanprover-community/mathlib4/pull/3").await;
    assert_eq!(v["state"], "wrong", "{v}");
    let (_, v) = check("https://github.com/leanprover-community/mathlib4/pull/9").await;
    assert_eq!(v["state"], "wrong", "{v}");
    // Another repository, or not a pull request's address, is refused before GitHub is asked.
    let calls = pulls.calls.load(std::sync::atomic::Ordering::SeqCst);
    let (status, v) = check("https://github.com/leanprover/lean4/pull/1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["error"], "wrong_repository", "{v}");
    let (status, v) = check("mathlib4 pull 1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["error"], "bad_subject", "{v}");
    assert_eq!(pulls.calls.load(std::sync::atomic::Ordering::SeqCst), calls);
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn github_unreachable_leaves_the_finding_waiting() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course findings");
        return Ok(());
    };
    let pulls = Arc::new(FakePulls::default());
    pulls.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let site = shapes_site(&db.pool, pulls.clone()).await;
    let session = sign_in(&site, &db.pool, "grace").await?;
    link_github(&db.pool, "grace", "octo").await?;
    let r = post(
        &site,
        &format!("{COURSE}/findings"),
        &session,
        &[
            ("task", "0.1.3"),
            (
                "subject",
                "https://github.com/leanprover-community/mathlib4/pull/1",
            ),
        ],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["state"], "waiting", "{v}");
    assert!(v["detail"].as_str().unwrap_or("").contains("GitHub"), "{v}");

    // Still down: the finding waits and nothing is wrong or solved.
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(p["findings"][0]["state"], "waiting", "{p}");
    assert_eq!(p["parts"][0]["solved"], 0, "{p}");

    // GitHub answers again: the next progress read settles it. (A site that just asked waits a
    // minute before it asks about the same finding again; a new one has not asked yet.)
    pulls.down.store(false, std::sync::atomic::Ordering::SeqCst);
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(p["findings"][0]["state"], "waiting", "{p}");
    let site = common::app_seeded(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(SHAPES).expect("the shapes course"));
        st.pulls = pulls.clone();
    })
    .await;
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(p["findings"][0]["state"], "solved", "{p}");
    assert_eq!(p["parts"][0]["solved"], 1, "{p}");
    db.drop().await;
    Ok(())
}

/// A certificate says what happened for each task: a proof QED checked, answers, a trace of
/// someone else's entry, a pull request. Only the proofs are said to be checked by QED, and the
/// trace's log entry is labelled as the entry's verification.
#[tokio::test]
async fn a_certificate_words_each_task_by_its_kind() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for certificates");
        return Ok(());
    };
    let site = shapes_site(&db.pool, Arc::default()).await;
    let session = sign_in(&site, &db.pool, "kai").await?;
    link_github(&db.pool, "kai", "octo").await?;

    // The episode page ends with the next episode, not a summary of what was done.
    let ep = site.get(&format!("{COURSE}/0.1")).await;
    assert!(!ep.body.contains("Episode 0.1 done."), "{}", ep.body);
    assert!(!ep.body.contains("tasks checked by QED"), "{}", ep.body);

    let r = post(
        &site,
        &format!("{COURSE}/answers"),
        &session,
        &[("task", "0.1.1"), ("q0", "1"), ("q1", "0")],
    )
    .await;
    assert_eq!(serde_json::from_str::<Value>(&r.body)?["right"], true);
    let mut trace = vec![
        ("task", "0.1.2"),
        ("subject", "Nat.Prime.two_le"),
        ("axioms", "propext"),
        ("status", "Verified"),
    ];
    for k in [
        "Lean default",
        "Lean paranoid",
        "nanoda",
        "lean4lean",
        "con-leche",
        "con-ron",
    ] {
        trace.push(("kernels", k));
    }
    let r = post(&site, &format!("{COURSE}/findings"), &session, &trace).await;
    assert_eq!(serde_json::from_str::<Value>(&r.body)?["state"], "solved");
    let r = post(
        &site,
        &format!("{COURSE}/findings"),
        &session,
        &[
            ("task", "0.1.3"),
            (
                "subject",
                "https://github.com/leanprover-community/mathlib4/pull/2/files",
            ),
        ],
    )
    .await;
    assert_eq!(serde_json::from_str::<Value>(&r.body)?["state"], "solved");

    // What the certificate records: the entry QED resolved and the pull request's address.
    let course = qed_web::course::Course::parse(SHAPES).expect("the shapes course");
    let (account, learner): (Uuid, Uuid) = sqlx::query_as(
        "select i.id, l.id from identities i join learners l on l.account_id = i.id
         where i.handle = 'qed:kai'",
    )
    .fetch_one(&db.pool)
    .await?;
    let mut solved =
        qed_core::db::learn::solved(&db.pool, learner, &course.slug, course.statements()).await?;
    let subject = |task: &str| {
        solved
            .iter()
            .find(|s| s.task == task)
            .and_then(|s| s.subject.clone())
    };
    assert_eq!(subject("0.1.1"), None);
    assert_eq!(
        subject("0.1.2").as_deref(),
        Some("mathlib/Nat.Prime.two_le")
    );
    assert_eq!(
        subject("0.1.3").as_deref(),
        Some("https://github.com/leanprover-community/mathlib4/pull/2/files")
    );
    // A proof QED checked, with its log entry; the trace's entry is the record's own.
    for s in &mut solved {
        if s.task == "0.1.2" {
            s.log_seq = Some(77);
        }
    }
    solved.push(qed_core::db::learn::Solved {
        task: "0.1.6".into(),
        solved_at: chrono::Utc::now(),
        log_seq: Some(41),
        subject: None,
    });
    let id = qed_core::db::learn::issue(
        &db.pool,
        account,
        &qed_core::db::learn::Issue {
            course: &course.slug,
            toolchain: &course.toolchain,
            part: "course",
            holder: "Kai Moreau",
            total: 5,
            ai_use: Some("none"),
            shown: false,
            tasks: &solved,
            record: None,
        },
    )
    .await?;
    let page = site
        .get(&format!("/certificates/{}-{}", &id[..4], &id[4..]))
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let b = &page.body;
    assert!(
        b.contains("Each Lean task below was solved with a proof that QED built with"),
        "{b}"
    );
    assert!(
        !b.contains("Each task below was solved with a proof"),
        "{b}"
    );
    assert!(
        b.contains("proved, then checked by QED on")
            && b.contains(r#"<a href="/api/v1/log/entries/41">log entry 41</a>"#),
        "{b}"
    );
    assert!(
        b.contains("Question tasks were answered on the course page."),
        "{b}"
    );
    assert!(b.contains("answered correctly on"), "{b}");
    assert!(
        b.contains(
            r#"traced <a href="/leanprover-community/mathlib4/Nat.Prime.two_le">Nat.Prime.two_le</a> to its record on"#
        ),
        "{b}"
    );
    assert!(
        b.contains(
            r#"<a href="/api/v1/log/entries/77">log entry 77, the entry's own verification</a>"#
        ),
        "{b}"
    );
    assert!(b.contains("not of the holder's work"), "{b}");
    assert!(
        b.contains(r#"opened or reviewed <a href="https://github.com/leanprover-community/mathlib4/pull/2">pull request leanprover-community/mathlib4#2</a>, as GitHub showed on"#),
        "{b}"
    );
    // Exactly one row says QED checked something: the proof.
    assert_eq!(b.matches("checked by QED on").count(), 1, "{b}");
    db.drop().await;
    Ok(())
}

/// A POST without the site's Origin is refused, and the reply tells a script or an agent which
/// header to send: the configured origin, whatever host the site runs on.
#[tokio::test]
async fn a_post_without_the_origin_names_the_header_to_send() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course");
        return Ok(());
    };
    let site = app_with(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(SHAPES).expect("the shapes course"));
        st.cfg.origin = "https://staging.example.org".into();
        st.cfg.host = "staging.example.org".into();
    })
    .await;
    for (path, task) in [
        ("checks", "0.1.6"),
        ("answers", "0.1.1"),
        ("findings", "0.1.2"),
        ("watched", ""),
        ("quiz", ""),
    ] {
        let body = form(&[
            ("task", task),
            ("episode", "0.1"),
            ("module", "0"),
            ("proof", "  trivial"),
        ]);
        for origin in [None, Some("https://qedsquare.com")] {
            let mut h = vec![FORM, JSON, ("host", "staging.example.org")];
            if let Some(o) = origin {
                h.push(("origin", o));
            }
            let r = site
                .req("POST", &format!("{COURSE}/{path}"), &h, Some(&body))
                .await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}: {}", r.body);
            let v: Value = serde_json::from_str(&r.body)?;
            assert_eq!(v["error"], "invalid_origin", "{path}: {v}");
            assert_eq!(
                v["message"], "This request did not come from staging.example.org.",
                "{path}: {v}"
            );
            assert!(
                v["next"].as_str().unwrap_or("").contains(
                    "sends the header Origin: https://staging.example.org with every POST"
                ),
                "{path}: {v}"
            );
        }
    }
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_slow_github_does_not_hold_up_progress() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course findings");
        return Ok(());
    };
    let pulls = Arc::new(FakePulls::default());
    pulls.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let site = shapes_site(&db.pool, pulls.clone()).await;
    let session = sign_in(&site, &db.pool, "kay").await?;
    link_github(&db.pool, "kay", "octo").await?;
    for n in 1..=3 {
        let url = format!("https://github.com/leanprover-community/mathlib4/pull/{n}");
        let r = post(
            &site,
            &format!("{COURSE}/findings"),
            &session,
            &[("task", "0.1.3"), ("subject", &url)],
        )
        .await;
        let v: Value = serde_json::from_str(&r.body)?;
        assert_eq!(v["state"], "waiting", "{v}");
    }
    // GitHub answers, but takes four seconds for each pull request.
    pulls.down.store(false, std::sync::atomic::Ordering::SeqCst);
    pulls.delay.store(4000, std::sync::atomic::Ordering::SeqCst);
    let started = std::time::Instant::now();
    let (r, p) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    let took = started.elapsed();
    assert_eq!(r.status, StatusCode::OK);
    assert!(took < std::time::Duration::from_secs(7), "{took:?}");
    let states: Vec<&str> = p["findings"]
        .as_array()
        .map(|a| a.iter().filter_map(|f| f["state"].as_str()).collect())
        .unwrap_or_default();
    assert!(states.contains(&"waiting"), "{p}");
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_mathlib_task_is_not_queued() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = shapes_site(&db.pool, Arc::default()).await;
    let candidates: i64 = sqlx::query_scalar("select count(*) from candidates")
        .fetch_one(&db.pool)
        .await?;
    let r = post(
        &site,
        &format!("{COURSE}/checks"),
        "",
        &[("task", "0.1.4"), ("proof", "  trivial")],
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
    let v: Value = serde_json::from_str(&r.body)?;
    assert_eq!(v["error"], "unavailable", "{v}");
    assert!(
        v["message"].as_str().unwrap_or("").contains("Mathlib"),
        "{v}"
    );
    let after: i64 = sqlx::query_scalar("select count(*) from candidates")
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(after, candidates);
    let checks: i64 = sqlx::query_scalar("select count(*) from learner_checks")
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(checks, 0);
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_check_shows_its_kernels_and_outputs() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = shapes_site(&db.pool, Arc::default()).await;
    let (id, guest) = send(
        &site,
        "",
        "0.1.5",
        "#eval 2 ^ 10\ntheorem e : True := trivial",
    )
    .await?;
    let (candidate, reference, line) = drafts(&db.pool, id).await?;
    assert!(reference.is_none());
    record(
        &db.pool,
        candidate,
        "pass",
        &[("e", "theorem", "T", &[], &[], line + 1)],
        "",
    )
    .await?;
    // The worker's kernel record and the build step's log, with the output of `#eval`.
    sqlx::query(
        "update verifications set kernels = $2,
            attestation = jsonb_set(attestation, '{steps}', attestation->'steps' || $3)
         where candidate_id = $1",
    )
    .bind(candidate)
    .bind(json!([
        {"name": "kernel:lean-default-4.36", "verdict": "accepted", "counts": true},
        {"name": "kernel:nanoda-4.36", "verdict": "accepted", "counts": true}
    ]))
    .bind(json!([{
        "idx": 2, "name": "build:project", "kind": "build", "command": ["lake"],
        "image": "local:abc", "sandbox": "bwrap", "started_at": "2026-12-06T10:00:00Z",
        "finished_at": "2026-12-06T10:00:01Z", "wall_ms": 1000, "cpu_ms": 900,
        "peak_memory_bytes": 1048576, "exit_code": 0, "signal": null, "verdict": "ok",
        "counts": false, "reason": "",
        "log": {"sha256": "00", "bytes": 1, "stored_bytes": 1, "truncated": false,
                "stream_sha256": "",
                "text": format!("✔ [2/3] Built Main\ninfo: ./././Main.lean:{line}:0: 1024\ninfo: ./././Main.lean:1:0: not mine")},
        "outputs": {}
    }]))
    .execute(&db.pool)
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "solved", "{o}");
    assert_eq!(o["outputs"], json!(["1024"]), "{o}");
    let kernels = o["kernels"].as_array().cloned().unwrap_or_default();
    assert!(
        kernels.contains(&json!({"name": "Lean default", "verdict": "accepted", "counts": true})),
        "{o}"
    );
    assert!(
        kernels.contains(&json!({"name": "lean4lean", "verdict": "not_run", "counts": true})),
        "{o}"
    );
    db.drop().await;
    Ok(())
}

/// Give a draft's earlier verifications unique attestation hashes, so that the test helpers,
/// which hash the draft's ID, can record another one.
async fn rehash(pool: &sqlx::PgPool, candidate: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "update verifications set attestation_sha256 = encode(sha256(convert_to(id::text, 'UTF8')), 'hex')
         where candidate_id = $1",
    )
    .bind(candidate)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_learner_draft_verified_without_course_evidence_is_refreshed_once() -> anyhow::Result<()>
{
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = rules_site(&db.pool).await;
    let (id, guest) = send(&site, "", "0.1.4", "  2 * n").await?;
    let (candidate, reference, line) = drafts(&db.pool, id).await?;
    let reference = reference.expect("a reference");
    let declarations = [
        ("double", "def", "F", &[][..], &["Nat.mul"][..], line - 1),
        (
            "double_two",
            "theorem",
            "T",
            &["propext"][..],
            &["double"][..],
            line + 2,
        ),
    ];
    record(&db.pool, reference, "pass", &declarations, "").await?;
    // The identical learner file passed before course graphs and closure hashes existed.
    verify(&db.pool, candidate, "double_two", &[], "T").await?;
    let (old_id, old_attestation): (Uuid, Value) =
        sqlx::query_as("select id, attestation from verifications where candidate_id = $1")
            .bind(candidate)
            .fetch_one(&db.pool)
            .await?;
    sqlx::query("update jobs set state = 'done', finished_at = now() where payload->>'candidate' in ($1::text, $2::text)")
        .bind(candidate)
        .bind(reference)
        .execute(&db.pool)
        .await?;

    let (again, _) = send(&site, &guest, "0.1.4", "  2 * n").await?;
    assert_eq!(drafts(&db.pool, again).await?.0, candidate);
    let (state, job, course, refreshed): (String, String, Option<bool>, Option<bool>) =
        sqlx::query_as(
            "select c.state, j.state, (j.payload->>'course')::boolean,
                (j.payload->>'refreshed')::boolean
         from candidates c join jobs j on j.payload->>'candidate' = c.id::text where c.id = $1",
        )
        .bind(candidate)
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(
        (state.as_str(), job.as_str(), course, refreshed),
        ("queued", "queued", Some(true), Some(true))
    );
    let waiting = outcome(&site, &guest, again).await;
    assert_ne!(waiting["state"], "done", "{waiting}");

    // A worker records fresh evidence. Resubmitting it settles without another refresh.
    rehash(&db.pool, candidate).await?;
    record(&db.pool, candidate, "pass", &declarations, "").await?;
    sqlx::query("update jobs set state = 'done' where payload->>'candidate' = $1::text")
        .bind(candidate)
        .execute(&db.pool)
        .await?;
    let (done, _) = send(&site, &guest, "0.1.4", "  2 * n").await?;
    let result = outcome(&site, &guest, done).await;
    assert_eq!(result["outcome"], "solved", "{result}");
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(candidate)
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(state, "verified");
    let unchanged: Value =
        sqlx::query_scalar("select attestation from verifications where id = $1")
            .bind(old_id)
            .fetch_one(&db.pool)
            .await?;
    assert_eq!(unchanged, old_attestation);
    let runs: i64 =
        sqlx::query_scalar("select count(*) from verifications where candidate_id = $1")
            .bind(candidate)
            .fetch_one(&db.pool)
            .await?;
    assert_eq!(runs, 2);
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_reference_verified_without_closure_hashes_is_verified_again() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = rules_site(&db.pool).await;
    let (id, guest) = send(&site, "", "0.1.4", "  2 * n").await?;
    let (_, reference, _) = drafts(&db.pool, id).await?;
    let reference = reference.expect("a reference");
    // Verified before QED recorded closure hashes and module graphs for course drafts.
    verify(&db.pool, reference, "double_two", &["sorryAx"], "T").await?;
    sqlx::query("update jobs set state = 'done', finished_at = now(), payload = payload - 'course' where payload->>'candidate' = $1::text")
        .bind(reference)
        .execute(&db.pool)
        .await?;

    let (again, _) = send(&site, &guest, "0.1.4", "  n * 2").await?;
    let (_, same, _) = drafts(&db.pool, again).await?;
    assert_eq!(same, Some(reference));
    let (state, job, course): (String, String, Option<bool>) = sqlx::query_as(
        "select c.state, j.state, (j.payload->>'course')::boolean
         from candidates c join jobs j on j.payload->>'candidate' = c.id::text where c.id = $1",
    )
    .bind(reference)
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(
        (state.as_str(), job.as_str(), course),
        ("queued", "queued", Some(true))
    );
    // The check waits for the new verification instead of faulting.
    let o = outcome(&site, &guest, again).await;
    assert_ne!(o["state"], "done", "{o}");

    // Should the new run lack the graph too, the reference is not queued a second time.
    rehash(&db.pool, reference).await?;
    verify(&db.pool, reference, "double_two", &["sorryAx"], "T").await?;
    sqlx::query("update jobs set state = 'done' where payload->>'candidate' = $1::text")
        .bind(reference)
        .execute(&db.pool)
        .await?;
    send(&site, &guest, "0.1.4", "  n * 2 + 0").await?;
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(reference)
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(state, "verified", "queued once at most");

    // Once verified with a module graph, the reference is left alone.
    rehash(&db.pool, reference).await?;
    record(&db.pool, reference, "pass", &[], "").await?;
    sqlx::query("update jobs set state = 'done' where payload->>'candidate' = $1::text")
        .bind(reference)
        .execute(&db.pool)
        .await?;
    send(&site, &guest, "0.1.4", "  n + n + 0").await?;
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(reference)
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(state, "verified");
    db.drop().await;
    Ok(())
}

/// The fixture with one task of every shape (`tests/fixtures/course-shapes.json`).
const ALL_SHAPES: &str = include_str!("fixtures/course-shapes.json");

#[tokio::test]
async fn every_task_shape_has_its_form_and_says_what_counts() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course pages");
        return Ok(());
    };
    let site = app_with(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(ALL_SHAPES).expect("the fixture"));
    })
    .await;
    let page = |code: &str| {
        let path = format!("{COURSE}/{code}");
        let site = &site;
        async move {
            let r = site.get(&path).await;
            assert_eq!(r.status, StatusCode::OK, "{path}");
            assert!(!r.body.contains("style="), "{path}");
            r.body
        }
    };

    // A proof: the fixed parts are labelled in words, the requirements come first, and the
    // hints open one after another.
    let b = page("1.3").await;
    let tags = b
        .find("<ul class=\"lr-tags\" aria-hidden=\"true\">")
        .expect("the tags");
    let req = b.find("To solve it").expect("requirements");
    assert!(tags < req);
    assert!(b.contains("<li>No sorry</li><li>No warnings</li><li>Without <code>Nat.add_comm</code></li><li>Standard axioms only</li>"));
    let field = b.find("<textarea id=\"lr-p1\"").expect("the region");
    assert!(req < field, "requirements before the first attempt");
    for line in [
        "Lean accepts your proof of <code>add_comm&#39;</code>",
        "No <code>sorry</code>",
        "No warnings",
        "Without <code>Nat.add_comm</code>",
        "Only Lean&#39;s standard axioms",
    ] {
        assert!(b.contains(&format!("<li>{line}</li>")), "{line}");
    }
    assert!(b.contains("<p class=\"sr-only\" id=\"lr-g1\">QED adds this before your code</p>"));
    assert!(b.contains("aria-labelledby=\"lr-g1\">theorem add_comm&#39;"));
    assert!(b.contains("<label class=\"sr-only\" for=\"lr-p1\">Your proof</label>"));
    assert!(b.contains("wrap=\"off\""), "code scrolls, never wraps");
    assert!(
        !b.contains("Shown in the video at"),
        "the task page says it"
    );
    let ladder = ["Hint 1 of 3", "Hint 2 of 3", "Hint 3 of 3"].map(|h| b.find(h).expect(h));
    assert!(ladder[0] < ladder[1] && ladder[1] < ladder[2]);
    assert!(b.contains("<summary>The video's answer</summary>"));
    let alone = site.get(&format!("{COURSE}/1.3/1")).await.body;
    assert!(alone.contains(&format!(
        "<a href=\"{COURSE}/1.3#t=340\">Shown in the video at 5:40</a>"
    )));

    // Fixed Lean after the region, and an error to keep.
    let b = page("P.1").await;
    assert!(b.contains("QED adds this after your code"));
    let b = page("3.3").await;
    assert!(b.contains("Must fail with: <code>unknown identifier &#39;foo&#39;</code>"));
    assert!(b.contains("<li>Only delete lines</li>"));
    let b = page("4.1").await;
    assert!(b.contains("QED proves your statement says the same as the sentence"));
    let b = page("C.3").await;
    assert!(b.contains("Keep every theorem of your plan from task <code>C.1.1</code>"));
    assert!(b.contains("data-load"), "a project's file can be loaded");

    // Questions: a fieldset per question and one button, usable without a script.
    let b = page("0.2").await;
    assert_eq!(b.matches("<fieldset id=\"task-3-q").count(), 2);
    assert!(b.contains("<legend>Question 1. "));
    assert!(b.contains(">Check answers</button>"));
    assert!(b.contains("action=\"/learn/lean-4-from-scratch/answers\""));

    // A registry trace and a pull request.
    let b = page("4.5").await;
    for field in [
        "name=\"subject\"",
        "name=\"verification\"",
        "name=\"axioms\" value=\"Classical.choice\"",
        "name=\"status\" value=\"conditional\"",
        "name=\"kernels\" value=\"nanoda\"",
    ] {
        assert!(b.contains(field), "{field}");
    }
    assert!(b.contains(">Check with QED</button>"));
    let b = page("M.7").await;
    assert!(b.contains(">Check on GitHub</button>"));
    assert!(b.contains("Opened by you or reviewed by you"));

    // A task QED cannot check yet has no button.
    let b = page("5.2").await;
    assert!(b.contains(
        "QED checks this task once it has Mathlib for Lean 4.36.0. Try it in the Lean playground meanwhile."
    ));
    assert!(!b.contains(">Check with QED</button>"));
    assert!(b.contains(">Lean playground</a>"));
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_check_says_what_it_checked_and_where_it_failed() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course checks");
        return Ok(());
    };
    let site = shapes_site(&db.pool, Arc::default()).await;
    let html = |guest: String, id: Uuid| {
        let site = &site;
        async move {
            site.req(
                "GET",
                &format!("{COURSE}/checks/{id}"),
                &[("cookie", guest.as_str())],
                None,
            )
            .await
        }
    };

    // While it runs the page without the script reloads itself and says so.
    let (id, guest) = send(
        &site,
        "",
        "0.1.5",
        "#eval 2 ^ 10\ntheorem e : True := trivial",
    )
    .await?;
    let r = html(guest.clone(), id).await;
    assert!(
        r.body
            .contains("<meta http-equiv=\"refresh\" content=\"15\">")
    );
    assert!(r.body.contains("This page reloads every 15 seconds."));
    let stop = format!("{COURSE}/checks/{id}?refresh=0");
    assert!(
        r.body
            .contains(&format!("<a href=\"{stop}\">Stop refreshing</a>"))
    );
    // Stopped, it stays stopped when the learner looks again.
    let r = site
        .req("GET", &stop, &[("cookie", guest.as_str())], None)
        .await;
    assert!(!r.body.contains("http-equiv=\"refresh\""));
    assert!(r.body.contains("This page does not reload by itself."));
    assert!(r.body.contains(&format!("href=\"{stop}\">Look again</a>")));

    // Solved: the theorem, the strip with its text, the axioms and the version judged.
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "pass",
        &[("e", "theorem", "T", &["propext"], &[], line + 1)],
        "",
    )
    .await?;
    sqlx::query("update verifications set kernels = $2 where candidate_id = $1")
        .bind(candidate)
        .bind(json!([
            {"name": "kernel:lean-default-4.36", "verdict": "accepted", "counts": true},
            {"name": "kernel:nanoda-4.36", "verdict": "accepted", "counts": true},
            {"name": "kernel:con-leche-4.36", "verdict": "accepted", "counts": false}
        ]))
        .execute(&db.pool)
        .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "solved", "{o}");
    assert_eq!(o["theorems"], json!(["e"]), "{o}");
    assert_eq!(
        o["axioms_text"],
        "Axioms: Lean's standard axioms only (propext)."
    );
    // The strip's name and its visible words are one text, in the site's words for a verdict;
    // an advisory kernel is named as such and drawn short.
    let text = o["kernels_text"].as_str().unwrap_or("");
    assert_eq!(
        text,
        "Kernels: Lean default and nanoda accepted. Lean paranoid, lean4lean and con-ron did not \
         run. Advisory, not deciding: con-leche accepted."
    );
    let advisory: Vec<&str> = o["marks"]
        .as_array()
        .map(|m| {
            m.iter()
                .filter(|k| k["advisory"] == true)
                .filter_map(|k| k["name"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(advisory, ["con-leche"], "{o}");
    let r = html(guest.clone(), id).await;
    assert!(!r.body.contains("http-equiv=\"refresh\""));
    // What QED checked, without praise: the build, the strip and its count, the axioms, the log.
    assert!(r.body.contains("<p class=\"lr-lead lr-ok\">Solved.</p>"));
    assert!(r.body.contains("Lean 4.36.0 built <code>e</code>."));
    let accepted = o["accepted"].as_str().unwrap_or("");
    // The count accounts for every square: the advisory kernel is named as such.
    assert!(
        accepted.contains(" counted kernels accepted")
            && accepted.ends_with("; 1 advisory kernel also ran"),
        "{o}"
    );
    // The task's requirements in full, under the result line.
    assert!(
        r.body
            .contains("<p class=\"lr-small lr-asked\">To solve it: "),
        "{}",
        r.body
    );
    assert!(r.body.contains(&format!(
        "<span class=\"strip\" role=\"img\" aria-label=\"{}\">",
        text.replace('\'', "&#39;")
    )));
    assert!(r.body.contains(&format!("</span> {accepted}.</p>")));
    assert!(r.body.contains("<i class=\"k acc adv\"></i>"));
    assert!(
        !r.body.replace("did not run", "").contains("not run"),
        "the page says \"did not run\" only"
    );
    assert!(r.body.contains("Checked the version you sent at "));

    // Failed: the learner's line, one plain sentence, and Lean's message in full.
    let (id, guest) = send(
        &site,
        &guest,
        "0.1.5",
        "#eval 2 ^ 10\ntheorem e : True := by\n  exact ih",
    )
    .await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "fail",
        &[],
        &format!(
            "error: ./././Main.lean:{}:8: unknown identifier 'ih'",
            line + 2
        ),
    )
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["outcome"], "failed", "{o}");
    assert_eq!(o["error"]["line"], 3, "{o}");
    assert_eq!(
        o["error"]["plain"],
        "Line 3 of your code: Lean does not know the name `ih`."
    );
    let r = html(guest.clone(), id).await;
    assert!(
        r.body
            .contains("Not solved. Line 3 of your code: Lean does not know the name `ih`.")
    );
    assert!(
        r.body.contains(
            "<mark><span class=\"lr-ln\"><span class=\"sr-only\">Error on line </span>3</span>  exact ih</mark>"
        ),
        "{}",
        r.body
    );
    assert!(r.body.contains("<span class=\"lr-ln\">2</span>theorem e"));
    assert!(r.body.contains("unknown identifier &#39;ih&#39;</pre>"));

    // A proof that stops early: Lean reports it at the `by` on the line before the region. It is
    // the learner's, with the goal and the end of their code.
    let (id, guest) = send(&site, &guest, "0.1.6", "  intro h\n  simp\n\n").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "fail",
        &[],
        &format!(
            "error: ./././Main.lean:{}:50: unsolved goals\nm n : Nat\n⊢ m + n = n + m",
            line - 1
        ),
    )
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(
        o["error"]["plain"], "Your proof ends before the goal is proved.",
        "{o}"
    );
    assert_eq!(o["error"]["at_end"], true);
    let r = html(guest.clone(), id).await;
    assert!(
        r.body
            .contains("Not solved. Your proof ends before the goal is proved.")
    );
    assert!(r.body.contains(">The end of your code</p>"), "{}", r.body);
    assert!(
        r.body.contains(
            "<span class=\"lr-ln\">1</span>  intro h\n<span class=\"lr-ln\">2</span>  simp\n</pre>"
        ),
        "trailing blank lines are not shown: {}",
        r.body
    );
    assert!(r.body.contains("⊢ m + n = n + m</pre>"));
    assert!(!r.body.contains("outside your code"));

    // Any other error on that line is in the course's statement: it is not put on the learner.
    let (id, guest) = send(&site, &guest, "0.1.6", "  omega").await?;
    let (candidate, _, line) = drafts(&db.pool, id).await?;
    record(
        &db.pool,
        candidate,
        "fail",
        &[],
        &format!(
            "error: ./././Main.lean:{}:30: type mismatch\n  h\nhas type",
            line - 1
        ),
    )
    .await?;
    let o = outcome(&site, &guest, id).await;
    assert_eq!(o["error"]["at_end"], false, "{o}");
    assert_eq!(o["error"]["line"], serde_json::Value::Null, "{o}");
    assert_eq!(
        o["error"]["plain"],
        format!(
            "Line {} of the file, outside your code: a term does not have the type Lean expected here.",
            line - 1
        )
    );
    let r = html(guest.clone(), id).await;
    assert!(!r.body.contains("The end of your code"));
    assert!(!r.body.contains("Your proof ends"));
    db.drop().await;
    Ok(())
}

/// The episode page for a guest (spec 2026-12-18-episode-and-certificate-design.md, section 1):
/// one task open, the first; short requirement tags; one primary button in it; no rail, no
/// outcome line, no Tasks heading; the next episode at the end.
#[tokio::test]
async fn an_episode_opens_one_task_and_ends_with_the_next() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course pages");
        return Ok(());
    };
    let site = app_with(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(ALL_SHAPES).expect("the fixture"));
    })
    .await;
    let r = site.get(&format!("{COURSE}/1.2")).await;
    assert_eq!(r.status, StatusCode::OK);
    let b = &r.body;
    let rows = b.matches("<details class=\"lr-fold\"").count();
    assert_eq!(rows, 3, "one row per task");
    assert_eq!(b.matches("<details class=\"lr-fold\" open>").count(), 1);
    let open = b
        .split("<details class=\"lr-fold\" open>")
        .nth(1)
        .and_then(|x| x.split("<details class=\"lr-fold\"").next())
        .unwrap_or("");
    assert!(open.contains("Task 1. "), "the first task is open");
    assert_eq!(
        open.matches("xp-btn solid").count(),
        1,
        "one primary button"
    );
    assert!(open.contains("<ul class=\"lr-tags\" aria-hidden=\"true\"><li>No sorry</li>"));
    // Each row has the link twice: inside it for an open row, after it for a folded one, so
    // that it follows the summary in focus order either way. CSS shows one.
    assert_eq!(b.matches("Open on its own").count(), 6);
    let row = b.split("id=\"task-2\"").nth(1).unwrap_or("");
    let summary = row.find("</summary>").unwrap_or(usize::MAX);
    let inner = row.find("class=\"lr-own\"").unwrap_or(0);
    let body = row.find("class=\"lr-tags\"").unwrap_or(0);
    assert!(
        summary < inner && inner < body,
        "the link comes between the summary and the body"
    );
    assert!(b.contains(&format!("<a class=\"lr-own\" href=\"{COURSE}/1.2/2\">")));
    assert!(
        b.contains("<p class=\"lr-meta\"><span class=\"lr-code\">1.2</span> · 9 min · 3 tasks</p>")
    );
    for gone in [
        "lr-rail",
        "lr-crumbs",
        "By the end of this episode",
        ">Tasks</h2>",
        "data-guest",
    ] {
        assert!(!b.contains(gone), "{gone}");
    }
    assert!(b.contains("<summary>Chapters</summary>"));
    assert!(b.contains(">Mark as watched</button>"));
    assert!(b.contains("<nav class=\"lr-next\" aria-label=\"Next episode\">"));
    assert!(b.contains(&format!(
        "<a class=\"xp-btn\" href=\"{COURSE}/1.3\">Go to 1.3</a>"
    )));
    let b3 = site.get(&format!("{COURSE}/1.3")).await.body;
    assert!(b3.contains(&format!("<a href=\"{COURSE}/1.2\" rel=\"prev\">")));
    assert!(!b.contains("style="));

    // An episode with questions keeps their form inside the same row.
    let b = site.get(&format!("{COURSE}/0.2")).await.body;
    let row = b.split("id=\"task-3\"").nth(1).unwrap_or("");
    assert!(
        row.contains("<details class=\"lr-fold\">"),
        "a later task is folded"
    );
    assert!(row.contains(">Check answers</button>"));
    assert!(row.contains("<li>Every answer right</li>"));

    // The last episode leads to the course page; the script swaps in the certificate.
    let b = site.get(&format!("{COURSE}/P.6")).await.body;
    assert!(b.contains("<nav class=\"lr-next\" aria-label=\"The course\" data-last>"));
    assert!(b.contains(&format!(
        "<a class=\"xp-btn\" href=\"{COURSE}\" data-last-go>Go to the course</a>"
    )));
    db.drop().await;
    Ok(())
}

/// A task on its own page (section 3): 200 for every number, 404 for 0 and one past the end,
/// its own canonical address, the body without a script, and what comes after a solve.
#[tokio::test]
async fn every_task_has_its_own_page() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the course pages");
        return Ok(());
    };
    let site = app_with(&db.pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(ALL_SHAPES).expect("the fixture"));
    })
    .await;
    for i in 1..=3 {
        let r = site.get(&format!("{COURSE}/1.2/{i}")).await;
        assert_eq!(r.status, StatusCode::OK, "{i}");
        let b = &r.body;
        assert!(b.contains(&format!("<span>Task {i} of 3</span>")));
        assert!(b.contains(&format!(
            "<link rel=\"canonical\" href=\"https://qedsquare.com{COURSE}/1.2/{i}\">"
        )));
        assert!(b.contains(&format!(
            "<a href=\"{COURSE}/1.2\"><span aria-hidden=\"true\">←&nbsp;</span>1.2 "
        )));
        // The form posts without a script, and the field is taller than in the list.
        assert!(b.contains(&format!("action=\"{COURSE}/checks\"")));
        assert!(b.contains("rows=\"14\""));
        assert_eq!(b.matches("xp-btn solid").count(), 1);
        // The episode has a video: the task page is indexed like it, with structured data.
        assert!(
            !r.headers
                .get("x-robots-tag")
                .is_some_and(|v| v.to_str().unwrap_or("").contains("noindex"))
        );
        assert!(b.contains("\"LearningResource\""));
        assert!(!b.contains("style="));
    }
    let b = site.get(&format!("{COURSE}/1.2/1")).await.body;
    assert!(b.contains(&format!("<p class=\"lr-cta\" hidden data-then><a class=\"xp-btn\" href=\"{COURSE}/1.2/2\">Next: task 2</a></p>")));
    let b = site.get(&format!("{COURSE}/1.2/3")).await.body;
    assert!(b.contains(&format!("href=\"{COURSE}/1.3\">Next episode</a>")));
    // Question, registry and pull-request tasks have pages too.
    for path in ["0.2/3", "4.5/1", "M.7/1"] {
        let r = site.get(&format!("{COURSE}/{path}")).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
    }
    for bad in ["0", "4"] {
        let r = site.get(&format!("{COURSE}/1.2/{bad}")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{bad}");
        assert!(r.body.contains("Episode 1.2 has 3 tasks"), "{bad}");
    }
    // The sitemap lists the task pages of each episode whose video is out, and no others.
    let map = site.get("/sitemaps/pages.xml").await.body;
    for i in 1..=3 {
        assert!(
            map.contains(&format!("<loc>https://qedsquare.com{COURSE}/1.2/{i}</loc>")),
            "{i}"
        );
    }
    assert!(!map.contains(&format!("{COURSE}/1.2/4<")));
    assert!(
        !map.contains(&format!("{COURSE}/0.1/1<")),
        "0.1 has no video"
    );
    db.drop().await;
    Ok(())
}
