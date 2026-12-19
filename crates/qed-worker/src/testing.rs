//! What the worker's database tests share: a fresh schema, an environment that is never run, a
//! pair to verify, and an App around them.

use std::path::Path;
use std::sync::Arc;

use qed_core::db::jobs;
use qed_verify::pipeline::Executor;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::app::App;

/// A pool on a fresh, migrated schema of the database at `DATABASE_URL`, or `None` without it.
pub async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = qed_core::db::connect(&url, 2, 60_000).await.unwrap();
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    // The schema names the pool's connections too, so that a test finds its own in
    // `pg_stat_activity`.
    let url =
        format!("{url}{sep}options=-csearch_path%3D{schema},public&application_name={schema}");
    let pool = qed_core::db::connect(&url, 4, 60_000).await.unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    Some(pool)
}

/// An environment `room-test` whose toolchain is never run.
fn environment(root: &Path) -> crate::config::Environments {
    environments(root, "room-test", "test")
}

/// The environment `id` of `toolchain` under `root`, whose toolchain is never run.
pub fn environments(root: &Path, id: &str, toolchain_pin: &str) -> crate::config::Environments {
    let env = root.join("environments");
    let toolchain = root.join("toolchain");
    std::fs::create_dir_all(&env).unwrap();
    std::fs::create_dir_all(toolchain.join("bin")).unwrap();
    std::fs::create_dir_all(toolchain.join("lib/lean")).unwrap();
    std::fs::write(toolchain.join("bin/lean"), "").unwrap();
    let reference = env.join("reference.json");
    std::fs::write(
        &reference,
        format!(
            r#"{{"toolchain":"{toolchain_pin}","lean_githash":"","export_sha256":"","constants":{{}}}}"#
        ),
    )
    .unwrap();
    std::fs::write(
        env.join(format!("env-{id}.json")),
        json!({"id": id, "toolchain": toolchain_pin, "toolchain_dir": toolchain,
            "exporter": toolchain.join("bin/lean"), "reference": reference,
            "kernel_profile": "test", "kernels": []})
        .to_string(),
    )
    .unwrap();
    crate::config::Environments::load(&env, false).unwrap()
}

/// A job of `kind` with `payload`, claimed by worker `w`, and claimed by it again once that
/// claim's lease ran out and the lease expiry put the job back: the earlier claim and the later.
pub async fn claimed_twice(
    pool: &PgPool,
    kind: &str,
    payload: serde_json::Value,
) -> (jobs::Job, jobs::Job) {
    let id = jobs::enqueue(pool, jobs::NewJob::new(kind, payload))
        .await
        .unwrap();
    let (kinds, classes) = ([kind.to_string()], ["M".to_string()]);
    let earlier = jobs::claim(pool, "w", &kinds, &classes, 60)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(earlier.id, id);
    sqlx::query("update jobs set lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(jobs::release_expired(pool, false).await.unwrap(), 1);
    let later = jobs::claim(pool, "w", &kinds, &classes, 60)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(later.id, id);
    assert_ne!(later.locked_at, earlier.locked_at);
    (earlier, later)
}

/// The state of the job `id`.
pub async fn job_state(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("select state from jobs where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// An App of worker `w` on `pool` whose steps go to `executor`, with the Kubernetes executor
/// `kube` when there is one, and the cost classes `classes` (`M=4`).
pub fn app(
    pool: &PgPool,
    root: &Path,
    executor: Arc<dyn Executor>,
    kube: Option<Arc<crate::kube::KubeExecutor>>,
    classes: &str,
) -> App {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let config = crate::config::Config::from_env_values(|name| match name {
        "DATABASE_URL" => Some("postgresql://localhost/unused".to_string()),
        "QED_WORKER_ID" => Some("w".into()),
        "QED_WORK_ROOT" => Some(work.display().to_string()),
        "QED_CLASSES" => Some(classes.into()),
        _ => None,
    })
    .unwrap();
    App {
        pool: pool.clone(),
        config,
        environments: environment(root),
        executor,
        kube,
        blobs: Arc::new(qed_core::blob::LocalBlobStore::new(root.join("blobs"))),
        signer: None,
        rekor: None,
        registry_packages: None,
        library_identities: Default::default(),
        library_replay: None,
        sent_alone: Default::default(),
        analyzer: qed_verify::pipeline::Analyzer::in_process(),
    }
}

/// A queued pair candidate in environment `room-test` with a verify job; returns the candidate
/// and the job.
pub async fn pair(pool: &PgPool, name: &str) -> (Uuid, Uuid) {
    queued(pool, name, jobs::NewJob::new("verify", json!({}))).await
}

/// A pair candidate as [`pair`] whose verify job is a check a person waits for: small, and in the
/// interactive band (`jobs::INTERACTIVE_PRIORITY`).
pub async fn check(pool: &PgPool, name: &str) -> (Uuid, Uuid) {
    let job = jobs::NewJob {
        priority: jobs::INTERACTIVE_PRIORITY,
        cost_class: "S",
        ..jobs::NewJob::new("verify", json!({}))
    };
    queued(pool, name, job).await
}

async fn queued(pool: &PgPool, name: &str, mut job: jobs::NewJob<'_>) -> (Uuid, Uuid) {
    sqlx::query(
        "insert into sources (id, name, kind) values ('s', 's', 'library') on conflict do nothing",
    )
    .execute(pool)
    .await
    .unwrap();
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, payload, state)
         values ('s', $1, 'pair', $2, 'queued') returning id",
    )
    .bind(name)
    .bind(json!({"environment": "room-test", "spec": {
        "kind": "pair", "source": "s", "external_id": name,
        "challenge": [{"module": "Challenge", "path": "Challenge.lean", "text": ""}],
        "solution": {"module": "QedSubmission", "path": "Solution.lean", "text": ""},
        "target": "target", "target_module": "Challenge"}}))
    .fetch_one(pool)
    .await
    .unwrap();
    job.payload = json!({"candidate": candidate});
    let job = jobs::enqueue(pool, job).await.unwrap();
    (candidate, job)
}

/// A standalone source of `lean` for `toolchain`, as a site sends it: the revision is the SHA-256 of
/// the compact JSON of the source with its fields in schema order (`qed.source/v1`, crate
/// `qed-source`). Built from that encoding, so the worker needs no dependency for its tests.
pub fn source_spec(toolchain: &str, lean: &str) -> qed_verify::spec::SourceSpec {
    use sha2::Digest;
    #[derive(serde::Serialize)]
    struct Source<'a> {
        schema: &'a str,
        toolchain: &'a str,
        lean: &'a str,
        citation: Option<()>,
    }
    let source = Source {
        schema: "qed.source/v1",
        toolchain,
        lean,
        citation: None,
    };
    let revision = hex::encode(sha2::Sha256::digest(serde_json::to_vec(&source).unwrap()));
    serde_json::from_value(json!({"revision": {"revision": revision, "source": source}}))
        .expect("a valid source")
}
