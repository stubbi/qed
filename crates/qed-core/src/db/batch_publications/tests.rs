//! Publication against a real Postgres, through the roles the site and the worker use in
//! production: a pass is published and listed, refusals say why, nothing private shows before
//! publication, reported contributors become claimable identities, and a withdrawal changes no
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

fn batch(request_id: &str, keys: &[&str]) -> Batch {
    let items: Vec<_> = keys.iter().map(|k| json!({
        "key": k, "environment": "test",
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

/// Finish the private job of an item with a sealed run.
async fn finish(pool: &PgPool, candidate: Uuid, key: &str, result: RunResult, polarity: &str) {
    let job: Uuid =
        sqlx::query_scalar("select job_id from verification_batch_items where candidate_id = $1")
            .bind(candidate)
            .fetch_one(pool)
            .await
            .unwrap();
    let run = Uuid::new_v4();
    crate::db::runs::create_run(pool, run, Some(candidate), Some(job), "pair", "qed", "test")
        .await
        .unwrap();
    let att = attestation(run, key, "verification-requests", result, polarity);
    let mut tx = pool.begin().await.unwrap();
    crate::db::record::record(
        &mut tx,
        run,
        Some(CandidateInput::initial(candidate)),
        None,
        &att,
        &[],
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
                items_per_hour: 100,
                in_flight: 100,
                bytes_per_hour: 1 << 20,
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        tokens.push(token);
    }
    let keys = ["pass", "fail", "disproof", "running", "differs"];
    let (id, _) = batches::submit(
        &web,
        &tokens[0],
        &batch("2e5b7247-030f-435a-8b56-3641e59461b0", &keys),
    )
    .await
    .unwrap();
    let status = batches::status(&web, &tokens[0], id).await.unwrap();
    let items: BTreeMap<String, Uuid> =
        status.items.iter().map(|i| (i.key.clone(), i.id)).collect();
    finish(&pool, items["pass"], "pass", RunResult::Pass, "proof").await;
    finish(&pool, items["fail"], "fail", RunResult::Fail, "proof").await;
    finish(
        &pool,
        items["disproof"],
        "disproof",
        RunResult::Pass,
        "disproof",
    )
    .await;
    finish(&pool, items["differs"], "differs", RunResult::Pass, "proof").await;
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
    for key in ["pass", "fail", "disproof", "running", "differs"] {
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

async fn confirm_source(s: &Setup) -> Source {
    let id: Uuid = sqlx::query_scalar("select id from publication_sources")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    let check = begin_check(&s.worker, id).await.unwrap().unwrap();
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
                    "Each proof is credited to the GitHub account in its header."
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
    let settled = settle(&s.worker, &source, 100).await.unwrap();
    assert_eq!(settled.get("verifying"), Some(&1));
    assert_eq!(settled.get("source_refused"), Some(&1));
    let refused = publication(&s, "differs").await.unwrap();
    assert_eq!(
        (refused.state.as_str(), refused.reason.as_deref()),
        ("source_refused", Some("file_differs"))
    );
    assert!(
        refused.message.contains("proofs/differs.lean"),
        "{}",
        refused.message
    );

    // The public candidate sits in the repository's project, with the item's bytes, the source as
    // its origin, no owner, and a verify job.
    let (candidate, project, slug, payload, owner): (Uuid, Uuid, String, Value, Option<Uuid>) = sqlx::query_as(
        "select c.id, c.project_id, p.slug, c.payload, c.owner_id from candidates c join projects p on p.id = c.project_id
         where c.source_id = 'published-batches' and c.visibility = 'public'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(slug, "lefttosolve2.open-math-agents");
    assert_eq!(owner, None);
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
    let verify: Uuid = sqlx::query_scalar(
        "select id from jobs where kind = 'verify' and payload->>'candidate' = $1",
    )
    .bind(candidate.to_string())
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(publication(&s, "pass").await.unwrap().state, "verifying");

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
    assert_eq!(credit[0].reported_by, "Observer 0");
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

    // The worker runs the same bytes publicly; record.rs lists the theorem under the project.
    let run = Uuid::new_v4();
    crate::db::runs::create_run(
        &s.pool,
        run,
        Some(candidate),
        Some(verify),
        "pair",
        "qed",
        "test",
    )
    .await
    .unwrap();
    let att = attestation(run, "pass", rules::SOURCE, RunResult::Pass, "proof");
    let decl = crate::db::record::DeclarationRow {
        name: "QedSubmission.solution".into(),
        kind: "theorem".into(),
        module: Some("QedSubmission".into()),
        line: Some(2),
        type_text: "True".into(),
        type_sha256: "a".repeat(64),
        statement_sha256: "b".repeat(64),
        value_sha256: None,
        axioms: vec![],
        docstring: None,
        uses: vec![],
        sorry_in_statement: false,
        sorry_in_proof: false,
    };
    let mut tx = s.pool.begin().await.unwrap();
    let recorded = crate::db::record::record(
        &mut tx,
        run,
        Some(CandidateInput::initial(candidate)),
        Some(project),
        &att,
        &[decl],
        &[],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(p.state, "published", "{}", p.message);
    assert_eq!(
        p.theorem.as_deref(),
        Some("/t/lefttosolve2.open-math-agents/main")
    );
    assert_eq!(p.verification_id, Some(recorded.verification_id));
    assert_eq!(p.licence.as_deref(), Some("Apache-2.0"));
    let shown = confirmed_source(&s.pool, candidate).await.unwrap().unwrap();
    assert_eq!(shown.notice_path.as_deref(), Some("NOTICE"));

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

    // A withdrawal hides the theorem and the source text and changes no evidence.
    let before: (String, String) =
        sqlx::query_as("select attestation_sha256, result from verifications where id = $1")
            .bind(recorded.verification_id)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    let w = Withdrawal {
        items: vec!["pass".into()],
        reason: "The author asked for removal.".into(),
    };
    assert!(withdraw(&s.web, &s.token, s.batch, &w).await.unwrap());
    assert_eq!(publication(&s, "pass").await.unwrap().state, "withdrawing");
    assert_eq!(apply_withdrawals(&s.worker, source.id).await.unwrap(), 1);
    assert_eq!(publication(&s, "pass").await.unwrap().state, "withdrawn");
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
    let after: (String, String) =
        sqlx::query_as("select attestation_sha256, result from verifications where id = $1")
            .bind(recorded.verification_id)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(before, after);
    crate::db::record::check_log(&s.pool).await.unwrap();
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
    assert_eq!(recorded, vec![0, 4]);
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
    let id: Uuid = sqlx::query_scalar("select id from publication_sources")
        .fetch_one(&s.pool)
        .await
        .unwrap();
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
    let check = begin_check(&s.worker, id).await.unwrap().unwrap();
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
    // A second attempt of a settled source records nothing.
    assert!(begin_check(&s.worker, id).await.unwrap().is_none());
    let source = source(&s.worker, id).await.unwrap().unwrap();
    assert_eq!(
        settle(&s.worker, &source, 100)
            .await
            .unwrap()
            .get("source_refused"),
        Some(&1)
    );
    let p = publication(&s, "pass").await.unwrap();
    assert_eq!(
        (p.state.as_str(), p.reason.as_deref()),
        ("source_refused", Some("licence_unrecognised"))
    );
    let public: i64 =
        sqlx::query_scalar("select count(*) from candidates where visibility = 'public'")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(public, 0);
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
        source_state: "refused".into(),
        source_reason: Some("commit_not_on_branch_or_tag".into()),
        source_detail: Some("commit x is on no branch or tag".into()),
        ..base.clone()
    });
    assert_eq!(refused.state, "source_refused");
    assert!(
        refused
            .message
            .ends_with("Publish from a repository and commit that hold the item's files.")
    );
    let waiting = shown(Shown {
        row_state: "waiting".into(),
        row_reason: Some("library_replay_required".into()),
        row_detail: Some("runs in e take the library's compiled modules as given".into()),
        ..base.clone()
    });
    assert_eq!(waiting.reason.as_deref(), Some("library_replay_required"));
    assert!(
        waiting
            .message
            .contains("as given. QED continues on its own.")
    );
    let not_listed = shown(Shown {
        row_state: "verifying".into(),
        result: Some("pass".into()),
        theorem: Some("p/main".into()),
        theorem_status: Some("unchecked".into()),
        theorem_public: Some(true),
        ..base.clone()
    });
    assert_eq!(
        (not_listed.state.as_str(), not_listed.theorem),
        ("not_listed", None)
    );
    let withdrawn = shown(Shown {
        withdrawal_requested: Some(Utc::now()),
        withdrawal_applied: Some(Utc::now()),
        ..base
    });
    assert_eq!(withdrawn.state, "withdrawn");
}
