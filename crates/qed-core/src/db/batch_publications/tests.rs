//! Publication against a real Postgres, through the roles the site and the worker use in
//! production: a private pass is published by a public copy of its verification and a log entry
//! that seals the publication, refusals say why, nothing private shows before publication or
//! changes with it, reported contributors become claimable identities, and a withdrawal changes no
//! evidence.

use std::collections::BTreeMap;

use qed_source::verification::{
    Batch, PublicSource, PublicationRequest as Request, WithdrawalRequest as Withdrawal,
};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::attestation::{InputFile, Subject};
use crate::db::registry::CandidateInput;
use crate::db::roles::as_role;
use crate::db::verification_batches::{self as batches, Grant};
use crate::run::{RunResult, StepKind, StepVerdict};

const STATEMENT: &str = "theorem main : True := sorry";
const PROOF: &str = "import Stmt\ntheorem solution : True := True.intro";
const REPO: &str = "https://github.com/lefttosolve2/open-math-agents";

fn commit() -> String {
    "4481251".to_string() + &"5".repeat(33)
}

fn batch_in(request_id: &str, keys: &[&str], environment: &str) -> Batch {
    let items: Vec<_> = keys.iter().map(|k| json!({
        "key": k, "environment": environment,
        "input": {"kind": "pair",
            "challenge": [{"module": "Stmt", "path": format!("statements/{k}.lean"), "text": STATEMENT}],
            "solution": {"path": format!("proofs/{k}.lean"), "text": PROOF},
            "comparison": {"kind": "statement", "module": "Stmt", "target": "main", "result": "solution", "polarity": "proof"}},
        "contributors": [{"provider": "github", "handle": "Alice"}, {"provider": "orcid", "handle": "0000-0002"}]
    })).collect();
    serde_json::from_value(
        json!({"schema": "qed.verification-batch/v1", "request_id": request_id, "items": items}),
    )
    .unwrap()
}

fn kernel(name: &str, family: &str, own: bool) -> crate::run::StepRecord {
    let mut step = crate::attestation::tests::sample().steps[0].clone();
    step.name = name.into();
    step.kind = StepKind::Kernel;
    step.counts = true;
    step.verdict = StepVerdict::Ok;
    step.outputs.insert("family".into(), json!(family));
    step.outputs.insert("own".into(), json!(own));
    step.outputs.insert("input".into(), json!("fresh"));
    step
}

/// A sealed pair attestation of `key`'s files, with two independent counted kernels.
fn attestation(
    run: Uuid,
    key: &str,
    source: &str,
    result: RunResult,
    polarity: &str,
) -> Attestation {
    let mut a = crate::attestation::tests::sample();
    a.environment.id = "test".into();
    a.run.run_id = run.to_string();
    let Subject::Pair(p) = &mut a.subject else {
        panic!("sample is a pair")
    };
    p.source = source.into();
    p.target = "main".into();
    p.target_module = "Stmt".into();
    p.inputs = vec![
        InputFile {
            role: "challenge".into(),
            module: "Stmt".into(),
            path: format!("statements/{key}.lean"),
            sha256: crate::sha256_hex(STATEMENT.as_bytes()),
            bytes: STATEMENT.len() as u64,
        },
        InputFile {
            role: "solution".into(),
            module: "QedSubmission".into(),
            path: format!("proofs/{key}.lean"),
            sha256: crate::sha256_hex(PROOF.as_bytes()),
            bytes: PROOF.len() as u64,
        },
    ];
    a.steps = vec![
        kernel("kernel:lean-4.36.0", "lean", true),
        kernel("kernel:nanoda", "nanoda", false),
    ];
    if result == RunResult::Fail {
        a.steps[1].verdict = StepVerdict::Rejected;
    }
    a.claim.result = result;
    a.claim.polarity = Some(polarity.into());
    a.claim.axioms = vec!["propext".into()];
    a.seal().unwrap()
}

/// The declaration a pair's run lists: its target, resting on `axioms`.
fn declaration(axioms: &[&str]) -> crate::db::record::DeclarationRow {
    crate::db::record::DeclarationRow {
        name: "QedSubmission.solution".into(),
        kind: "theorem".into(),
        module: Some("QedSubmission".into()),
        line: Some(2),
        type_text: "True".into(),
        type_sha256: "a".repeat(64),
        statement_sha256: "b".repeat(64),
        value_sha256: None,
        axioms: axioms.iter().map(|a| a.to_string()).collect(),
        docstring: None,
        uses: vec![],
        sorry_in_statement: false,
        sorry_in_proof: false,
        closure_sha256: None,
    }
}

/// Finish the private job of an item with a sealed run. Item `sorry`'s declaration rests on
/// `sorryAx`, though its claim names no such axiom. Item `reuse`'s run took a module from another
/// of the client's private runs (ADR 0023).
async fn finish_in(
    pool: &PgPool,
    candidate: Uuid,
    key: &str,
    result: RunResult,
    polarity: &str,
    environment: &str,
) {
    let reuse = key == "reuse";
    finish_with(pool, candidate, key, result, polarity, environment, reuse).await;
}

/// [`finish_in`], with a run that reused another private run's module when `reuse` says so.
async fn finish_with(
    pool: &PgPool,
    candidate: Uuid,
    key: &str,
    result: RunResult,
    polarity: &str,
    environment: &str,
    reuse: bool,
) {
    let job: Uuid =
        sqlx::query_scalar("select job_id from verification_batch_items where candidate_id = $1")
            .bind(candidate)
            .fetch_one(pool)
            .await
            .unwrap();
    let run = Uuid::new_v4();
    crate::db::runs::create_run(
        pool,
        run,
        Some(candidate),
        Some(job),
        "pair",
        "qed",
        environment,
    )
    .await
    .unwrap();
    let mut att = attestation(run, key, "verification-requests", result, polarity);
    att.environment.id = environment.into();
    if reuse {
        let (from, sha): (Uuid, String) = sqlx::query_as(
            "select id, attestation_sha256 from verifications where visibility = 'private' limit 1",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        att.steps[0]
            .outputs
            .insert(crate::module::REUSED_FROM.into(), json!(sha));
        att.steps[0].outputs.insert(
            crate::module::REUSED_VERIFICATION.into(),
            json!(from.to_string()),
        );
    }
    let att = att.seal().unwrap();
    let axioms: &[&str] = if key == "sorry" {
        &["sorryAx"]
    } else {
        &["propext"]
    };
    let mut tx = pool.begin().await.unwrap();
    crate::db::record::record(
        &mut tx,
        run,
        Some(CandidateInput::initial(candidate)),
        None,
        &att,
        &[declaration(axioms)],
        &[],
    )
    .await
    .unwrap();
    sqlx::query("update jobs set state = 'done', attempts = 1, updated_at = now() where id = $1")
        .bind(job)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

struct Setup {
    pool: PgPool,
    web: PgPool,
    worker: PgPool,
    token: String,
    other: String,
    batch: Uuid,
}

async fn setup() -> Option<Setup> {
    let pool = crate::db::testdb::pool().await?;
    sqlx::query(
        "insert into environments (id, toolchain) values ('test', 'leanprover/lean4:v4.36.0')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let web = as_role(&pool, "qed_web_access").await;
    let worker = as_role(&pool, "qed_worker_access").await;
    let mut tokens = Vec::new();
    for (n, digit) in ["a", "b"].iter().enumerate() {
        let owner: Uuid = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name) values ('agent', $1, $2) returning id",
        )
        .bind(format!("qed:observer-{n}"))
        .bind(format!("Observer {n}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        let token = format!("qedv_{}", digit.repeat(64));
        batches::issue(
            &worker,
            Grant {
                owner,
                environments: &["test".into()],
                items_per_hour: Some(100),
                in_flight: Some(100),
                bytes_per_hour: Some(1 << 20),
                by: "test",
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        tokens.push(token);
    }
    let keys = [
        "pass", "fail", "disproof", "running", "differs", "sorry", "reuse",
    ];
    let id = submitted(&pool, &web, &tokens[0], BATCH, &keys).await;
    let other = tokens.pop().unwrap();
    Some(Setup {
        pool,
        web,
        worker,
        token: tokens.pop().unwrap(),
        other,
        batch: id,
    })
}

const BATCH: &str = "2e5b7247-030f-435a-8b56-3641e59461b0";

/// A batch of `keys` submitted with `token`, each item finished as its key says.
async fn submitted(pool: &PgPool, web: &PgPool, token: &str, request: &str, keys: &[&str]) -> Uuid {
    submitted_in(pool, web, token, request, keys, "test").await
}

async fn submitted_in(
    pool: &PgPool,
    web: &PgPool,
    token: &str,
    request: &str,
    keys: &[&str],
    environment: &str,
) -> Uuid {
    let (id, _) = batches::submit(web, token, &batch_in(request, keys, environment))
        .await
        .unwrap();
    let status = batches::status(web, token, id).await.unwrap();
    for item in &status.items {
        let (result, polarity) = match item.key.as_str() {
            "running" => continue,
            "fail" => (RunResult::Fail, "proof"),
            "disproof" => (RunResult::Pass, "disproof"),
            _ => (RunResult::Pass, "proof"),
        };
        finish_in(pool, item.id, &item.key, result, polarity, environment).await;
    }
    id
}

fn request(items: Option<&[&str]>) -> Request {
    Request {
        source: PublicSource {
            repository: REPO.into(),
            commit: commit(),
        },
        items: items.map(|k| k.iter().map(|s| s.to_string()).collect()),
    }
}

async fn publication(s: &Setup, key: &str) -> Option<Publication> {
    batches::status(&s.web, &s.token, s.batch)
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|i| i.key == key)
        .and_then(|i| i.publication)
}

/// The repository's files at the commit: the right bytes for every item but `differs`.
fn files() -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    for key in [
        "pass", "fail", "disproof", "running", "differs", "sorry", "reuse", "second",
    ] {
        files.insert(
            format!("statements/{key}.lean"),
            crate::git::blob_id(STATEMENT.as_bytes()),
        );
        files.insert(
            format!("proofs/{key}.lean"),
            crate::git::blob_id(PROOF.as_bytes()),
        );
    }
    files.insert(
        "proofs/differs.lean".into(),
        crate::git::blob_id(b"theorem solution : True := by trivial"),
    );
    files
}

/// The check of the source of `commit` that its first `publish` job begins.
async fn begin(s: &Setup, commit: &str) -> (Uuid, Uuid) {
    let (id, job): (Uuid, Uuid) = sqlx::query_as(
        "select s.id, sj.job_id from publication_sources s
         join publication_source_jobs sj on sj.source_id = s.id
         where s.commit = $1 order by sj.created_at limit 1",
    )
    .bind(commit)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    sqlx::query("update jobs set state = 'running' where id = $1")
        .bind(job)
        .execute(&s.pool)
        .await
        .unwrap();
    let Begin::Check(check) = begin_check(&s.worker, id, job).await.unwrap() else {
        panic!("the check begins")
    };
    (id, check)
}

async fn confirm_source(s: &Setup) -> Source {
    let (id, check) = begin(s, &commit()).await;
    let files = files();
    assert!(
        confirm(
            &s.worker,
            id,
            check,
            &Confirmation {
                licence: "Apache-2.0",
                licence_path: "LICENSE",
                licence_blob: &crate::git::blob_id(b"Apache License Version 2.0"),
                licence_sha256: &crate::sha256_hex(b"Apache License Version 2.0"),
                notice: Some((
                    "NOTICE",
                    "Each proof is credited to the GitHub account in its header.",
                    &crate::git::blob_id(b"notice"),
                )),
                files: files.len() + 2,
                lean_files: &files,
            },
        )
        .await
        .unwrap()
    );
    source(&s.worker, id).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_pass_with_the_same_bytes_at_the_source_is_published_and_listed() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    // Nothing of the batch is public before publication.
    let public: i64 = sqlx::query_scalar(
        "select (select count(*) from candidates where visibility = 'public')
              + (select count(*) from theorems) + (select count(*) from verifications where visibility = 'public')",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(public, 0);
    assert_eq!(publication(&s, "pass").await, None);

    assert!(
        publish(
            &s.web,
            &s.token,
            s.batch,
            &request(Some(&["pass", "differs"]))
        )
        .await
        .unwrap()
    );
    // The same request again records nothing.
    assert!(
        !publish(&s.web, &s.token, s.batch, &request(Some(&["pass"])))
            .await
            .unwrap()
    );
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(
        (p.state.as_str(), p.repository.as_str()),
        ("checking_source", REPO)
    );
    let job: (String, String) =
        sqlx::query_as("select kind, cost_class from jobs where kind = 'publish'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(job, ("publish".into(), "S".into()));

    let source = confirm_source(&s).await;
    let private: (Uuid, Uuid, String, Value) = sqlx::query_as(
        "select v.id, r.id, v.attestation_sha256, to_jsonb(r.*) - 'updated_at'
         from verification_batch_items i join runs r on r.candidate_id = i.candidate_id
         join verifications v on v.id = r.verification_id
         where i.batch_id = $1 and i.client_key = 'pass'",
    )
    .bind(s.batch)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    let settled = settle(&s.worker, &source, 100).await.unwrap();
    assert_eq!(settled.get("published"), Some(&1));
    assert_eq!(settled.get("source_refused"), Some(&1));
    let refused = publication(&s, "differs").await.unwrap();
    assert_eq!(
        (refused.state.as_str(), refused.reason.as_deref()),
        ("source_refused", Some("file_differs"))
    );
    assert!(
        refused
            .message
            .starts_with("proofs/differs.lean has other bytes"),
        "{}",
        refused.message
    );

    // The public candidate sits in the repository's project, with the item's bytes, the source as
    // its origin, no owner and no job: nothing runs again.
    let (candidate, project, slug, payload, owner, state): (Uuid, Uuid, String, Value, Option<Uuid>, String) = sqlx::query_as(
        "select c.id, c.project_id, p.slug, c.payload, c.owner_id, c.state from candidates c join projects p on p.id = c.project_id
         where c.source_id = 'published-batches' and c.visibility = 'public'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(slug, "lefttosolve2.open-math-agents");
    assert_eq!((owner, state.as_str()), (None, "verified"));
    assert_eq!(
        payload["spec"]["origin"],
        json!({"repo": REPO, "commit": commit()})
    );
    assert_eq!(payload["spec"]["solution"]["text"], PROOF);
    assert_eq!(payload["environment"], "test");
    let licence: Option<String> = sqlx::query_scalar("select licence from projects where id = $1")
        .bind(project)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(licence.as_deref(), Some("Apache-2.0"));
    let verify_jobs: i64 = sqlx::query_scalar("select count(*) from jobs where kind = 'verify'")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(verify_jobs, 7, "no job beyond the batch's own");

    // The public verification carries the private attestation; the private rows are as they were.
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(p.state, "published", "{}", p.message);
    assert_eq!(
        p.theorem.as_deref(),
        Some("/lefttosolve2/open-math-agents/main")
    );
    assert_eq!(
        p.project_address.as_deref(),
        Some("lefttosolve2/open-math-agents")
    );
    assert_eq!(p.licence.as_deref(), Some("Apache-2.0"));
    let public = p.verification_id.unwrap();
    let (sha, visibility, run_id, of): (String, String, Option<Uuid>, Option<Uuid>) = sqlx::query_as(
        "select attestation_sha256, visibility, run_id, candidate_id from verifications where id = $1",
    )
    .bind(public)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        (sha.as_str(), visibility.as_str(), run_id, of),
        (
            private.2.as_str(),
            "public",
            Some(private.1),
            Some(candidate)
        )
    );
    let still: (Uuid, Uuid, String, Value) = sqlx::query_as(
        "select v.id, r.id, v.attestation_sha256, to_jsonb(r.*) - 'updated_at'
         from runs r join verifications v on v.id = r.verification_id where r.id = $1",
    )
    .bind(private.1)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        still, private,
        "the private run and verification are untouched"
    );
    let private_visibility: String =
        sqlx::query_scalar("select visibility from verifications where id = $1")
            .bind(private.0)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(private_visibility, "private");

    // The log seals the publication: its record names the attestation, the repository, the
    // commit and each file, and hashes to the entry.
    let (record, record_sha, sealed): (Value, String, String) = sqlx::query_as(
        "select p.record, p.record_sha256, e.attestation_sha256 from publication_records p
         join log_entries e on e.verification_id = p.verification_id where p.verification_id = $1",
    )
    .bind(public)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(sealed, record_sha);
    let record: rules::PublicationRecord = serde_json::from_value(record).unwrap();
    assert_eq!(record.sha256().unwrap(), record_sha);
    assert_eq!(record.attestation_sha256, private.2);
    assert_eq!(
        (record.repository.as_str(), record.commit.as_str()),
        (REPO, commit().as_str())
    );
    assert_eq!(
        record
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.blob.clone()))
            .collect::<Vec<_>>(),
        [
            (
                "statements/pass.lean",
                crate::git::blob_id(STATEMENT.as_bytes())
            ),
            ("proofs/pass.lean", crate::git::blob_id(PROOF.as_bytes())),
        ]
    );
    assert_eq!(record.licence.spdx, "Apache-2.0");
    assert_eq!(record.notice.unwrap().blob, crate::git::blob_id(b"notice"));
    assert_eq!(
        record_of(&s.pool, public).await.unwrap().map(|r| r.1),
        Some(record_sha.clone())
    );
    crate::db::record::check_log(&s.pool).await.unwrap();
    // The public verification's steps are the private run's, so their logs are served.
    let carried = attestation(
        private.1,
        "pass",
        "verification-requests",
        RunResult::Pass,
        "proof",
    );
    for step in &carried.steps {
        crate::db::runs::step_finished(&s.pool, private.1, step)
            .await
            .unwrap();
    }
    let steps = crate::read::runs::steps(&s.pool, public, &serde_json::to_value(&carried).unwrap())
        .await
        .unwrap();
    assert!(!steps.is_empty());
    assert!(
        steps.iter().all(|st| st.run == Some(private.1)),
        "{steps:?}"
    );
    // The backup's walk of the log reads the publication's entry as the private run's objects.
    let (seq, digest): (i64, String) =
        sqlx::query_as("select seq, entry_sha256 from log_entries order by seq desc limit 1")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    let head = crate::log::LogSigner::generate().sign_head(seq as u64, &digest);
    let mut connection = s.pool.acquire().await.unwrap();
    let objects = crate::db::backup::blob_hashes(&mut connection, &head, 100)
        .await
        .unwrap();
    let private_attestation: Attestation = serde_json::from_value(
        sqlx::query_scalar("select attestation from verifications where id = $1")
            .bind(private.0)
            .fetch_one(&s.pool)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(objects.contains(&crate::sha256_hex(
        &private_attestation.canonical_bytes().unwrap()
    )));
    drop(connection);
    let shown = confirmed_source(&s.pool, candidate).await.unwrap().unwrap();
    assert_eq!(shown.notice_path.as_deref(), Some("NOTICE"));

    // An item whose declaration rests on sorryAx lists nothing: its publication is taken back
    // whole, and it says why.
    let sorry = publication(&s, "sorry").await;
    assert_eq!(sorry, None, "not requested yet");
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["sorry"])))
            .await
            .unwrap()
    );
    assert_eq!(
        settle(&s.worker, &source, 100)
            .await
            .unwrap()
            .get("not_listable"),
        Some(&1)
    );
    let sorry = publication(&s, "sorry").await.unwrap();
    assert_eq!(
        (sorry.state.as_str(), sorry.reason.as_deref()),
        ("not_listable", Some("incomplete"))
    );
    let counts: (i64, i64) = sqlx::query_as(
        "select (select count(*) from candidates where visibility = 'public'),
                (select count(*) from verifications where visibility = 'public')",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1));

    // A refused item may be asked again from another source; the refused source again is a
    // repeat.
    assert!(
        !publish(&s.web, &s.token, s.batch, &request(Some(&["differs"])))
            .await
            .unwrap()
    );
    let mut elsewhere = request(Some(&["differs"]));
    elsewhere.source.commit = "e".repeat(40);
    assert!(
        publish(&s.web, &s.token, s.batch, &elsewhere)
            .await
            .unwrap()
    );
    let again = publication(&s, "differs").await.unwrap();
    assert_eq!(
        (again.state.as_str(), again.commit.as_str()),
        ("checking_source", "e".repeat(40).as_str())
    );

    // Reported contributors: an unclaimed GitHub identity, and text for another provider. The
    // client is only the reporter.
    let mut credit = credits(&s.pool, candidate).await.unwrap();
    credit.sort_by(|a, b| a.provider.cmp(&b.provider));
    assert_eq!(credit.len(), 2);
    assert_eq!(
        (credit[0].provider.as_str(), credit[0].handle.as_str()),
        ("github", "alice")
    );
    assert_eq!(credit[0].claimed_by, None);
    assert_eq!(credit[0].reported_by, ["Observer 0"]);
    let github: (String, String) =
        sqlx::query_as("select kind, display_name from identities where handle = 'github:alice'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(github, ("person".into(), "Alice".into()));
    let owned: i64 = sqlx::query_scalar(
        "select (select count(*) from projects where owner_id is not null)
              + (select count(*) from reported_identity_claims)",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(owned, 0, "publication grants nobody ownership");

    // When Alice signs in with GitHub, under any letter case, her account claims the identity.
    let account: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:alice-a', 'Alice A') returning id",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        claim_reported(&s.web, account, "583231", "ALICE")
            .await
            .unwrap(),
        1
    );
    let thief: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:later', 'Later') returning id",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        claim_reported(&s.web, thief, "999", "alice").await.unwrap(),
        0,
        "a claim stays"
    );
    let claimed = credits(&s.pool, candidate).await.unwrap();
    assert!(
        claimed
            .iter()
            .any(|c| c.claimed_by.as_deref() == Some("alice-a"))
    );
    // A new account made from a GitHub sign-in claims its login's credit as the sign-in links it.
    sqlx::query("insert into identities (kind, handle, display_name) values ('person', 'github:bob', 'Bob')")
        .execute(&s.pool)
        .await
        .unwrap();
    let bob: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:bob', 'Bob') returning id",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    let mut tx = s.web.begin().await.unwrap();
    let proof = crate::db::signin::Proof {
        provider: Some("github".into()),
        subject: Some("4242".into()),
        login: Some("Bob".into()),
        ..Default::default()
    };
    crate::db::signin::link(&mut tx, bob, &proof).await.unwrap();
    tx.commit().await.unwrap();
    let by: Uuid = sqlx::query_scalar(
        "select c.account_id from reported_identity_claims c join identities i on i.id = c.identity_id
         where i.handle = 'github:bob'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(by, bob);

    // Another client publishes the same files at the same source: it shares the candidate and its
    // public verification, and is credited as a second reporter of the same contributor.
    let other_batch = submitted(
        &s.pool,
        &s.web,
        &s.other,
        "6b1d0f43-6a43-4f0e-9a55-1c3f1d2b9e01",
        &["pass"],
    )
    .await;
    assert!(
        publish(&s.web, &s.other, other_batch, &request(None))
            .await
            .unwrap()
    );
    assert_eq!(
        settle(&s.worker, &source, 100)
            .await
            .unwrap()
            .get("published"),
        Some(&1)
    );
    let shared: Option<Uuid> =
        sqlx::query_scalar("select verification_id from batch_publications where batch_id = $1")
            .bind(other_batch)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(shared, Some(public));
    let alice = credits(&s.pool, candidate)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.handle == "alice")
        .unwrap();
    assert_eq!(alice.reported_by, ["Observer 0", "Observer 1"]);

    // A withdrawal by one client leaves the theorem the other still publishes; the last one
    // hides the theorem and the source text. No evidence changes.
    let before: Vec<(Uuid, String, String)> =
        sqlx::query_as("select id, attestation_sha256, result from verifications order by id")
            .fetch_all(&s.pool)
            .await
            .unwrap();
    let w = Withdrawal {
        items: vec!["pass".into()],
        reason: "The author asked for removal.".into(),
    };
    assert!(withdraw(&s.web, &s.token, s.batch, &w).await.unwrap());
    assert!(
        !withdraw(&s.web, &s.token, s.batch, &w).await.unwrap(),
        "a repeat records nothing"
    );
    assert_eq!(publication(&s, "pass").await.unwrap().state, "withdrawing");
    assert_eq!(apply_withdrawals(&s.worker, source.id).await.unwrap(), 1);
    assert_eq!(publication(&s, "pass").await.unwrap().state, "withdrawn");
    let listed = |pool: PgPool| async move {
        sqlx::query_scalar::<_, String>(
            "select t.visibility from theorems t join candidates c on c.project_id = t.project_id where c.id = $1",
        )
        .bind(candidate)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(listed(s.pool.clone()).await, "public");
    assert!(withdraw(&s.web, &s.other, other_batch, &w).await.unwrap());
    assert_eq!(apply_withdrawals(&s.worker, source.id).await.unwrap(), 1);
    let (visibility, state, text): (String, String, Value) = sqlx::query_as(
        "select t.visibility, c.state, c.payload->'spec'->'solution'->'text' from theorems t, candidates c where c.id = $1",
    )
    .bind(candidate)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        (visibility.as_str(), state.as_str(), text),
        ("private", "skipped", json!(""))
    );
    let after: Vec<(Uuid, String, String)> =
        sqlx::query_as("select id, attestation_sha256, result from verifications order by id")
            .fetch_all(&s.pool)
            .await
            .unwrap();
    assert_eq!(before, after);
    crate::db::record::check_log(&s.pool).await.unwrap();

    // A withdrawn file is never published again.
    let third = submitted(
        &s.pool,
        &s.web,
        &s.other,
        "0c5e0a4e-58a4-4d43-a2b8-7a5f1f3e2c11",
        &["pass"],
    )
    .await;
    assert!(
        publish(&s.web, &s.other, third, &request(None))
            .await
            .unwrap()
    );
    settle(&s.worker, &source, 100).await.unwrap();
    let state: (String, Option<String>) =
        sqlx::query_as("select state, reason from batch_publications where batch_id = $1")
            .bind(third)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(state, ("not_listable".into(), Some("withdrawn".into())));
    assert_eq!(listed(s.pool.clone()).await, "private");

    // Another proof of the withdrawn theorem's target, in another file of the same repository,
    // is not listed either, and says why.
    let fourth = submitted(
        &s.pool,
        &s.web,
        &s.other,
        "1d6f6a51-3c55-4f8e-9a3e-7b2b5c9d4e21",
        &["second"],
    )
    .await;
    assert!(
        publish(&s.web, &s.other, fourth, &request(None))
            .await
            .unwrap()
    );
    settle(&s.worker, &source, 100).await.unwrap();
    let state: (String, Option<String>) =
        sqlx::query_as("select state, reason from batch_publications where batch_id = $1")
            .bind(fourth)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(state, ("not_listable".into(), Some("withdrawn".into())));
    assert_eq!(listed(s.pool.clone()).await, "private");
}

/// A published item's listing is taken back by a rejected re-check of its public candidate, as
/// any listing is (ADR 0045, section 4).
#[tokio::test]
async fn a_rejected_recheck_takes_a_published_listing_back() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["pass"])))
            .await
            .unwrap()
    );
    let source = confirm_source(&s).await;
    assert_eq!(
        settle(&s.worker, &source, 100)
            .await
            .unwrap()
            .get("published"),
        Some(&1)
    );
    let (candidate, project, generation, spec): (Uuid, Uuid, i64, Value) = sqlx::query_as(
        "select id, project_id, input_generation, payload->'spec' from candidates
         where source_id = 'published-batches'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    // The daily sample runs the candidate's own spec in its environment; a counted kernel
    // rejects it.
    let run = Uuid::new_v4();
    crate::db::runs::create_run(&s.pool, run, Some(candidate), None, "pair", "qed", "test")
        .await
        .unwrap();
    let mut rejected = attestation(run, "pass", rules::SOURCE, RunResult::Fail, "proof");
    let Subject::Pair(p) = &mut rejected.subject else {
        panic!("a pair")
    };
    p.external_id = spec["external_id"].as_str().unwrap().into();
    p.origin = serde_json::from_value(spec["origin"].clone()).unwrap();
    let rejected = rejected.seal().unwrap();
    let mut tx = s.pool.begin().await.unwrap();
    crate::db::record::record(
        &mut tx,
        run,
        Some(CandidateInput {
            id: candidate,
            generation,
        }),
        Some(project),
        &rejected,
        &[declaration(&["propext"])],
        &[],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let status: String = sqlx::query_scalar("select status from theorems where project_id = $1")
        .bind(project)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(status, "failed");
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(
        (p.state.as_str(), p.reason.as_deref()),
        ("not_listed", Some("failed"))
    );
}

/// The worker rechecks the exact private attempt even if the request was already accepted.
#[tokio::test]
async fn settlement_rejects_damaged_evidence_without_blocking_a_valid_pass() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let batch = batch_in(
        &Uuid::new_v4().to_string(),
        &["pass", "fail", "disproof", "second", "running"],
        "test",
    );
    let (id, _) = batches::submit(&s.web, &s.token, &batch).await.unwrap();
    for item in batches::status(&s.web, &s.token, id).await.unwrap().items {
        finish_in(
            &s.pool,
            item.id,
            &item.key,
            RunResult::Pass,
            "proof",
            "test",
        )
        .await;
        if item.key == "running" {
            // Damage only the latest attempt below. An older pass must not rescue it.
            finish_in(
                &s.pool,
                item.id,
                &item.key,
                RunResult::Pass,
                "proof",
                "test",
            )
            .await;
        }
    }
    assert!(publish(&s.web, &s.token, id, &request(None)).await.unwrap());
    let source = confirm_source(&s).await;
    for item in batches::status(&s.web, &s.token, id).await.unwrap().items {
        let damage = match item.key.as_str() {
            "pass" => continue,
            "fail" => {
                "update verifications set attestation = jsonb_set(attestation, '{extra}', 'true') where id = $1"
            }
            "disproof" => "update log_entries set prev = repeat('a',64) where verification_id = $1",
            "second" => {
                "update verifications set attestation_sha256 = repeat('a',64) where id = $1"
            }
            "running" => "update verifications set run_id = null where id = $1",
            _ => unreachable!(),
        };
        let changed = sqlx::query(damage)
            .bind(item.verification_id.unwrap())
            .execute(&s.pool)
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    }
    let settled = settle(&s.worker, &source, 10).await.unwrap();
    assert_eq!(settled.get("published"), Some(&1));
    assert_eq!(settled.get("not_listable"), Some(&4));
    for item in batches::status(&s.web, &s.token, id).await.unwrap().items {
        let publication = item.publication.unwrap();
        if item.key == "pass" {
            assert_eq!(publication.state, "published");
        } else {
            assert_eq!(publication.state, "not_listable");
            assert_eq!(publication.reason.as_deref(), Some("not_passed"));
            assert!(publication.verification_id.is_none());
        }
    }
}

/// A withdrawal that arrives while a settle publishes the item waits for it, and takes the
/// theorem off the site once it is published.
#[tokio::test]
async fn a_withdrawal_during_a_settle_is_applied_to_what_it_published() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["pass"])))
            .await
            .unwrap()
    );
    let source = confirm_source(&s).await;
    // A settle that has taken the item and publishes it, not yet committed.
    let mut tx = s.worker.begin().await.unwrap();
    let mut pending = pending_items(&mut tx, source.id, 1).await.unwrap();
    assert_eq!(pending.len(), 1);
    let (item, attempt) = pending.pop().unwrap();
    assert_eq!(
        settle_one(&mut tx, &source, &item, attempt).await.unwrap(),
        "published"
    );
    let w = Withdrawal {
        items: vec!["pass".into()],
        reason: "The author asked for removal.".into(),
    };
    assert!(withdraw(&s.web, &s.token, s.batch, &w).await.unwrap());
    let worker = s.worker.clone();
    let applying = tokio::spawn(async move { apply_withdrawals(&worker, source.id).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    tx.commit().await.unwrap();
    assert_eq!(applying.await.unwrap().unwrap(), 1);
    let visibility: String = sqlx::query_scalar(
        "select t.visibility from theorems t join candidates c on c.project_id = t.project_id
         where c.source_id = 'published-batches'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(visibility, "private");
    assert_eq!(publication(&s, "pass").await.unwrap().state, "withdrawn");
}

/// A run that reused a module another private run compiled names that run; a public record never
/// does (ADR 0023), so QED does not publish it.
#[tokio::test]
async fn an_item_whose_run_reused_a_private_module_is_not_published() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["reuse"])))
            .await
            .unwrap()
    );
    let source = confirm_source(&s).await;
    assert_eq!(
        settle(&s.worker, &source, 100)
            .await
            .unwrap()
            .get("not_listable"),
        Some(&1)
    );
    let p = publication(&s, "reuse").await.unwrap();
    assert_eq!(
        (p.state.as_str(), p.reason.as_deref()),
        ("not_listable", Some("private_module_reused"))
    );
    let public: i64 =
        sqlx::query_scalar("select count(*) from verifications where visibility = 'public'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(public, 0);
}

/// An item whose files another item already published at the same source shares that publication
/// and adds its credit, whatever its own run reused: it records nothing of its own run.
#[tokio::test]
async fn an_item_that_shares_a_publication_adds_its_credit_whatever_its_run_reused() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["pass"])))
            .await
            .unwrap()
    );
    let source = confirm_source(&s).await;
    assert_eq!(
        settle(&s.worker, &source, 100)
            .await
            .unwrap()
            .get("published"),
        Some(&1)
    );
    // Another client's run of the same files reused a module of a private run.
    let (other, _) = batches::submit(
        &s.web,
        &s.other,
        &batch_in("0c4f3b2a-1d9e-4f8a-b7c6-5e4d3c2b1a09", &["pass"], "test"),
    )
    .await
    .unwrap();
    let item = batches::status(&s.web, &s.other, other)
        .await
        .unwrap()
        .items[0]
        .id;
    finish_with(
        &s.pool,
        item,
        "pass",
        RunResult::Pass,
        "proof",
        "test",
        true,
    )
    .await;
    assert!(
        publish(&s.web, &s.other, other, &request(None))
            .await
            .unwrap()
    );
    assert_eq!(
        settle(&s.worker, &source, 100)
            .await
            .unwrap()
            .get("published"),
        Some(&1)
    );
    let shared: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "select candidate_id, verification_id from batch_publications where state = 'published'
         order by batch_id = $1",
    )
    .bind(other)
    .fetch_all(&s.pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(c, v): (Option<Uuid>, Option<Uuid>)| (c.unwrap(), v))
    .collect();
    assert_eq!(shared.len(), 2);
    assert_eq!(shared[0], shared[1]);
    let public: i64 =
        sqlx::query_scalar("select count(*) from verifications where visibility = 'public'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(public, 1);
    let alice = credits(&s.pool, shared[0].0)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.handle == "alice")
        .unwrap();
    assert_eq!(alice.reported_by.len(), 2);
}

/// The site may request a publication; it may not write what the worker decides: a confirmed
/// source, a published item or its public verification.
#[tokio::test]
async fn the_site_cannot_write_what_the_worker_decides() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let denied = |sql: &'static str| {
        let web = s.web.clone();
        async move {
            match sqlx::query(sql).execute(&web).await {
                Err(sqlx::Error::Database(e)) => e.code().map(|c| c.to_string()),
                other => panic!("{sql}: {other:?}"),
            }
        }
    };
    assert_eq!(
        denied(
            "insert into publication_sources (repository, repo_key, commit, state, licence)
             values ('https://github.com/o/r', 'github.com/o/r', repeat('a', 40), 'confirmed', 'MIT')"
        )
        .await
        .as_deref(),
        Some("42501")
    );
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["pass"])))
            .await
            .unwrap()
    );
    assert_eq!(
        denied(
            "insert into batch_publications (batch_id, ordinal, source_id, state, verification_id)
             select batch_id, 2, source_id, 'published', (select id from verifications limit 1)
             from batch_publications limit 1"
        )
        .await
        .as_deref(),
        Some("42501")
    );
}

#[tokio::test]
async fn items_that_did_not_pass_as_requested_are_refused_and_nothing_is_recorded() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    for (key, why) in [
        ("fail", "failed its verification"),
        ("disproof", "another polarity"),
        ("running", "has not finished"),
    ] {
        match publish(&s.web, &s.token, s.batch, &request(Some(&["pass", key]))).await {
            Err(Error::NotEligible(k, m)) => assert!(k == key && m.contains(why), "{k}: {m}"),
            other => panic!("{key}: {other:?}"),
        }
    }
    let recorded: i64 = sqlx::query_scalar("select count(*) from batch_publications")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(recorded, 0, "a refused request records nothing");
    assert!(matches!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["nope"]))).await,
        Err(Error::Invalid(_))
    ));
    // Another client cannot publish, or read, this batch.
    assert!(matches!(
        publish(&s.web, &s.other, s.batch, &request(None)).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        publish(&s.web, "qedv_invalid", s.batch, &request(None)).await,
        Err(Error::Unauthorized)
    ));
    // Without items: every eligible item, then a repeat records nothing.
    assert!(
        publish(&s.web, &s.token, s.batch, &request(None))
            .await
            .unwrap()
    );
    let recorded: Vec<i32> =
        sqlx::query_scalar("select ordinal from batch_publications order by ordinal")
            .fetch_all(&s.pool)
            .await
            .unwrap();
    assert_eq!(recorded, vec![0, 4, 5, 6]);
    assert!(
        !publish(&s.web, &s.token, s.batch, &request(None))
            .await
            .unwrap()
    );
    // One item, one source.
    let mut elsewhere = request(Some(&["pass"]));
    elsewhere.source.commit = "f".repeat(40);
    assert!(matches!(
        publish(&s.web, &s.token, s.batch, &elsewhere).await,
        Err(Error::SourceConflict(k, _)) if k == "pass"
    ));
    assert!(matches!(
        withdraw(&s.web, &s.token, s.batch, &Withdrawal { items: vec!["fail".into()], reason: "r".into() }).await,
        Err(Error::NotPublished(k)) if k == "fail"
    ));
    // Nothing public came of it.
    let public: i64 =
        sqlx::query_scalar("select count(*) from candidates where visibility = 'public'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(public, 0);
}

#[tokio::test]
async fn publication_and_withdrawal_follow_the_current_environment_grant() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = batches::owner(&s.web, &s.token).await.unwrap();
    sqlx::query(
        "insert into environments (id, toolchain) values ('other', 'leanprover/lean4:v4.36.0')",
    )
    .execute(&s.pool)
    .await
    .unwrap();
    sqlx::query(
        "update verification_clients set environments = array['test', 'other'] where owner_id = $1",
    )
    .bind(owner)
    .execute(&s.pool)
    .await
    .unwrap();
    let mut batch = batch_in(
        &Uuid::new_v4().to_string(),
        &["visible", "hidden", "prior"],
        "test",
    );
    batch.items[0].environment = "other".into();
    let (id, _) = batches::submit(&s.web, &s.token, &batch).await.unwrap();
    for item in batches::status(&s.web, &s.token, id).await.unwrap().items {
        finish_in(
            &s.pool,
            item.id,
            &item.key,
            RunResult::Pass,
            "proof",
            &item.environment,
        )
        .await;
    }
    assert!(
        publish(&s.web, &s.token, id, &request(Some(&["prior"])))
            .await
            .unwrap()
    );
    sqlx::query(
        "update verification_clients set environments = array['other'] where owner_id = $1",
    )
    .bind(owner)
    .execute(&s.pool)
    .await
    .unwrap();

    // The original batch is entirely hidden. The new one still has one visible item.
    assert!(matches!(
        publish(&s.web, &s.token, s.batch, &request(None)).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        publish(&s.web, &s.token, id, &request(Some(&["visible", "hidden"]))).await,
        Err(Error::Invalid(_))
    ));
    assert!(publish(&s.web, &s.token, id, &request(None)).await.unwrap());
    let published: Vec<i32> =
        sqlx::query_scalar("select ordinal from batch_publications order by ordinal")
            .fetch_all(&s.pool)
            .await
            .unwrap();
    assert_eq!(published, vec![0, 2]);

    // No part of a mixed withdrawal is applied, even if the hidden item was published earlier.
    let mut withdrawal = Withdrawal {
        items: vec!["visible".into(), "prior".into()],
        reason: "Source request".into(),
    };
    assert!(matches!(
        withdraw(&s.web, &s.token, id, &withdrawal).await,
        Err(Error::Invalid(_))
    ));
    withdrawal.items.truncate(1);
    assert!(withdraw(&s.web, &s.token, id, &withdrawal).await.unwrap());
    let withdrawn: Vec<i32> = sqlx::query_scalar("select ordinal from publication_withdrawals")
        .fetch_all(&s.pool)
        .await
        .unwrap();
    assert_eq!(withdrawn, vec![0]);
}

#[tokio::test]
async fn a_refused_source_refuses_its_items_and_a_failed_check_can_be_asked_again() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["pass"])))
            .await
            .unwrap()
    );
    // The check's job gave up: the item says so, and asking again queues another.
    sqlx::query("update jobs set state = 'failed' where kind = 'publish'")
        .execute(&s.pool)
        .await
        .unwrap();
    assert_eq!(
        publication(&s, "pass").await.unwrap().state,
        "source_unavailable"
    );
    assert!(
        !publish(&s.web, &s.token, s.batch, &request(Some(&["pass"])))
            .await
            .unwrap()
    );
    assert_eq!(
        publication(&s, "pass").await.unwrap().state,
        "checking_source"
    );
    let (id, check) = begin(&s, &commit()).await;
    // One job checks a source at a time.
    let other: Uuid = sqlx::query_scalar(
        "select job_id from publication_source_jobs order by created_at desc limit 1",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        begin_check(&s.worker, id, other).await.unwrap(),
        Begin::Busy
    );
    assert!(
        refuse(
            &s.worker,
            id,
            check,
            "licence_unrecognised",
            "QED does not recognise the licence in LICENSE"
        )
        .await
        .unwrap()
    );
    // The refusal reaches the item at once, and a second attempt records nothing.
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(
        (p.state.as_str(), p.reason.as_deref()),
        ("source_refused", Some("licence_unrecognised"))
    );
    assert_eq!(
        p.message,
        "QED does not recognise the licence in LICENSE. Publish it from a repository and commit that hold the item's files."
    );
    assert_eq!(
        begin_check(&s.worker, id, other).await.unwrap(),
        Begin::Settled
    );
    assert!(!refuse(&s.worker, id, check, "x", "y").await.unwrap());
    // An item that waits for a refused source, as one inserted while the refusal ran would, is
    // refused when the source is settled.
    sqlx::query("insert into batch_publications (batch_id, ordinal, source_id) values ($1, 2, $2)")
        .bind(s.batch)
        .bind(id)
        .execute(&s.pool)
        .await
        .unwrap();
    let refused_source = source(&s.worker, id).await.unwrap().unwrap();
    assert_eq!(
        settle(&s.worker, &refused_source, 100)
            .await
            .unwrap()
            .get("source_refused"),
        Some(&1)
    );
    // A new item from the refused source is refused at once, with no job.
    let jobs = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>("select count(*) from jobs where kind = 'publish'")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let before = jobs(s.pool.clone()).await;
    assert!(
        publish(&s.web, &s.token, s.batch, &request(Some(&["differs"])))
            .await
            .unwrap()
    );
    assert_eq!(jobs(s.pool.clone()).await, before);
    assert_eq!(
        publication(&s, "differs").await.unwrap().reason.as_deref(),
        Some("licence_unrecognised")
    );
    // A source refused because the repository could not be read is checked again when a client
    // asks again: the repository may be public now.
    let mut gone = request(Some(&["pass"]));
    gone.source.commit = "9".repeat(40);
    assert!(publish(&s.web, &s.token, s.batch, &gone).await.unwrap());
    let (gone_id, gone_check) = begin(&s, &"9".repeat(40)).await;
    assert!(
        refuse(
            &s.worker,
            gone_id,
            gone_check,
            "repository_not_found",
            "QED cannot read the repository: it does not exist or is not public"
        )
        .await
        .unwrap()
    );
    let gone_jobs = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from publication_source_jobs where source_id = $1",
        )
        .bind(gone_id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let before = gone_jobs(s.pool.clone()).await;
    let mut again = request(Some(&["sorry"]));
    again.source.commit = "9".repeat(40);
    assert!(publish(&s.web, &s.token, s.batch, &again).await.unwrap());
    assert_eq!(
        publication(&s, "sorry").await.unwrap().state,
        "checking_source"
    );
    assert_eq!(gone_jobs(s.pool.clone()).await, before + 1);
    let job: Uuid = sqlx::query_scalar(
        "select job_id from publication_source_jobs where source_id = $1 order by created_at desc limit 1",
    )
    .bind(gone_id)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    // The job that refused it has ended.
    sqlx::query(
        "update jobs set state = case when id = $2 then 'running' else 'done' end
         where id in (select job_id from publication_source_jobs where source_id = $1)",
    )
    .bind(gone_id)
    .bind(job)
    .execute(&s.pool)
    .await
    .unwrap();
    assert!(matches!(
        begin_check(&s.worker, gone_id, job).await.unwrap(),
        Begin::Check(_)
    ));
    // Both may be asked again from another source.
    let mut elsewhere = request(Some(&["pass", "differs"]));
    elsewhere.source.commit = "e".repeat(40);
    assert!(
        publish(&s.web, &s.token, s.batch, &elsewhere)
            .await
            .unwrap()
    );
    assert_eq!(
        publication(&s, "pass").await.unwrap().state,
        "checking_source"
    );
    let public: i64 =
        sqlx::query_scalar("select count(*) from candidates where visibility = 'public'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(public, 0);
}

/// An item refused because GitHub did not show the repository or commit is checked again when its
/// client asks for it again at that source. One refused for the source's own files is not, and one
/// published meanwhile from another source stays as it is.
#[tokio::test]
async fn an_item_refused_for_what_github_showed_is_checked_again_when_asked_again() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let at = |keys: &[&str], c: char| {
        let mut r = request(Some(keys));
        r.source.commit = c.to_string().repeat(40);
        r
    };
    let jobs = |pool: PgPool, commit: String| async move {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from publication_source_jobs sj join publication_sources s on s.id = sj.source_id
             where s.commit = $1",
        )
        .bind(commit)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    // Both items are refused at the source GitHub did not show, `differs` for good at another.
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["pass", "sorry"], '9'))
            .await
            .unwrap()
    );
    let (gone, check) = begin(&s, &"9".repeat(40)).await;
    let not_found = "QED cannot read the repository: it does not exist or is not public";
    assert!(
        refuse(&s.worker, gone, check, "repository_not_found", not_found)
            .await
            .unwrap()
    );
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["differs"], '8'))
            .await
            .unwrap()
    );
    let (other, check) = begin(&s, &"8".repeat(40)).await;
    let unknown = "QED does not recognise the licence in LICENSE";
    assert!(
        refuse(&s.worker, other, check, "licence_unrecognised", unknown)
            .await
            .unwrap()
    );
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(
        (p.state.as_str(), p.reason.as_deref()),
        ("source_refused", Some("repository_not_found"))
    );
    // `sorry` is published from another source meanwhile.
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["sorry"], 'e'))
            .await
            .unwrap()
    );
    // Asking again for all three records `pass` again and queues one job for its source.
    let before = jobs(s.pool.clone(), "9".repeat(40)).await;
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["pass", "sorry"], '9'))
            .await
            .unwrap()
    );
    assert!(
        !publish(&s.web, &s.token, s.batch, &at(&["differs"], '8'))
            .await
            .unwrap()
    );
    assert_eq!(jobs(s.pool.clone(), "9".repeat(40)).await, before + 1);
    assert_eq!(jobs(s.pool.clone(), "8".repeat(40)).await, 1);
    // The source's next job checks it again, with `pass` and not `sorry`.
    let job: Uuid = sqlx::query_scalar(
        "select job_id from publication_source_jobs where source_id = $1 order by created_at desc limit 1",
    )
    .bind(gone)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    // A request for `sorry` that reached the source after it was published elsewhere.
    sqlx::query(
        "update batch_publications bp set requested_at = now() from verification_batch_items i
         where i.batch_id = bp.batch_id and i.ordinal = bp.ordinal and i.client_key = 'sorry'
           and bp.source_id = $1",
    )
    .bind(gone)
    .execute(&s.pool)
    .await
    .unwrap();
    sqlx::query(
        "update jobs set state = case when id = $2 then 'running' else 'done' end
         where id in (select job_id from publication_source_jobs where source_id = $1)",
    )
    .bind(gone)
    .bind(job)
    .execute(&s.pool)
    .await
    .unwrap();
    assert!(matches!(
        begin_check(&s.worker, gone, job).await.unwrap(),
        Begin::Check(_)
    ));
    let states: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "select i.client_key, bp.state, bp.reason from batch_publications bp
         join verification_batch_items i on i.batch_id = bp.batch_id and i.ordinal = bp.ordinal
         where bp.source_id = $1 order by i.client_key",
    )
    .bind(gone)
    .fetch_all(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        states,
        [
            ("pass".to_string(), "checking_source".to_string(), None),
            (
                "sorry".to_string(),
                "source_refused".to_string(),
                Some("repository_not_found".to_string())
            ),
        ]
    );
    assert_eq!(
        publication(&s, "differs").await.unwrap().reason.as_deref(),
        Some("licence_unrecognised")
    );
    // The refusal says the item may be asked again.
    assert!(p.message.contains("Publish it again"), "{}", p.message);
}

/// Mark every job of `source` done but its latest, which runs; returns the latest.
async fn latest_job(s: &Setup, source: Uuid) -> Uuid {
    let job: Uuid = sqlx::query_scalar(
        "select job_id from publication_source_jobs where source_id = $1
         order by created_at desc limit 1",
    )
    .bind(source)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    sqlx::query(
        "update jobs set state = case when id = $2 then 'running' else 'done' end
         where id in (select job_id from publication_source_jobs where source_id = $1)",
    )
    .bind(source)
    .bind(job)
    .execute(&s.pool)
    .await
    .unwrap();
    job
}

/// The request at `c` (a digit repeated as the commit) of `keys`.
fn at(keys: &[&str], c: char) -> Request {
    let mut r = request(Some(keys));
    r.source.commit = c.to_string().repeat(40);
    r
}

/// An item asked for again at one source, and then at another, belongs to the later request:
/// once the other source refuses it, a later job of the first does not take it up again.
#[tokio::test]
async fn an_item_asked_for_at_another_source_meanwhile_is_not_taken_up_again() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["pass"], '9'))
            .await
            .unwrap()
    );
    let (first, check) = begin(&s, &"9".repeat(40)).await;
    assert!(
        refuse(&s.worker, first, check, "repository_not_found", "Gone")
            .await
            .unwrap()
    );
    // Asked for again at the first source, whose job has not run yet.
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["pass"], '9'))
            .await
            .unwrap()
    );
    // Asked for at a second source meanwhile, which refuses it for its licence.
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["pass"], '8'))
            .await
            .unwrap()
    );
    let (second, check) = begin(&s, &"8".repeat(40)).await;
    let unknown = "QED does not recognise the licence in LICENSE";
    assert!(
        refuse(&s.worker, second, check, "licence_unrecognised", unknown)
            .await
            .unwrap()
    );
    // The first source's job runs now: the item stays as the first source left it.
    let job = latest_job(&s, first).await;
    assert_eq!(
        begin_check(&s.worker, first, job).await.unwrap(),
        Begin::Settled
    );
    let (state, reason): (String, Option<String>) =
        sqlx::query_as("select state, reason from batch_publications where source_id = $1")
            .bind(first)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("source_refused", Some("repository_not_found"))
    );
}

/// An item refused for what GitHub showed takes the refusal of a later check of the same source
/// for its own files: asking for it again records nothing, and its message no longer says to.
#[tokio::test]
async fn a_later_refusal_for_the_sources_own_files_reaches_items_refused_before() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["pass"], '9'))
            .await
            .unwrap()
    );
    let (source, check) = begin(&s, &"9".repeat(40)).await;
    assert!(
        refuse(&s.worker, source, check, "repository_not_found", "Gone")
            .await
            .unwrap()
    );
    // A new item makes the worker check the source again, and the licence is one QED does not
    // recognise.
    assert!(
        publish(&s.web, &s.token, s.batch, &at(&["differs"], '9'))
            .await
            .unwrap()
    );
    let job = latest_job(&s, source).await;
    let Begin::Check(check) = begin_check(&s.worker, source, job).await.unwrap() else {
        panic!("the source is checked again")
    };
    let unknown = "QED does not recognise the licence in LICENSE";
    assert!(
        refuse(&s.worker, source, check, "licence_unrecognised", unknown)
            .await
            .unwrap()
    );
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(
        (p.state.as_str(), p.reason.as_deref()),
        ("source_refused", Some("licence_unrecognised"))
    );
    assert!(!p.message.contains("again"), "{}", p.message);
    let jobs = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from publication_source_jobs where source_id = $1",
        )
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let before = jobs(s.pool.clone()).await;
    assert!(
        !publish(&s.web, &s.token, s.batch, &at(&["pass"], '9'))
            .await
            .unwrap()
    );
    assert_eq!(jobs(s.pool.clone()).await, before);
}

/// The update every `publish` job runs reads only its source's refused items, however many items
/// other sources hold.
#[tokio::test]
async fn the_items_asked_for_again_are_found_without_reading_other_sources() {
    let Some(s) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    // 2,000 sources of 10 items each, one of them refused. The items name no batch item, so the
    // foreign keys are not checked while they are written.
    let mut tx = s.pool.begin().await.unwrap();
    sqlx::query("set local session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "insert into publication_sources (repository, repo_key, commit, state, reason, checked_at)
         select 'https://github.com/o/r', 'github.com/o/r', lpad(to_hex(i), 40, '0'), 'refused',
                'repository_not_found', now() - interval '1 day'
         from generate_series(1, 2000) i",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "insert into batch_publications
             (batch_id, ordinal, source_id, state, reason, requested_at, updated_at)
         select gen_random_uuid(), g, p.id,
                case when g = 0 then 'source_refused' else 'not_listable' end,
                case when g = 0 then 'repository_not_found' else 'not_passed' end,
                now() - interval '1 day', now() - interval '1 day'
         from publication_sources p, generate_series(0, 9) g",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let source: Uuid = sqlx::query_scalar(
        "update batch_publications set requested_at = now()
         where state = 'source_refused'
           and source_id = (select id from publication_sources where commit = lpad('7', 40, '0'))
         returning source_id",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    sqlx::query("analyze batch_publications")
        .execute(&s.pool)
        .await
        .unwrap();
    let plan: Value = sqlx::query_scalar(&format!(
        "explain (analyze, buffers, format json) {ASKED_AGAIN_SQL}"
    ))
    .bind(source)
    .bind(&RECHECKED[..])
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_bounded(&plan);
    let moved: i64 = sqlx::query_scalar(
        "select count(*) from batch_publications where state = 'checking_source'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(moved, 1);
    // A final refusal of a source reaches its waiting and its refused items the same way.
    let plan: Value = sqlx::query_scalar(&format!(
        "explain (analyze, buffers, format json) {REFUSED_ITEMS_SQL}"
    ))
    .bind(source)
    .bind("licence_unrecognised")
    .bind("x")
    .bind(&RECHECKED[..])
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_bounded(&plan);
}

/// A plan that removes fewer than 100 rows by filter and reads fewer than 100 blocks: no scan of
/// the table.
fn assert_bounded(plan: &Value) {
    fn filtered(plan: &Value) -> u64 {
        match plan {
            Value::Array(a) => a.iter().map(filtered).sum(),
            Value::Object(o) => {
                o.get("Rows Removed by Filter")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    + o.values().map(filtered).sum::<u64>()
            }
            _ => 0,
        }
    }
    let root = &plan[0]["Plan"];
    let blocks = root["Shared Hit Blocks"].as_u64().unwrap_or(0)
        + root["Shared Read Blocks"].as_u64().unwrap_or(0);
    assert!(filtered(plan) < 100 && blocks < 100, "{plan}");
}

#[test]
fn every_state_says_what_happened_and_what_to_do() {
    let base = Shown {
        key: "k".into(),
        repository: REPO.into(),
        commit: commit(),
        row_state: "checking_source".into(),
        source_state: "queued".into(),
        ..Default::default()
    };
    let refused = shown(Shown {
        row_state: "source_refused".into(),
        row_reason: Some("commit_not_on_branch_or_tag".into()),
        row_detail: Some("commit x is on no branch or tag".into()),
        ..base.clone()
    });
    assert_eq!(refused.state, "source_refused");
    assert_eq!(
        refused.message,
        "Commit x is on no branch or tag. Publish it again to have QED check again, or publish it \
         from another repository and commit that hold the item's files."
    );
    let differs = shown(Shown {
        row_state: "source_refused".into(),
        row_reason: Some("file_differs".into()),
        row_detail: Some("proofs/x.lean has other bytes".into()),
        ..base.clone()
    });
    assert!(
        differs
            .message
            .starts_with("proofs/x.lean has other bytes. ")
    );
    let unavailable = shown(Shown {
        job_state: Some("failed".into()),
        ..base.clone()
    });
    assert_eq!(unavailable.state, "source_unavailable");
    let waiting = shown(Shown {
        row_state: "waiting".into(),
        row_reason: Some("library_replay_required".into()),
        row_detail: Some(rules::library_replay_required("v4.33.1-fc-9097e2f9")),
        ..base.clone()
    });
    assert_eq!(waiting.reason.as_deref(), Some("library_replay_required"));
    // In an environment QED takes no library of as given, a new batch does not help (ADR 0058).
    let stays = shown(Shown {
        row_state: "waiting".into(),
        row_reason: Some("library_replay_required".into()),
        row_detail: Some(rules::library_replay_required("e")),
        ..base.clone()
    });
    assert!(
        stays
            .message
            .ends_with("so a new run of it cannot be listed either."),
        "{}",
        stays.message
    );
    assert!(
        waiting.message.starts_with("Its run took"),
        "{}",
        waiting.message
    );
    assert!(
        waiting
            .message
            .ends_with("submit the item again in a new batch and publish the new item."),
        "{}",
        waiting.message
    );
    let published = shown(Shown {
        row_state: "published".into(),
        verification_id: Some(Uuid::nil()),
        theorem: Some("main".into()),
        theorem_address: Some("p/p".into()),
        theorem_status: Some("verified".into()),
        theorem_public: Some(true),
        ..base.clone()
    });
    assert_eq!(
        (published.state.as_str(), published.theorem.as_deref()),
        ("published", Some("/p/p/main"))
    );
    let not_listed = shown(Shown {
        theorem_status: Some("failed".into()),
        ..published_row(&base)
    });
    assert_eq!(
        (
            not_listed.state.as_str(),
            not_listed.reason.as_deref(),
            not_listed.theorem
        ),
        ("not_listed", Some("failed"), None)
    );
    let withdrawn = shown(Shown {
        withdrawal_requested: Some(Utc::now()),
        withdrawal_applied: Some(Utc::now()),
        ..base
    });
    assert_eq!(withdrawn.state, "withdrawn");
}

fn published_row(base: &Shown) -> Shown {
    Shown {
        row_state: "published".into(),
        verification_id: Some(Uuid::nil()),
        theorem: Some("main".into()),
        theorem_address: Some("p/p".into()),
        theorem_public: Some(true),
        ..base.clone()
    }
}
