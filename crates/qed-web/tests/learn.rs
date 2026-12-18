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
    assert!(course.body.contains("Start with episode 0.1"));
    assert!(
        course
            .body
            .contains("The certificate opens when every episode is out.")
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
    let short = site.get("/learn/1.2").await;
    assert_eq!(short.headers[header::LOCATION], format!("{COURSE}/1.2"));

    // An episode without its video yet is a page to work on, not one to index.
    let ep = site.get(&format!("{COURSE}/1.2")).await;
    assert_eq!(ep.status, StatusCode::OK);
    assert!(
        ep.body
            .contains("theorem zero_add&#39; (n : Nat) : 0 + n = n := by")
    );
    assert!(
        ep.body
            .contains("The video for episode 1.2 is not out yet.")
    );
    assert!(ep.headers["x-robots-tag"].to_str()?.contains("noindex"));
    assert!(!ep.body.contains("style="));
    let csp = ep.headers["content-security-policy"].to_str()?;
    assert!(csp.contains("frame-src https://www.youtube-nocookie.com"));
    let about_csp = home.headers["content-security-policy"].to_str()?;
    assert!(!about_csp.contains("frame-src"));

    let task = site.get(&format!("{COURSE}/1.2/1")).await;
    let to = task.headers[header::LOCATION].to_str()?;
    assert!(to.starts_with("https://live.lean-lang.org/#code="), "{to}");
    let file = site.get(&format!("{COURSE}/1.2/assignment.lean")).await;
    assert!(file.body.contains("theorem succ_add'"));
    assert!(
        file.headers[header::CONTENT_DISPOSITION]
            .to_str()?
            .contains(".lean")
    );

    let missing = site.get(&format!("{COURSE}/9.9")).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let og = site.get("/og/learn/1.2.png").await;
    assert_eq!(og.headers[header::CONTENT_TYPE], "image/png");

    let sitemap = site.get("/sitemaps/pages.xml").await;
    assert!(
        sitemap
            .body
            .contains("https://qedsquare.com/learn/lean-4-from-scratch</loc>")
    );
    assert!(!sitemap.body.contains("/learn/lean-4-from-scratch/1.2"));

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
            Some(&form(&[("task", "1.2.1"), ("proof", "  rfl")])),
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
        &[("task", "1.2.1"), ("proof", proof)],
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
        source.contains("theorem zero_add' (n : Nat) : 0 + n = n := by\n  induction n with"),
        "{source}"
    );

    let (r, queued) = get_json(&site, &format!("{COURSE}/checks/{id}"), &guest).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_ne!(queued["state"], "done");
    assert_eq!(r.headers[header::CACHE_CONTROL], "private, no-store");
    let (stranger, _) = get_json(&site, &format!("{COURSE}/checks/{id}"), "").await;
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    pass(&db.pool, id, "zero_add'", &[]).await?;
    let (_, done) = get_json(&site, &format!("{COURSE}/checks/{id}"), &guest).await;
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["outcome"], "solved", "{done}");

    // A proof that leans on sorry does not count.
    let sorry = post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.2.2"), ("proof", "  sorry")],
    )
    .await;
    let sorry_id = id_of(&sorry)?;
    pass(&db.pool, sorry_id, "add_zero'", &["sorryAx"]).await?;
    let (_, s) = get_json(&site, &format!("{COURSE}/checks/{sorry_id}"), &guest).await;
    assert_eq!(s["outcome"], "sorry", "{s}");

    // A file that declares the theorem with another statement does not count, even when it
    // builds and passes every kernel.
    let escape = "  exact sorry\ntheorem other : True := trivial";
    let changed = post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.2.3"), ("proof", escape)],
    )
    .await;
    let changed_id = id_of(&changed)?;
    let (_, waiting) = get_json(&site, &format!("{COURSE}/checks/{changed_id}"), &guest).await;
    assert_ne!(
        waiting["state"], "done",
        "the check waits for the task's reference"
    );
    pass_as(&db.pool, changed_id, "succ_add'", &[], "U").await?;
    let (_, c) = get_json(&site, &format!("{COURSE}/checks/{changed_id}"), &guest).await;
    assert_eq!(c["outcome"], "changed", "{c}");

    // A draft whose every attempt faulted is queued again when someone sends it.
    let again = post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.2.3"), ("proof", "  omega")],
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
    // A job ends `failed` after an error on its last attempt.
    sqlx::query("update jobs set state = 'failed', attempts = 5 where idempotency_key = $1")
        .bind(format!("verify:{candidate}:native"))
        .execute(&db.pool)
        .await?;
    post(
        &site,
        &format!("{COURSE}/checks"),
        &guest,
        &[("task", "1.2.3"), ("proof", "  omega")],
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

    // One address makes at most 20 guests an hour, whatever cookie it sends.
    let mut limited = false;
    for i in 0..25 {
        let made_up = format!("__Host-qed-learner={:064x}", i);
        let r = post(
            &site,
            &format!("{COURSE}/watched"),
            &made_up,
            &[("episode", "1.2")],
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
            Some("task=1.2.1&proof=rfl"),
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
        &[("episode", "1.2")],
    )
    .await;
    assert_eq!(watched.status, StatusCode::OK);
    let (_, p) = get_json(&site, &format!("{COURSE}/progress"), &guest).await;
    assert_eq!(p["solved"], json!(["1.2.1"]));
    assert_eq!(p["watched"], json!(["1.2"]));

    // Signing in moves the browser's progress to the account and drops the guest cookie.
    let session = sign_in(&site, &db.pool, "noor").await?;
    let both = format!("{session}; {guest}");
    let (r, mine) = get_json(&site, &format!("{COURSE}/progress"), &both).await;
    assert_eq!(mine["signed_in"], true);
    assert_eq!(mine["solved"], json!(["1.2.1"]));
    assert_eq!(mine["merged"]["solved"], 1);
    let cleared = cookie(&r, "__Host-qed-learner").expect("the guest cookie is cleared");
    assert_eq!(cleared, "__Host-qed-learner=");
    let (_, again) = get_json(&site, &format!("{COURSE}/progress"), &session).await;
    assert_eq!(again["solved"], json!(["1.2.1"]));
    assert!(again["merged"].is_null());

    // Sign-in from a course page returns to it.
    let auth = site.get("/auth?next=/learn/lean-4-from-scratch/1.2").await;
    let next = cookie(&auth, "__Host-qed-next").expect("a next cookie");
    assert_eq!(next, "__Host-qed-next=/learn/lean-4-from-scratch/1.2");
    let evil = site.get("/auth?next=//example.test/x").await;
    assert!(cookie(&evil, "__Host-qed-next").is_none());
    let signed = site
        .req(
            "GET",
            "/auth?next=/learn/lean-4-from-scratch/1.2",
            &[("cookie", &session)],
            None,
        )
        .await;
    assert_eq!(
        signed.headers[header::LOCATION],
        "/learn/lean-4-from-scratch/1.2"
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
      "expect": ["two_add_two"], "hint": "Try rfl."}]}]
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
    let profile = site.get("/noor/certificates").await;
    assert!(profile.body.contains("pf-badges"), "{}", profile.body);
    assert!(
        site.get("/noor")
            .await
            .body
            .contains("href=\"/noor/certificates\"")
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
            .get("/noor/certificates")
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
      {"stars": 1, "title": "Plan", "hint": "h",
       "starter": "theorem step : True := sorry\ntheorem main : True := sorry",
       "require": {"sorry": true, "min_theorems": 1}},
      {"stars": 2, "title": "Project", "hint": "h", "starter": "-",
       "require": {"plan_of": "0.1.1"}},
      {"stars": 1, "title": "Error", "hint": "h",
       "starter": "def a := 1\ndef b := 2\n#check foo\n#check bar",
       "require": {"error": "unknown identifier 'foo'", "max_declarations": 1}},
      {"stars": 1, "title": "Double", "hint": "h", "given": "def double (n : Nat) : Nat :=",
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
