//! The cache for identical inputs against Postgres: who is answered from which verdict, and when
//! a verdict answers no more (ADR 0055 decision 7; ADR 0025 decision 3).

use std::collections::BTreeMap;

use qed_source::Revision;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::db::native::{self, Account, Reuse};
use crate::db::roles;
use crate::db::testdb;

const TOOLCHAIN: &str = "leanprover/lean4:v4.36.0";

async fn pool() -> Option<PgPool> {
    let pool = testdb::pool().await?;
    sqlx::query("insert into environments (id, toolchain) values ('core', $1)")
        .bind(TOOLCHAIN)
        .execute(&pool)
        .await
        .unwrap();
    Some(pool)
}

async fn account(pool: &PgPool, name: &str) -> Account {
    let token = format!("qed_{}", crate::sha256_hex(name.as_bytes()));
    native::issue_token(pool, name, &crate::sha256_hex(token.as_bytes()))
        .await
        .unwrap();
    native::authenticate(pool, &token).await.unwrap().unwrap()
}

fn revision(text: &str) -> Revision {
    Revision::new(TOOLCHAIN.into(), text.into(), None).unwrap()
}

fn prefix_of(verifier: &str) -> String {
    prefix(
        &json!({"binary_sha256": verifier}),
        &json!({"descriptor_sha256": "e"}),
        Request::Source { course: false },
    )
    .unwrap()
}

/// Worker `w` serves sources of the toolchain under the verifier `verifier`.
async fn worker(pool: &PgPool, w: &str, verifier: &str) -> String {
    let p = prefix_of(verifier);
    let course = prefix(
        &json!({"binary_sha256": verifier}),
        &json!({"descriptor_sha256": "e"}),
        Request::Source { course: true },
    )
    .unwrap();
    let routes = BTreeMap::from([
        (source_route(TOOLCHAIN, false), p.clone()),
        (source_route(TOOLCHAIN, true), course),
    ]);
    publish_routes(pool, w, &"a".repeat(64), &routes)
        .await
        .unwrap();
    p
}

fn key_of(prefix: &str, r: &Revision) -> String {
    key(prefix, &source_input(r.id()).unwrap()).unwrap()
}

/// What the worker writes when a run of `candidate` ends: its verification and, in the same
/// transaction, the cache's rows (`qed_worker::input_cache::record`).
async fn verdict(pool: &PgPool, candidate: Uuid, result: &str, key: Option<&str>) -> Uuid {
    let mut tx = pool.begin().await.unwrap();
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications
            (candidate_id, verifier_version, started_at, finished_at, result, attestation,
             attestation_sha256, visibility)
         select $1, 'test', now(), clock_timestamp(), $2,
                jsonb_build_object('claim', jsonb_build_object('reason', $4::text)), $3,
                c.visibility
         from candidates c where c.id = $1
         returning id",
    )
    .bind(candidate)
    .bind(result)
    .bind(crate::sha256_hex(Uuid::new_v4().as_bytes()))
    .bind(if result == "fail" {
        "it does not compile"
    } else {
        ""
    })
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    if result != "fault" {
        supersede(&mut tx, candidate).await.unwrap();
        if let Some(key) = key {
            record(&mut tx, verification, key).await.unwrap();
        }
    }
    let state = match result {
        "pass" => "verified",
        "fail" => "failed",
        _ => "fault",
    };
    sqlx::query("update candidates set state = $2 where id = $1")
        .bind(candidate)
        .bind(state)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    verification
}

async fn jobs_of(pool: &PgPool, candidate: Uuid) -> i64 {
    sqlx::query_scalar("select count(*) from jobs where payload->>'candidate' = $1")
        .bind(candidate.to_string())
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn hits(pool: &PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from input_cache_hits")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn push(pool: &PgPool, owner: &Account, project: &str, r: &Revision) -> native::Draft {
    let (id, _) = native::enqueue_with(pool, owner, project, r, Reuse::Allowed)
        .await
        .unwrap();
    native::draft(pool, owner.id, id).await.unwrap()
}

/// Whether, within 5 seconds, a session waits for a lock in a statement that contains `statement`.
async fn waits_in(pool: &PgPool, statement: &str) -> bool {
    for _ in 0..100 {
        let waiting: bool = sqlx::query_scalar(
            "select exists (select 1 from pg_stat_activity
                            where wait_event_type = 'Lock' and position($1 in query) > 0)",
        )
        .bind(statement)
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

#[test]
fn every_part_of_the_key_changes_it() {
    let verifier = json!({"binary_sha256": "b", "verify_image": "i", "settings_sha256": "s"});
    let environment = json!({"descriptor_sha256": "d", "reference_sha256": "r",
        "library": {"kernels_sha256": "k"}, "library_replay": {"set_sha256": "l"}});
    let source = Request::Source { course: false };
    let base = prefix(&verifier, &environment, source).unwrap();
    let mut seen = std::collections::BTreeSet::from([base.clone()]);
    for (path, value) in [
        ("/binary_sha256", "b2"),
        ("/verify_image", "i2"),
        ("/settings_sha256", "s2"),
    ] {
        let mut v = verifier.clone();
        *v.pointer_mut(path).unwrap() = json!(value);
        assert!(
            seen.insert(prefix(&v, &environment, source).unwrap()),
            "{path}"
        );
    }
    for (path, value) in [
        ("/descriptor_sha256", "d2"),
        ("/reference_sha256", "r2"),
        ("/library/kernels_sha256", "k2"),
        ("/library_replay/set_sha256", "l2"),
    ] {
        let mut e = environment.clone();
        *e.pointer_mut(path).unwrap() = json!(value);
        assert!(
            seen.insert(prefix(&verifier, &e, source).unwrap()),
            "{path}"
        );
    }
    for request in [Request::Source { course: true }, Request::Pair] {
        assert!(seen.insert(prefix(&verifier, &environment, request).unwrap()));
    }
    // The input: a revision and a pair are different inputs even with the same digest, and any
    // other challenge, solution or comparison is another `replay_input_sha256`.
    let digest = "c".repeat(64);
    let inputs = [
        source_input(&digest).unwrap(),
        pair_input(&digest).unwrap(),
        pair_input(&"d".repeat(64)).unwrap(),
    ];
    let keys: std::collections::BTreeSet<_> =
        inputs.iter().map(|i| key(&base, i).unwrap()).collect();
    assert_eq!(keys.len(), 3);
    // Scopes: an owner's digest is neither another owner's nor the public one.
    let k = key(&base, &inputs[0]).unwrap();
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    assert_ne!(owner_scope(a, &k), owner_scope(b, &k));
    assert_ne!(owner_scope(a, &k), public_scope(&k));
}

/// The owner's own verdict answers a new draft of the same revision at once, in another project
/// too, from its record: no job, no run, the original verification and its date.
#[tokio::test]
async fn the_same_owner_is_answered_from_an_identical_verdict() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let first = push(&pool, &alice, "research", &proof).await;
    assert_eq!(first.state, "queued");
    assert!(first.reused_from.is_none());
    assert_eq!(jobs_of(&pool, first.id).await, 1);
    let verification = verdict(&pool, first.id, "pass", Some(&key_of(&p, &proof))).await;

    let again = push(&pool, &alice, "teaching", &proof).await;
    assert_eq!(again.state, "verified");
    assert_eq!(again.run_id, None);
    assert_eq!(again.verification_id, Some(verification));
    let reused = again.reused_from.expect("reused_from");
    let (sha, finished): (String, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("select attestation_sha256, finished_at from verifications where id = $1")
            .bind(verification)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reused.verification_id, verification);
    assert_eq!(reused.attestation_sha256, sha);
    assert_eq!(reused.verified_at, finished);
    assert_eq!(jobs_of(&pool, again.id).await, 0);
    let runs: i64 = sqlx::query_scalar("select count(*) from runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "nothing ran");
    // The same upload again returns the same draft, still answered.
    let same = push(&pool, &alice, "teaching", &proof).await;
    assert_eq!(same.id, again.id);
    assert_eq!(
        same.reused_from.map(|r| r.verification_id),
        Some(verification)
    );

    // A rejection answers too, with its reason.
    let broken = revision("theorem broken : False := trivial");
    let first = push(&pool, &alice, "research", &broken).await;
    verdict(&pool, first.id, "fail", Some(&key_of(&p, &broken))).await;
    let again = push(&pool, &alice, "teaching", &broken).await;
    assert_eq!(again.state, "failed");
    assert_eq!(again.reason.as_deref(), Some("it does not compile"));
    assert!(again.reused_from.is_some());

    worker(&pool, "w1", "v2").await;
    let changed = push(&pool, &alice, "teaching", &proof).await;
    assert_eq!(changed.id, same.id);
    assert_eq!(changed.state, "queued");
    assert!(changed.reused_from.is_none());
    assert_eq!(jobs_of(&pool, changed.id).await, 1);
}

/// A private verdict of one account answers no one else, and the other account's draft takes
/// the very path of a miss: the same statements, the same plan and rows read, the same rows
/// written, the same answer (ADR 0025 decision 3: no existence or timing hint).
#[tokio::test]
async fn another_owner_learns_nothing_from_a_private_verdict() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let bob = account(&pool, "bob").await;
    let p = worker(&pool, "w1", "v1").await;
    let shared = revision("theorem shared : True := trivial");
    let other = revision("theorem other : True := trivial");

    // What bob's lookup does, as Postgres runs it, when alice has a private verdict of `with`,
    // and what bob's push then writes.
    async fn bob_sees(
        pool: &PgPool,
        bob: &Account,
        k: &str,
        project: &str,
        r: &Revision,
    ) -> (Vec<String>, String, bool, i64, i64) {
        let mut tx = pool.begin().await.unwrap();
        // The test's tables are too small for the planner to prefer an index; a production table
        // is not. With sequential scans off, a lookup whose shape no longer matches its indexes
        // fails here.
        sqlx::query("set local enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let (mine, public) = (owner_scope(bob.id, k), public_scope(k));
        let plan: Vec<String> = sqlx::query_scalar(&format!(
            "explain (analyze, costs off, timing off, summary off, buffers off) {LOOKUP_SQL}"
        ))
        .bind(&mine)
        .bind(&public)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        // The plan may show the digests it looked for; only they differ.
        let plan: Vec<String> = plan
            .into_iter()
            .map(|line| line.replace(&mine, "<bob>").replace(&public, "<public>"))
            .collect();
        // Each scope is read through its own index, by its digest, and nothing else of the table.
        let text = plan.join("\n");
        for index in ["input_cache_owner", "input_cache_public"] {
            assert!(text.contains(index), "no scan of {index}:\n{text}");
        }
        assert!(!text.contains("Seq Scan on input_cache"), "{text}");
        assert!(lookup(&mut tx, bob.id, k).await.unwrap().is_none());
        tx.rollback().await.unwrap();
        let before = hits(pool).await;
        let draft = push(pool, bob, project, r).await;
        (
            plan,
            draft.state,
            draft.reused_from.is_some(),
            jobs_of(pool, draft.id).await,
            hits(pool).await - before,
        )
    }

    // Alice verified `shared` and `other` privately. Bob sends `shared`, which she has, and then
    // `probe`, which no one has: the same table, and only the digest differs.
    for r in [&shared, &other] {
        let a = push(&pool, &alice, "research", r).await;
        verdict(&pool, a.id, "pass", Some(&key_of(&p, r))).await;
    }
    let with = bob_sees(&pool, &bob, &key_of(&p, &shared), "one", &shared).await;
    let probe = revision("theorem probe : True := trivial");
    let without = bob_sees(&pool, &bob, &key_of(&p, &probe), "two", &probe).await;
    assert_eq!(with, without);
    assert_eq!(with.1, "queued");
    assert!(!with.2);
    assert_eq!((with.3, with.4), (1, 0));
    // Bob's own verdict answers bob, and alice is still answered by hers alone.
    let mine: Uuid = sqlx::query_scalar(
        "select id from candidates where owner_id = $1 and payload #>> '{spec,revision,revision}' = $2",
    )
    .bind(bob.id)
    .bind(shared.id())
    .fetch_one(&pool)
    .await
    .unwrap();
    let bobs = verdict(&pool, mine, "pass", Some(&key_of(&p, &shared))).await;
    let again = push(&pool, &bob, "three", &shared).await;
    assert_eq!(again.reused_from.map(|r| r.verification_id), Some(bobs));
    let hers = push(&pool, &alice, "teaching", &shared).await;
    assert_ne!(hers.reused_from.map(|r| r.verification_id), Some(bobs));
}

/// Anyone may be answered from a verification that is public already, and from nothing that is
/// no longer the candidate's latest verdict: a recheck that fails withdraws it.
#[tokio::test]
async fn a_public_verdict_answers_anyone_until_it_is_superseded() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let bob = account(&pool, "bob").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let a = push(&pool, &alice, "research", &proof).await;
    let verification = verdict(&pool, a.id, "pass", Some(&k)).await;
    // `native::publish` does this in the transaction that makes the release.
    let mut tx = pool.begin().await.unwrap();
    make_public(&mut tx, verification).await.unwrap();
    tx.commit().await.unwrap();

    let b = push(&pool, &bob, "reading", &proof).await;
    assert_eq!(b.state, "verified");
    let reused = b.reused_from.expect("a public verdict answers");
    assert_eq!(reused.verification_id, verification);
    assert_eq!(b.verification_id, Some(verification));
    // Bob may not publish what answered him as his: a release needs a run of his own draft. Nor
    // does a preview read alice's attestation through his draft: it reads the draft's own runs.
    assert!(matches!(
        native::publish(&pool, bob.id, b.id, verification).await,
        Err(native::Error::Reused)
    ));
    assert!(matches!(
        native::preview(&pool, bob.id, b.id, verification).await,
        Err(native::Error::DraftMissing)
    ));
    // Alice's recheck fails: her release is withdrawn, and the pass answers no one. Bob's draft
    // does not keep it: it runs on its own.
    verdict(&pool, a.id, "fail", Some(&k)).await;
    let c = push(&pool, &bob, "again", &proof).await;
    assert_eq!(c.state, "queued");
    assert!(c.reused_from.is_none());
    let b = native::draft(&pool, bob.id, b.id).await.unwrap();
    assert_eq!(b.state, "queued");
    assert!(b.reused_from.is_none());
    assert_eq!(b.verification_id, None);
    assert_eq!(jobs_of(&pool, b.id).await, 1);
    // A later verdict under another key (another environment or verifier) supersedes too.
    let d = push(
        &pool,
        &alice,
        "other",
        &revision("theorem d : True := trivial"),
    )
    .await;
    verdict(
        &pool,
        d.id,
        "pass",
        Some(&key_of(&p, &revision("theorem d : True := trivial"))),
    )
    .await;
    verdict(&pool, d.id, "pass", Some(&"f".repeat(64))).await;
    let e = push(
        &pool,
        &alice,
        "more",
        &revision("theorem d : True := trivial"),
    )
    .await;
    assert!(e.reused_from.is_none());
}

/// A public result never rests on a private run: no public request reads the cache, a draft
/// answered from the owner's private verdict cannot be published, and "Run it again" gives it a
/// run of its own, whose pass it can publish.
#[tokio::test]
async fn a_public_request_reuses_only_public_verdicts() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let a = push(&pool, &alice, "research", &proof).await;
    let verification = verdict(&pool, a.id, "pass", Some(&k)).await;
    // Her own draft answered from her private verdict stays private.
    let b = push(&pool, &alice, "teaching", &proof).await;
    assert_eq!(
        b.reused_from.as_ref().map(|r| r.verification_id),
        Some(verification)
    );
    assert!(matches!(
        native::publish(&pool, alice.id, b.id, verification).await,
        Err(native::Error::Reused)
    ));
    let releases: i64 = sqlx::query_scalar("select count(*) from native_releases")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(releases, 0);
    // Run it again: a run of its own, which the publication then needs.
    assert!(native::run_again(&pool, &alice, b.id).await.unwrap());
    assert!(
        !native::run_again(&pool, &alice, b.id).await.unwrap(),
        "once"
    );
    let b = native::draft(&pool, alice.id, b.id).await.unwrap();
    assert_eq!(b.state, "queued");
    assert!(b.reused_from.is_none());
    assert_eq!(jobs_of(&pool, b.id).await, 1);
    let own = verdict(&pool, b.id, "pass", Some(&k)).await;
    let b = native::draft(&pool, alice.id, b.id).await.unwrap();
    assert!(b.reused_from.is_none());
    assert_eq!(
        b.verification_id, None,
        "no run row in this test: only its verdict"
    );
    assert_ne!(own, verification);
    // Nobody else's draft can be run again by alice.
    let bob = account(&pool, "bob").await;
    let theirs = push(
        &pool,
        &bob,
        "reading",
        &revision("theorem t : True := trivial"),
    )
    .await;
    assert!(matches!(
        native::run_again(&pool, &alice, theirs.id).await,
        Err(native::Error::DraftMissing)
    ));
}

/// A verdict that answered drafts and is then superseded, by a fail or by another pass, takes
/// them with it: each runs on its own. A draft with a run of its own is left alone.
#[tokio::test]
async fn a_superseded_verdict_runs_the_drafts_it_answered() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let a = push(&pool, &alice, "research", &proof).await;
    let first = verdict(&pool, a.id, "pass", Some(&k)).await;
    let answered = push(&pool, &alice, "teaching", &proof).await;
    let fresh = push(&pool, &alice, "reading", &proof).await;
    assert_eq!(
        answered.reused_from.as_ref().map(|r| r.verification_id),
        Some(first)
    );
    assert!(native::run_again(&pool, &alice, fresh.id).await.unwrap());
    // A sweep passes again: the first pass answers no more, and the draft it answered runs.
    let mut tx = pool.begin().await.unwrap();
    let supersession = supersede(&mut tx, a.id).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(supersession, 1, "one answered draft without a run");
    let second = verdict(&pool, a.id, "pass", Some(&k)).await;
    let answered = native::draft(&pool, alice.id, answered.id).await.unwrap();
    assert_eq!(answered.state, "queued");
    assert!(answered.reused_from.is_none());
    assert_eq!(jobs_of(&pool, answered.id).await, 1);
    assert_eq!(jobs_of(&pool, fresh.id).await, 1);
    // A new draft is answered from the second pass.
    let later = push(&pool, &alice, "later", &proof).await;
    assert_eq!(later.reused_from.map(|r| r.verification_id), Some(second));
}

/// A fresh request and a supersession queue the same answered draft at once. Both take the draft
/// before its job, so the supersession waits for the request and then leaves the run it queued;
/// neither waits for the other both ways.
#[tokio::test]
async fn a_supersession_waits_for_a_fresh_request_of_the_same_draft() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let source = push(&pool, &alice, "research", &proof).await.id;
    verdict(&pool, source, "pass", Some(&k)).await;
    let answered = push(&pool, &alice, "teaching", &proof).await;
    assert!(answered.reused_from.is_some());

    // The request holds the draft (`native::run_again`, or a fresh upload) ...
    let mut fresh = pool.begin().await.unwrap();
    sqlx::query("select 1 from candidates where id = $1 for update")
        .bind(answered.id)
        .execute(&mut *fresh)
        .await
        .unwrap();
    // ... when a sweep of the source passes again, and waits for it.
    let sweep = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            let queued = supersede(&mut tx, source).await.unwrap();
            tx.commit().await.unwrap();
            queued
        }
    });
    assert!(
        waits_in(&pool, "from input_cache_hits h join candidates c").await,
        "the sweep waits for the draft before it writes a job"
    );
    // The request queues the draft's run, as `native::queue` does, and ends.
    sqlx::query(
        "insert into jobs (kind, payload, idempotency_key, cost_class) values ('verify', $1, $2, 'S')",
    )
    .bind(json!({"candidate": answered.id, "via": "native"}))
    .bind(format!("verify:{}:native", answered.id))
    .execute(&mut *fresh)
    .await
    .unwrap();
    sqlx::query("update candidates set state = 'queued' where id = $1")
        .bind(answered.id)
        .execute(&mut *fresh)
        .await
        .unwrap();
    fresh.commit().await.unwrap();
    let queued = tokio::time::timeout(std::time::Duration::from_secs(10), sweep)
        .await
        .expect("the sweep goes on once the request ends")
        .unwrap();
    assert_eq!(queued, 0, "the draft keeps the run the request queued");
    assert_eq!(jobs_of(&pool, answered.id).await, 1);
    let answered = native::draft(&pool, alice.id, answered.id).await.unwrap();
    assert_eq!(answered.state, "queued");
    assert!(answered.reused_from.is_none());
}

/// The other way round: a supersession holds the draft whose run it queues, and a fresh upload of
/// that draft waits for it on the draft's row, before it writes a job, then finds the run queued.
#[tokio::test]
async fn a_fresh_upload_waits_for_a_supersession_of_the_same_draft() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let source = push(&pool, &alice, "research", &proof).await.id;
    verdict(&pool, source, "pass", Some(&k)).await;
    let answered = push(&pool, &alice, "teaching", &proof).await;
    assert!(answered.reused_from.is_some());

    // A sweep of the source passes again and queues the answered draft, and has not ended ...
    let mut sweep = pool.begin().await.unwrap();
    assert_eq!(supersede(&mut sweep, source).await.unwrap(), 1);
    // ... when its owner uploads it again with `?fresh=true`.
    let request = tokio::spawn({
        let (pool, alice, proof) = (
            pool.clone(),
            Account {
                id: alice.id,
                name: alice.name.clone(),
            },
            proof.clone(),
        );
        async move {
            native::enqueue_with(&pool, &alice, "teaching", &proof, Reuse::Never)
                .await
                .unwrap()
        }
    });
    assert!(
        waits_in(&pool, "from candidates where id = $1 for update").await,
        "the request waits for the draft before it writes a job"
    );
    sweep.commit().await.unwrap();
    let (id, created) = tokio::time::timeout(std::time::Duration::from_secs(10), request)
        .await
        .expect("the request goes on once the sweep ends")
        .unwrap();
    assert_eq!((id, created), (answered.id, false));
    assert_eq!(jobs_of(&pool, answered.id).await, 1);
    let answered = native::draft(&pool, alice.id, answered.id).await.unwrap();
    assert_eq!(answered.state, "queued");
    assert!(answered.reused_from.is_none());
}

/// A later verdict that removed no row stops the answer: a worker of a release before the cache,
/// during a rollback, records one without [`supersede`]. A lookup reads only a candidate's latest
/// pass or fail, so the earlier pass, whose release that fail withdraws, answers no one. The next
/// verdict under a worker with the cache removes the row and queues the draft it answered.
#[tokio::test]
async fn a_later_verdict_without_a_supersession_stops_the_answer() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let bob = account(&pool, "bob").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let a = push(&pool, &alice, "research", &proof).await;
    let pass = verdict(&pool, a.id, "pass", Some(&k)).await;
    // Published: `native::publish` makes the row public.
    let mut tx = pool.begin().await.unwrap();
    make_public(&mut tx, pass).await.unwrap();
    tx.commit().await.unwrap();
    let answered = push(&pool, &bob, "reading", &proof).await;
    assert_eq!(answered.reused_from.map(|r| r.verification_id), Some(pass));

    // The earlier release's worker records a fail, and removes nothing.
    sqlx::query(
        "insert into verifications
            (candidate_id, verifier_version, started_at, finished_at, result, attestation,
             attestation_sha256)
         values ($1, 'before the cache', now(), clock_timestamp(), 'fail', '{}', $2)",
    )
    .bind(a.id)
    .bind(crate::sha256_hex(Uuid::new_v4().as_bytes()))
    .execute(&pool)
    .await
    .unwrap();
    let rows: i64 =
        sqlx::query_scalar("select count(*) from input_cache where verification_id = $1")
            .bind(pass)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 1, "the row of the pass is still there");
    for (owner, project) in [(&alice, "teaching"), (&bob, "again")] {
        let draft = push(&pool, owner, project, &proof).await;
        assert_eq!(draft.state, "queued", "{project}");
        assert!(draft.reused_from.is_none(), "{project}");
        assert_eq!(jobs_of(&pool, draft.id).await, 1, "{project}");
    }

    // A worker with the cache records the next verdict: it removes the row and runs the draft.
    verdict(&pool, a.id, "fail", Some(&k)).await;
    let answered = native::draft(&pool, bob.id, answered.id).await.unwrap();
    assert_eq!(answered.state, "queued");
    assert!(answered.reused_from.is_none());
    assert_eq!(jobs_of(&pool, answered.id).await, 1);
}

/// A published draft's later runs stay public: its release shows the draft's latest verdict, so
/// anyone may be answered from it, as from the verification it published.
#[tokio::test]
async fn a_published_drafts_recheck_stays_public() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let bob = account(&pool, "bob").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let a = push(&pool, &alice, "research", &proof).await;
    let published = verdict(&pool, a.id, "pass", Some(&k)).await;
    // What `native::publish` writes.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "insert into native_releases (candidate_id, verification_id, account, project, revision,
                                      results)
         values ($1, $2, 'alice', 'research', '{}', '[]')",
    )
    .bind(a.id)
    .bind(published)
    .execute(&mut *tx)
    .await
    .unwrap();
    make_public(&mut tx, published).await.unwrap();
    tx.commit().await.unwrap();
    // The recheck: a private verification of a published draft.
    let recheck = verdict(&pool, a.id, "pass", Some(&k)).await;
    let public: Option<String> =
        sqlx::query_scalar("select public_sha256 from input_cache where verification_id = $1")
            .bind(recheck)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(public, Some(public_scope(&k)));
    let b = push(&pool, &bob, "reading", &proof).await;
    assert_eq!(b.reused_from.map(|r| r.verification_id), Some(recheck));
}

/// A fault is no verdict: it is never cached, never answers, and leaves the earlier verdict.
#[tokio::test]
async fn a_fault_never_answers() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let k = key_of(&p, &proof);
    let a = push(&pool, &alice, "research", &proof).await;
    let fault = verdict(&pool, a.id, "fault", Some(&k)).await;
    let mut tx = pool.begin().await.unwrap();
    assert!(
        !record(&mut tx, fault, &k).await.unwrap(),
        "a fault is not cached"
    );
    tx.commit().await.unwrap();
    let b = push(&pool, &alice, "teaching", &proof).await;
    assert_eq!(b.state, "queued");
    assert!(b.reused_from.is_none());
    // A pass, then a fault of the same candidate: the pass still answers.
    let pass = verdict(&pool, a.id, "pass", Some(&k)).await;
    verdict(&pool, a.id, "fault", Some(&k)).await;
    let c = push(&pool, &alice, "third", &proof).await;
    assert_eq!(c.reused_from.map(|r| r.verification_id), Some(pass));
}

/// A verdict never crosses a change of verifier, environment or profile: the site answers only
/// while every live worker names the prefix the verdict was recorded under.
#[tokio::test]
async fn a_new_verifier_environment_or_profile_misses() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let proof = revision("theorem proof : True := trivial");
    // No live worker: no answer.
    let a = push(&pool, &alice, "first", &proof).await;
    assert_eq!(a.state, "queued");
    let p = worker(&pool, "w1", "v1").await;
    verdict(&pool, a.id, "pass", Some(&key_of(&p, &proof))).await;
    assert!(
        push(&pool, &alice, "second", &proof)
            .await
            .reused_from
            .is_some()
    );
    // A second worker with another verifier (a rollout): no answer while both are live.
    worker(&pool, "w2", "v2").await;
    assert!(
        push(&pool, &alice, "rollout", &proof)
            .await
            .reused_from
            .is_none()
    );
    // The old worker stops: the new verifier is current, and the old verdict is not its own.
    forget_worker(&pool, "w1").await.unwrap();
    assert!(
        push(&pool, &alice, "after", &proof)
            .await
            .reused_from
            .is_none()
    );
    // A worker that does not serve the route, or stopped answering long ago.
    publish_routes(&pool, "w3", &"a".repeat(64), &BTreeMap::new())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let route = source_route(TOOLCHAIN, false);
    assert_eq!(current_prefix(&mut conn, &route).await.unwrap(), None);
    sqlx::query(
        "update input_cache_workers set seen_at = now() - interval '1 hour' where worker_id = 'w3'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        current_prefix(&mut conn, &route).await.unwrap(),
        Some(prefix_of("v2"))
    );
}

/// A request for a fresh run never takes an answer, and gives an answered draft a run of its own.
#[tokio::test]
async fn a_fresh_request_runs() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let a = push(&pool, &alice, "research", &proof).await;
    verdict(&pool, a.id, "pass", Some(&key_of(&p, &proof))).await;
    let (fresh, created) = native::enqueue_with(&pool, &alice, "fresh", &proof, Reuse::Never)
        .await
        .unwrap();
    assert!(created);
    assert_eq!(jobs_of(&pool, fresh).await, 1);
    assert!(
        native::draft(&pool, alice.id, fresh)
            .await
            .unwrap()
            .reused_from
            .is_none()
    );
    let answered = push(&pool, &alice, "answered", &proof).await;
    assert!(answered.reused_from.is_some());
    let (same, created) = native::enqueue_with(&pool, &alice, "answered", &proof, Reuse::Never)
        .await
        .unwrap();
    assert_eq!((same, created), (answered.id, false));
    let now = native::draft(&pool, alice.id, same).await.unwrap();
    assert_eq!(now.state, "queued");
    assert!(now.reused_from.is_none());
    assert_eq!(now.verification_id, None);
    assert_eq!(jobs_of(&pool, same).await, 1);
    // `Reuse::Never`, which the course uses (`enqueue_at`), never looks.
    let (plain, _) = native::enqueue_with(&pool, &alice, "plain", &proof, Reuse::Never)
        .await
        .unwrap();
    assert_eq!(jobs_of(&pool, plain).await, 1);
}

/// A shared course draft answers only under the verifier that verified it: under another, its job
/// is queued again once.
#[tokio::test]
async fn a_course_draft_runs_again_under_a_new_verifier() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let course = account(&pool, "course").await;
    let proof = revision("theorem proof : True := trivial");
    let (draft, _) = native::enqueue_with(&pool, &course, "lean", &proof, Reuse::Never)
        .await
        .unwrap();
    let job = format!("verify:{draft}:native");
    sqlx::query("update jobs set state = 'done', payload = payload || '{\"course\": true}' where idempotency_key = $1")
        .bind(&job)
        .execute(&pool)
        .await
        .unwrap();
    let course_key = |verifier: &str| {
        let p = prefix(
            &json!({"binary_sha256": verifier}),
            &json!({"descriptor_sha256": "e"}),
            Request::Source { course: true },
        )
        .unwrap();
        key_of(&p, &proof)
    };
    verdict(&pool, draft, "pass", Some(&course_key("v1"))).await;
    // No live worker: the draft answers as before.
    assert!(
        !recheck_course_draft(
            &pool,
            draft,
            &proof,
            &job,
            crate::db::jobs::INTERACTIVE_PRIORITY
        )
        .await
        .unwrap()
    );
    // Under the verifier that verified it: it answers.
    worker(&pool, "w1", "v1").await;
    assert!(
        !recheck_course_draft(
            &pool,
            draft,
            &proof,
            &job,
            crate::db::jobs::INTERACTIVE_PRIORITY
        )
        .await
        .unwrap()
    );
    // Under another: queued again, once.
    forget_worker(&pool, "w1").await.unwrap();
    worker(&pool, "w2", "v2").await;
    assert!(
        recheck_course_draft(
            &pool,
            draft,
            &proof,
            &job,
            crate::db::jobs::INTERACTIVE_PRIORITY
        )
        .await
        .unwrap()
    );
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(draft)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "queued");
    let (queued, course_flag): (String, Option<bool>) = sqlx::query_as(
        "select state, (payload->>'course')::boolean from jobs where idempotency_key = $1",
    )
    .bind(&job)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((queued.as_str(), course_flag), ("queued", Some(true)));
    // A rollback worker actually ran v1 despite the queued request for v2.
    sqlx::query("update jobs set state = 'done' where idempotency_key = $1")
        .bind(&job)
        .execute(&pool)
        .await
        .unwrap();
    verdict(&pool, draft, "pass", Some(&course_key("v1"))).await;
    assert!(
        recheck_course_draft(
            &pool,
            draft,
            &proof,
            &job,
            crate::db::jobs::INTERACTIVE_PRIORITY
        )
        .await
        .unwrap()
    );

    // Its run ends without a cache row (it could not be keyed): it is not queued again.
    sqlx::query("update jobs set state = 'done' where idempotency_key = $1")
        .bind(&job)
        .execute(&pool)
        .await
        .unwrap();
    verdict(&pool, draft, "pass", None).await;
    assert!(
        !recheck_course_draft(
            &pool,
            draft,
            &proof,
            &job,
            crate::db::jobs::INTERACTIVE_PRIORITY
        )
        .await
        .unwrap()
    );
    // Recorded under the current verifier: it answers.
    verdict(&pool, draft, "pass", Some(&course_key("v2"))).await;
    assert!(
        !recheck_course_draft(
            &pool,
            draft,
            &proof,
            &job,
            crate::db::jobs::INTERACTIVE_PRIORITY
        )
        .await
        .unwrap()
    );
}

/// The site writes the record of an answered draft and the public scope of a verdict it
/// publishes, and nothing else of the cache; the worker owns the rest.
#[tokio::test]
async fn the_site_writes_only_answers_and_public_scopes() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let web = roles::as_role(&pool, roles::WEB).await;
    for sql in [
        "insert into input_cache_workers (worker_id, verifier_sha256, routes) values ('w', repeat('a', 64), '{}')",
        "delete from input_cache_workers",
        "insert into input_cache (verification_id, candidate_id, key_sha256, owner_sha256, verified_at)
         values (gen_random_uuid(), gen_random_uuid(), repeat('a', 64), repeat('a', 64), now())",
        "update input_cache set key_sha256 = repeat('b', 64)",
        "delete from input_cache",
        "update input_cache_hits set verification_id = gen_random_uuid()",
        "delete from input_cache_hits",
    ] {
        assert_eq!(
            roles::refused(&web, sql).await.as_deref(),
            roles::DENIED,
            "{sql}"
        );
    }
    for sql in [
        "update input_cache set public_sha256 = null where false",
        // The lookup locks the row it answers from.
        "select 1 from input_cache for share",
        "insert into input_cache_hits (candidate_id, verification_id, key_sha256,
             attestation_sha256, verified_at)
         select gen_random_uuid(), gen_random_uuid(), repeat('a', 64), repeat('a', 64), now()
         where false",
    ] {
        assert_eq!(roles::refused(&web, sql).await, None, "{sql}");
    }
    let worker = roles::as_role(&pool, roles::WORKER).await;
    for sql in [
        "insert into input_cache_workers (worker_id, verifier_sha256, routes) values ('w', repeat('a', 64), '{}')",
        "delete from input_cache_workers",
        "delete from input_cache",
    ] {
        assert_eq!(roles::refused(&worker, sql).await, None, "{sql}");
    }
}

/// Before and after, as CI runs them: a repeated native draft from enqueue to its verdict
/// visible, answered from the cache, against the same draft run by the queue (claim, record, read)
/// with a run that takes no time. A real run adds the steps themselves (ADR 0055, decision 1:
/// about 0.2 to 0.6 s a step for a course file, seconds for a pair). Written to the job's log and
/// summary.
#[tokio::test]
async fn latency_of_a_repeated_draft() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = account(&pool, "alice").await;
    // The isolated benchmark creates one seed and two drafts per round.
    use crate::db::account_limits::{self, Change, Limit, Target};
    account_limits::set(
        &pool,
        &Target::Account {
            id: alice.id,
            handle: None,
        },
        &Change {
            values: vec![(Limit::DraftsPerHour, 121)],
            plan: None,
            note: None,
        },
        "cache-benchmark",
    )
    .await
    .unwrap();
    let p = worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let first = push(&pool, &alice, "research", &proof).await;
    verdict(&pool, first.id, "pass", Some(&key_of(&p, &proof))).await;
    sqlx::query("update jobs set state = 'done'")
        .execute(&pool)
        .await
        .unwrap();
    let rounds = 60;
    let mut hit = Vec::new();
    let mut queued = Vec::new();
    for i in 0..rounds {
        let start = std::time::Instant::now();
        let d = push(&pool, &alice, &format!("hit-{i}"), &proof).await;
        assert_eq!(d.state, "verified");
        hit.push(start.elapsed());

        let start = std::time::Instant::now();
        let (id, _) =
            native::enqueue_with(&pool, &alice, &format!("run-{i}"), &proof, Reuse::Never)
                .await
                .unwrap();
        let job = crate::db::jobs::claim(&pool, "w", &["verify".into()], &["S".into()], 60)
            .await
            .unwrap()
            .expect("the draft's job");
        let mut tx = pool.begin().await.unwrap();
        assert!(
            crate::db::jobs::lock_running(&mut tx, job.id, "w", job.locked_at)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        verdict(&pool, id, "pass", Some(&key_of(&p, &proof))).await;
        crate::db::jobs::complete(&pool, job.id, "w").await.unwrap();
        assert_eq!(
            native::draft(&pool, alice.id, id).await.unwrap().state,
            "verified"
        );
        queued.push(start.elapsed());
    }
    let pct = |v: &mut Vec<std::time::Duration>, q: f64| {
        v.sort();
        v[((v.len() as f64 - 1.0) * q).round() as usize].as_secs_f64() * 1000.0
    };
    let line = format!(
        "identical-input cache, repeated native draft, enqueue to verdict visible ({rounds} rounds): \
         answered from the cache p50 {:.1} ms, p95 {:.1} ms; through the queue with a run of no \
         time p50 {:.1} ms, p95 {:.1} ms",
        pct(&mut hit, 0.5),
        pct(&mut hit, 0.95),
        pct(&mut queued, 0.5),
        pct(&mut queued, 0.95),
    );
    report(&line);
}

/// A repeated course check: the shared drafts answer as before, plus the verifier's check.
#[tokio::test]
async fn latency_of_a_repeated_course_check() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let course = account(&pool, "course").await;
    worker(&pool, "w1", "v1").await;
    let proof = revision("theorem proof : True := trivial");
    let (draft, _) = native::enqueue_with(&pool, &course, "lean", &proof, Reuse::Never)
        .await
        .unwrap();
    let job = format!("verify:{draft}:native");
    sqlx::query("update jobs set state = 'done' where idempotency_key = $1")
        .bind(&job)
        .execute(&pool)
        .await
        .unwrap();
    let course_prefix = prefix(
        &json!({"binary_sha256": "v1"}),
        &json!({"descriptor_sha256": "e"}),
        Request::Source { course: true },
    )
    .unwrap();
    verdict(&pool, draft, "pass", Some(&key_of(&course_prefix, &proof))).await;
    let rounds = 60;
    let (at, flag) = (
        crate::db::jobs::INTERACTIVE_PRIORITY,
        json!({"course": true}),
    );
    let (mut before, mut after) = (Vec::new(), Vec::new());
    for _ in 0..rounds {
        // What `learn::submit` did for a shared draft before: find it, then read its verdict.
        let start = std::time::Instant::now();
        let (same, created) =
            native::enqueue_at(&pool, &course, "lean", &proof, at, &flag, "learn")
                .await
                .unwrap();
        assert_eq!((same, created), (draft, false));
        assert_eq!(
            native::draft(&pool, course.id, same).await.unwrap().state,
            "verified"
        );
        before.push(start.elapsed());
        // And now: also check that the verdict is the current verifier's.
        let start = std::time::Instant::now();
        let (same, _) = native::enqueue_at(&pool, &course, "lean", &proof, at, &flag, "learn")
            .await
            .unwrap();
        assert!(
            !recheck_course_draft(&pool, same, &proof, &job, at)
                .await
                .unwrap()
        );
        assert_eq!(
            native::draft(&pool, course.id, same).await.unwrap().state,
            "verified"
        );
        after.push(start.elapsed());
    }
    let pct = |v: &mut Vec<std::time::Duration>, q: f64| {
        v.sort();
        v[((v.len() as f64 - 1.0) * q).round() as usize].as_secs_f64() * 1000.0
    };
    report(&format!(
        "identical-input cache, repeated course check, shared draft to verdict visible ({rounds} rounds): \
         before p50 {:.1} ms, p95 {:.1} ms; with the verifier's check p50 {:.1} ms, p95 {:.1} ms",
        pct(&mut before, 0.5),
        pct(&mut before, 0.95),
        pct(&mut after, 0.5),
        pct(&mut after, 0.95),
    ));
}

/// Into the test log, past the test harness's capture, and into the CI job's summary.
fn report(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
    if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY")
        && let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path)
    {
        let _ = writeln!(f, "{line}\n");
    }
}

#[tokio::test]
async fn stale_or_unpinned_workers_cannot_answer_a_pinned_web_release() {
    let Some(pool) = pool().await else { return };
    let mut conn = pool.acquire().await.unwrap();
    let mut routes = BTreeMap::from([("source:lean".to_string(), "answer".to_string())]);
    assert_eq!(
        prefixes_for_pin(&mut conn, "source:lean", Some("new"), Some("release"))
            .await
            .unwrap(),
        vec![""]
    );
    routes.insert("@worker".into(), "release".into());
    for (worker, pin, want) in [
        ("a", None, vec![""]),
        ("a", Some("new"), vec!["answer"]),
        ("b", Some("old"), vec!["", "answer"]),
    ] {
        if let Some(pin) = pin {
            routes.insert("@verify".into(), pin.to_string());
        }
        publish_routes(&pool, worker, &"a".repeat(64), &routes)
            .await
            .unwrap();
        assert_eq!(
            prefixes_for_pin(&mut conn, "source:lean", Some("new"), Some("release"))
                .await
                .unwrap(),
            want
        );
    }
    assert_eq!(
        prefixes_for_pin(&mut conn, "source:lean", Some("new"), Some("other-release"))
            .await
            .unwrap(),
        vec![""]
    );
    forget_worker(&pool, "a").await.unwrap();
    assert_eq!(
        prefixes_for_pin(&mut conn, "source:lean", Some("new"), Some("release"))
            .await
            .unwrap(),
        vec![""]
    );
}
