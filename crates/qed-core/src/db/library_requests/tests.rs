use super::*;
use crate::db::{jobs, roles::as_role, testdb};
use crate::package::{PACKAGE_BUILD_SCHEMA, Platform};

fn inputs(n: usize) -> Vec<u8> {
    BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: format!("Fixture{n}"),
        repository: "github.com/example/fixture".into(),
        commit: "c".repeat(40),
        subdirectory: String::new(),
        source_tree_sha256: "1".repeat(64),
        toolchain_manifest_sha256: "2".repeat(64),
        platform: Platform {
            os: "linux".into(),
            architecture: "amd64".into(),
            variant: String::new(),
        },
        build_profile_sha256: "3".repeat(64),
        dependency_edges: vec![],
        declared_inputs: vec![],
    }
    .canonical_bytes()
    .unwrap()
}

async fn counts(pool: &PgPool) -> (i64, i64) {
    sqlx::query_as("select (select count(*) from registry_library_requests), (select count(*) from jobs where kind = 'library')")
        .fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn concurrent_same_exact_inputs_share_one_durable_pending_request() {
    let Some(admin) = testdb::pool().await else {
        return;
    };
    let worker = as_role(&admin, "qed_worker_access").await;
    let ledger = PgLibraryRequests::new(worker, Scope::Public).unwrap();
    let exact = inputs(1);
    assert_eq!(ledger.find(&exact).await.unwrap(), None);
    let (a, b) = tokio::join!(ledger.request(&exact), ledger.request(&exact));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);
    assert_eq!(a.status(), LibraryRequestStatus::Pending);
    assert_eq!(a.key().key(), crate::sha256_hex(&exact));
    assert_eq!(ledger.find(&exact).await.unwrap(), Some(a.clone()));
    assert_eq!(counts(&admin).await, (1, 0));
    let stored: Vec<u8> = sqlx::query_scalar(
        "select build_inputs from registry_library_requests where request_id = $1",
    )
    .bind(a.request_id())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(stored, exact);
    let mut alternate = exact.clone();
    alternate.push(b' ');
    assert!(matches!(
        ledger.request(&alternate).await,
        Err(LibraryRequestError::Identity(_))
    ));
    assert_eq!(counts(&admin).await, (1, 0));
}

#[tokio::test]
async fn owner_scope_is_separate_from_public_and_other_owners() {
    let Some(admin) = testdb::pool().await else {
        return;
    };
    let worker = as_role(&admin, "qed_worker_access").await;
    let mut owners = Vec::new();
    for name in ["one", "two"] {
        let id: Uuid = sqlx::query_scalar(
            "insert into identities (kind, display_name) values ('person', $1) returning id",
        )
        .bind(name)
        .fetch_one(&admin)
        .await
        .unwrap();
        owners.push(Scope::Owner { owner_id: id });
    }
    let exact = inputs(1);
    let public = PgLibraryRequests::new(worker.clone(), Scope::Public).unwrap();
    let p = public.request(&exact).await.unwrap();
    let one = PgLibraryRequests::new(worker.clone(), owners[0]).unwrap();
    let two = PgLibraryRequests::new(worker.clone(), owners[1]).unwrap();
    assert_eq!(one.find(&exact).await.unwrap(), None);
    let a = one.request(&exact).await.unwrap();
    assert_eq!(two.find(&exact).await.unwrap(), None);
    let b = two.request(&exact).await.unwrap();
    assert_ne!(a.request_id(), b.request_id());
    assert_ne!(a.request_id(), p.request_id());
    assert_eq!(a.key().scope(), owners[0]);
    assert_eq!(b.key().scope(), owners[1]);
    assert_eq!(a.key().key(), p.key().key());
    assert!(
        PgLibraryRequests::new(
            worker.clone(),
            Scope::Owner {
                owner_id: Uuid::nil()
            }
        )
        .is_err()
    );
    let absent = PgLibraryRequests::new(
        worker,
        Scope::Owner {
            owner_id: Uuid::new_v4(),
        },
    )
    .unwrap();
    assert!(absent.request(&exact).await.is_err());
    assert_eq!(counts(&admin).await, (3, 0));
}

#[tokio::test]
async fn bounded_last_slot_is_atomic_and_duplicates_remain_idempotent() {
    let Some(admin) = testdb::pool().await else {
        return;
    };
    let worker = as_role(&admin, "qed_worker_access").await;
    let ledger = PgLibraryRequests::new(worker, Scope::Public).unwrap();
    let first = ledger.request(&inputs(0)).await.unwrap();
    for n in 1..MAX_PENDING_REQUESTS - 1 {
        ledger.request(&inputs(n)).await.unwrap();
    }
    let (a, b) = (
        inputs(MAX_PENDING_REQUESTS - 1),
        inputs(MAX_PENDING_REQUESTS),
    );
    let (r1, r2) = tokio::join!(ledger.request(&a), ledger.request(&b));
    assert!(matches!(
        (&r1, &r2),
        (Ok(_), Err(LibraryRequestError::Full)) | (Err(LibraryRequestError::Full), Ok(_))
    ));
    assert_eq!(ledger.request(&inputs(0)).await.unwrap(), first);
    assert_eq!(counts(&admin).await, (MAX_PENDING_REQUESTS as i64, 0));
}

#[tokio::test]
async fn pending_requests_do_not_enter_the_ordinary_queue() {
    let Some(admin) = testdb::pool().await else {
        return;
    };
    let worker = as_role(&admin, "qed_worker_access").await;
    let ledger = PgLibraryRequests::new(worker.clone(), Scope::Public).unwrap();
    let exact = inputs(1);
    let pending = ledger.request(&exact).await.unwrap();
    let verify = jobs::enqueue(&worker, jobs::NewJob::new("verify", serde_json::json!({})))
        .await
        .unwrap();
    let kind = ["library".into(), "verify".into()];
    let classes = ["S".into(), "M".into(), "L".into(), "XL".into()];
    assert!(
        jobs::claim_within(&worker, "w", &kind, &classes, 60, Some(0))
            .await
            .unwrap()
            .is_none()
    );
    let claim = jobs::claim_within(&worker, "w", &kind, &classes, 60, Some(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.id, verify);
    assert_eq!(jobs::release_expired(&worker, false).await.unwrap(), 0);
    assert_eq!(
        jobs::release_held(&worker, "w", "fixture shutdown", &[], false)
            .await
            .unwrap(),
        1
    );
    assert_eq!(ledger.find(&exact).await.unwrap(), Some(pending.clone()));
    assert_eq!(counts(&admin).await, (1, 0));
    let linked: Option<Uuid> =
        sqlx::query_scalar("select job_id from registry_library_requests where request_id = $1")
            .bind(pending.request_id())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(linked, None);
    assert!(
        sqlx::query("update registry_library_requests set job_id = $1, pending_slot = null")
            .bind(verify)
            .execute(&worker)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("update registry_library_requests set build_inputs = decode('00','hex')")
            .execute(&worker)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("delete from registry_library_requests")
            .execute(&worker)
            .await
            .is_err()
    );
    assert_eq!(ledger.find(&exact).await.unwrap(), Some(pending));
}

#[tokio::test]
async fn pending_rows_require_exact_identity_and_are_not_exposed_to_web_or_signer() {
    let Some(admin) = testdb::pool().await else {
        return;
    };
    let worker = as_role(&admin, "qed_worker_access").await;
    let ledger = PgLibraryRequests::new(worker.clone(), Scope::Public).unwrap();
    let exact = inputs(1);
    let _ = ledger.request(&exact).await.unwrap();
    for role in ["qed_web_access", "qed_signer_access"] {
        let role = as_role(&admin, role).await;
        assert!(
            sqlx::query("select build_inputs from registry_library_requests")
                .fetch_all(&role)
                .await
                .is_err()
        );
        assert!(sqlx::query("insert into registry_library_requests(scope_id,build_key,build_inputs,pending_slot) values ($1,$2,$3,2)")
            .bind(Uuid::nil()).bind(crate::sha256_hex(&inputs(2))).bind(inputs(2)).execute(&role).await.is_err());
    }
    // The same canonical bytes are bound to the SHA key independently in PG.
    assert!(sqlx::query("insert into registry_library_requests(scope_id,build_key,build_inputs,pending_slot) values ($1,$2,$3,2)")
        .bind(Uuid::nil()).bind(crate::sha256_hex(&inputs(2))).bind(inputs(3)).execute(&worker).await.is_err());
    // Direct inserts cannot use an occupied slot, an out-of-range slot or no slot.
    for slot in [Some(1_i16), Some(257_i16), None] {
        assert!(sqlx::query("insert into registry_library_requests(scope_id,build_key,build_inputs,pending_slot) values ($1,$2,$3,$4)")
            .bind(Uuid::nil()).bind(crate::sha256_hex(&inputs(2))).bind(inputs(2)).bind(slot).execute(&worker).await.is_err());
    }
    // No current role can skip the pending state by supplying a job link.
    let ordinary = jobs::enqueue(&worker, jobs::NewJob::new("verify", serde_json::json!({})))
        .await
        .unwrap();
    assert!(sqlx::query("insert into registry_library_requests(scope_id,build_key,build_inputs,job_id,pending_slot) values ($1,$2,$3,$4,null)")
        .bind(Uuid::nil()).bind(crate::sha256_hex(&inputs(2))).bind(inputs(2)).bind(ordinary).execute(&worker).await.is_err());
    assert_eq!(counts(&admin).await, (1, 0));
}
