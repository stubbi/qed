//! A certificate's evidence (spec 2026-12-18-episode-and-certificate-design.md, sections 5 and
//! 6): the final project it leads with, and the record of how the work happened, stored when
//! the certificate is issued. Certificates issued before the record still render without it.

mod common;

use std::sync::Arc;

use axum::http::{StatusCode, header};
use common::{App, app_with, fresh_db};
use serde_json::{Value, json};
use uuid::Uuid;

const COURSE: &str = "/learn/lean-4-from-scratch";
const FORM: (&str, &str) = ("content-type", "application/x-www-form-urlencoded");
const ORIGIN: (&str, &str) = ("origin", "https://qedsquare.com");
const JSON: (&str, &str) = ("accept", "application/json");

/// The final project as the course has it, with certificates open: a plan, a project built on
/// it, and the submission that counts.
const PROJECT: &str = r##"{
  "slug": "lean-4-from-scratch", "title": "Lean 4 from Scratch", "season": "Season 1",
  "toolchain": "leanprover/lean4:v4.36.0", "summary": "A short test course.",
  "certificate": {"open": true},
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

fn form(pairs: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

async fn post(site: &App, path: &str, cookies: &str, pairs: &[(&str, &str)]) -> common::Resp {
    let h = vec![FORM, ORIGIN, JSON, ("cookie", cookies)];
    site.req("POST", path, &h, Some(&form(pairs))).await
}

/// A signed-in session for a new account, as `/auth` gives one.
async fn sign_in(pool: &sqlx::PgPool, name: &str) -> anyhow::Result<String> {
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

/// What the worker writes when a draft passes: two counting kernels and the theorems, each
/// `(name, type, line)`, with the type as their pretty-printed statement too.
async fn pass(
    pool: &sqlx::PgPool,
    candidate: Uuid,
    theorems: &[(&str, &str, i32)],
    axioms: &[&str],
) -> anyhow::Result<()> {
    let step = |idx: u32, name: &str, own: bool| {
        json!({
            "idx": idx, "name": name, "kind": "kernel", "command": [name],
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
        "steps": [step(0, "kernel:lean4", true), step(1, "kernel:nanoda", false)],
        "evidence": {"exports": [], "declarations": {"count": theorems.len(), "sha256": ""},
            "reference_constants": 0, "reference_sha256": ""},
        "claim": {"result": "pass", "reason": "", "axioms": [], "conditional": false,
            "kernels": {}, "comparisons": []},
        "run": {"runner": "qed", "operated_by": "qed", "run_id": "r", "started_at": "2026-12-06T10:00:00Z",
            "finished_at": "2026-12-06T10:00:02Z", "host": "local", "limits": {}},
        "attestation_sha256": ""
    });
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications
            (candidate_id, verifier_version, started_at, finished_at, result, kernels,
             attestation, attestation_sha256, visibility, kind, subject_sha256)
         values ($1, 'test', now(), now(), 'pass', $2, $3, $4, 'private', 'project', $4)
         returning id",
    )
    .bind(candidate)
    .bind(json!([
        {"name": "kernel:lean-default-4.36", "verdict": "accepted", "counts": true},
        {"name": "kernel:nanoda-4.36", "verdict": "accepted", "counts": true}
    ]))
    .bind(&attestation)
    .bind(&digest)
    .fetch_one(pool)
    .await?;
    let mut graph = serde_json::Map::new();
    let axioms: Vec<String> = axioms.iter().map(|a| a.to_string()).collect();
    for (name, ty, line) in theorems {
        graph.insert(name.to_string(), json!(axioms));
        sqlx::query(
            "insert into declarations
                (verification_id, name, kind, type_text, type_sha256, statement_sha256, axioms,
                 uses, line, closure_sha256)
             values ($1, $2, 'theorem', $3, $3, 's:' || $3, $4, $4, $5,
                     encode(sha256(convert_to('c:' || $3, 'UTF8')), 'hex'))",
        )
        .bind(verification)
        .bind(name)
        .bind(ty)
        .bind(&axioms)
        .bind(line)
        .execute(pool)
        .await?;
    }
    sqlx::query("insert into module_graphs (verification_id, graph) values ($1, $2)")
        .bind(verification)
        .bind(json!({"refs": graph, "cut": false}))
        .execute(pool)
        .await?;
    sqlx::query("update candidates set state = 'verified' where id = $1")
        .bind(candidate)
        .execute(pool)
        .await?;
    Ok(())
}

/// Send a region for a task, let it pass on the given theorems (`(name, type, line in the
/// region)`), and return the check's outcome.
async fn check(
    site: &App,
    pool: &sqlx::PgPool,
    session: &str,
    task: &str,
    region: &str,
    theorems: &[(&str, &str, i32)],
) -> anyhow::Result<String> {
    let r = post(
        site,
        &format!("{COURSE}/checks"),
        session,
        &[("task", task), ("proof", region)],
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let id: Uuid = serde_json::from_str::<Value>(&r.body)?["id"]
        .as_str()
        .unwrap_or("")
        .parse()?;
    let (candidate, line): (Uuid, i32) =
        sqlx::query_as("select candidate_id, proof_line from learner_checks where id = $1")
            .bind(id)
            .fetch_one(pool)
            .await?;
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(candidate)
        .fetch_one(pool)
        .await?;
    if state != "verified" {
        let axioms: &[&str] = if region.contains("sorry") {
            &["sorryAx"]
        } else {
            &["propext"]
        };
        let at: Vec<(&str, &str, i32)> = theorems
            .iter()
            .map(|&(n, ty, l)| (n, ty, line + l))
            .collect();
        pass(pool, candidate, &at, axioms).await?;
    }
    let r = site
        .req(
            "GET",
            &format!("{COURSE}/checks/{id}"),
            &[JSON, ("cookie", session)],
            None,
        )
        .await;
    let v: Value = serde_json::from_str(&r.body)?;
    Ok(v["outcome"].as_str().unwrap_or("").to_string())
}

/// Send a region for a task and leave its check to the worker; returns the check's ID.
async fn send(site: &App, session: &str, task: &str, region: &str) -> anyhow::Result<Uuid> {
    let r = post(
        site,
        &format!("{COURSE}/checks"),
        session,
        &[("task", task), ("proof", region)],
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    Ok(serde_json::from_str::<Value>(&r.body)?["id"]
        .as_str()
        .unwrap_or("")
        .parse()?)
}

/// The log entry of the verification that judged the last check of `task`.
async fn log_entry(pool: &sqlx::PgPool, task: &str, seq: i64) -> anyhow::Result<()> {
    let v: Uuid = sqlx::query_scalar(
        "select verification_id from learner_checks where task = $1 order by created_at desc limit 1",
    )
    .bind(task)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "insert into log_entries (seq, prev, verification_id, attestation_sha256, entry_sha256)
         values ($1, '', $2, $3, $3)",
    )
    .bind(seq)
    .bind(v)
    .bind(format!("{seq:064}"))
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_certificate_leads_with_the_final_project_and_its_record() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for certificates");
        return Ok(());
    };
    let pool = &db.pool;
    let site = app_with(pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(PROJECT).expect("the project course"));
    })
    .await;
    let session = sign_in(pool, "ada").await?;
    let plan = "theorem two_le_four : 2 ≤ 4 := sorry\ntheorem sum_small : 1 + 1 = 2 := sorry";
    let project = "theorem two_le_four : 2 ≤ 4 := by decide\ntheorem sum_small : 1 + 1 = 2 := rfl";
    let both = [("two_le_four", "2 ≤ 4", 0), ("sum_small", "1 + 1 = 2", 1)];

    // The project before the plan does not count; then the plan, the project, the submission.
    let early = check(&site, pool, &session, "C.2.1", project, &both).await?;
    assert_eq!(early, "plan_changed");
    // The plan's first check ends in a fault, QED's own failure, as the worker settles one. It
    // is not the learner's first check: the next one is.
    let faulted = send(
        &site,
        &session,
        "C.1.1",
        "theorem two_le_four : 2 ≤ 4 := sorry",
    )
    .await?;
    sqlx::query(
        "update learner_checks set outcome = 'fault', settled_at = now(),
            detail = 'QED could not finish the check.' where id = $1",
    )
    .bind(faulted)
    .execute(pool)
    .await?;
    assert_eq!(
        check(&site, pool, &session, "C.1.1", plan, &both).await?,
        "solved"
    );
    let built = "theorem two_le_four : 2 ≤ 4 := by decide\n\ntheorem sum_small : 1 + 1 = 2 := rfl";
    let built_at = [("two_le_four", "2 ≤ 4", 0), ("sum_small", "1 + 1 = 2", 2)];
    assert_eq!(
        check(&site, pool, &session, "C.2.1", built, &built_at).await?,
        "solved"
    );
    let submitted =
        "theorem two_le_four : 2 ≤ 4 := by decide\n\n\ntheorem sum_small : 1 + 1 = 2 := rfl";
    let submitted_at = [("two_le_four", "2 ≤ 4", 0), ("sum_small", "1 + 1 = 2", 3)];
    assert_eq!(
        check(&site, pool, &session, "C.3.1", submitted, &submitted_at).await?,
        "solved"
    );
    log_entry(pool, "C.3.1", 41).await?;
    // A check still running when the certificate is issued has no outcome and does not count.
    send(
        &site,
        &session,
        "C.3.1",
        "theorem pending : True := trivial",
    )
    .await?;

    let issued = post(
        &site,
        &format!("{COURSE}/certificate"),
        &session,
        &[
            ("part", "course"),
            ("holder", "Ada Byron"),
            ("ai_use", "none"),
        ],
    )
    .await;
    assert!(issued.status.is_redirection(), "{}", issued.body);
    let at = issued.headers[header::LOCATION].to_str()?.to_string();
    let page = site.get(&at).await;
    assert_eq!(page.status, StatusCode::OK);
    let b = &page.body;

    // In order: the certificate, the final project, the record, the tasks.
    let cert = b.find("class=\"lr-cert\"").expect("the certificate");
    let project_at = b.find(">Final project</h2>").expect("the final project");
    let record_at = b.find(">Record</h2>").expect("the record");
    let tasks_at = b.find(">What QED checked</h2>").expect("the tasks");
    assert!(cert < project_at && project_at < record_at && record_at < tasks_at);

    // The project: titled by the plan's first theorem, each statement as Lean, and the check's
    // record with its run date, kernels, axioms and log entry.
    let today = chrono::Utc::now().format("%-d %b %Y").to_string();
    assert!(
        b.contains("<h3 class=\"lr-ptitle\"><code>two_le_four</code></h3>"),
        "{b}"
    );
    assert!(
        b.contains("aria-labelledby=\"lr-stmts\">theorem two_le_four : 2 ≤ 4\ntheorem sum_small : 1 + 1 = 2</pre>"),
        "{b}"
    );
    assert!(
        b.contains("Task C.3.1, solved. QED ran the check on <time datetime=\""),
        "{b}"
    );
    assert!(b.contains(&format!(">{today}</time>.")), "{b}");
    assert!(
        b.contains("<span class=\"strip lg\" role=\"img\" aria-label=\"Kernels: Lean default and nanoda accepted."),
        "{b}"
    );
    assert!(
        b.contains("Axioms: Lean&#39;s standard axioms only (propext)."),
        "{b}"
    );
    assert!(
        b.contains("<a href=\"/api/v1/log/entries/41\">entry 41</a>"),
        "{b}"
    );

    // The record: three facts, no judgement.
    assert!(b.contains(&format!("Worked on {today}")), "{b}");
    assert!(b.contains("4 checks run"), "{b}");
    assert!(
        b.contains("2 of 3 Lean tasks passed on the first check"),
        "{b}"
    );

    // The JSON form carries the same fields.
    let r = site.req("GET", &format!("{at}.json"), &[], None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()?
            .starts_with("application/json")
    );
    // Cached as the page is, so a revocation or a corrected name shows at once; never indexed.
    assert_eq!(r.headers[header::CACHE_CONTROL], "no-cache");
    assert_eq!(page.headers[header::CACHE_CONTROL], "no-cache");
    assert!(r.headers["x-robots-tag"].to_str()?.contains("noindex"));
    let j: Value = serde_json::from_str(&r.body)?;
    assert_eq!(j["id"], at.trim_start_matches("/certificates/"));
    assert_eq!(j["holder"], "Ada Byron");
    assert_eq!(j["record"]["checks"], 4);
    assert_eq!(j["record"]["first_check"], 2);
    assert_eq!(j["record"]["lean_tasks"], 3);
    assert!(j["record"]["worked_from"].as_str().is_some(), "{j}");
    assert!(j["record"]["worked_to"].as_str().is_some(), "{j}");
    assert_eq!(j["project"]["task"], "C.3.1");
    assert_eq!(j["project"]["title"], "two_le_four");
    assert_eq!(j["project"]["status"], "solved");
    assert_eq!(
        j["project"]["theorems"],
        json!([
            {"name": "two_le_four", "statement": "theorem two_le_four : 2 ≤ 4"},
            {"name": "sum_small", "statement": "theorem sum_small : 1 + 1 = 2"}
        ])
    );
    assert_eq!(j["project"]["axioms"], json!(["propext"]));
    assert_eq!(j["project"]["kernels"][0]["verdict"], "accepted");
    assert_eq!(j["project"]["log"]["seq"], 41);
    assert!(j["project"]["checked_at"].as_str().is_some(), "{j}");
    assert_eq!(j["tasks"].as_array().map(Vec::len), Some(3));

    // The record does not change after issue: another check adds nothing to it.
    check(
        &site,
        pool,
        &session,
        "C.1.1",
        "theorem extra : True := sorry",
        &[("extra", "True", 0)],
    )
    .await?;
    let again = site.get(&at).await.body;
    assert!(again.contains("4 checks run"), "{again}");
    let j: Value =
        serde_json::from_str(&site.req("GET", &format!("{at}.json"), &[], None).await.body)?;
    assert_eq!(j["record"]["checks"], 4);

    // An unknown certificate has no JSON form either.
    let none = site
        .req("GET", "/certificates/ZZZZ-ZZZZ.json", &[], None)
        .await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_certificate_from_before_the_record_still_renders() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for certificates");
        return Ok(());
    };
    let pool = &db.pool;
    let site = app_with(pool, |st| {
        st.course = Arc::new(qed_web::course::Course::parse(PROJECT).expect("the project course"));
    })
    .await;
    let account: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:emmy', 'Emmy')
         returning id",
    )
    .fetch_one(pool)
    .await?;
    // As `issue` wrote certificates before the record: the tasks, nothing more.
    sqlx::query(
        "insert into certificates (id, account_id, course, part, holder, solved, total, tasks,
                                   ai_use, toolchain)
         values ('C7K3M9P2', $1, 'lean-4-from-scratch', 'course', 'Emmy Noether', 3, 3, $2,
                 'some', 'leanprover/lean4:v4.36.0')",
    )
    .bind(account)
    .bind(json!([
        {"task": "C.1.1", "solved_at": "2026-12-10T10:00:00Z", "log_seq": 7},
        {"task": "C.2.1", "solved_at": "2026-12-11T10:00:00Z", "log_seq": 8},
        {"task": "C.3.1", "solved_at": "2026-12-12T10:00:00Z", "log_seq": 9}
    ]))
    .execute(pool)
    .await?;
    let page = site.get("/certificates/C7K3-M9P2").await;
    assert_eq!(page.status, StatusCode::OK);
    let b = &page.body;
    assert!(b.contains("Emmy Noether"));
    assert!(!b.contains(">Final project</h2>"), "{b}");
    assert!(!b.contains(">Record</h2>"), "{b}");
    assert!(b.contains(">What QED checked</h2>"));
    assert!(b.contains("<a href=\"/api/v1/log/entries/9\">log entry 9</a>"));
    // Each task links its own page, which opens it without JavaScript.
    assert!(b.contains(&format!("<a href=\"{COURSE}/C.3/1\">")), "{b}");
    assert!(!b.contains("#task-"), "{b}");
    let r = site
        .req("GET", "/certificates/C7K3-M9P2.json", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let j: Value = serde_json::from_str(&r.body)?;
    assert_eq!(j["record"], Value::Null);
    assert_eq!(j["project"], Value::Null);
    assert_eq!(j["tasks"][2]["task"], "C.3.1");
    assert_eq!(j["tasks"][2]["log"]["seq"], 9);
    db.drop().await;
    Ok(())
}
