//! The replay loop on a stand-in library, with shell scripts in place of `qed-modcheck` and the
//! counted kernels. Needs `DATABASE_URL`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qed_core::db::library_replay as db;
use qed_verify::env::{Environment, KernelInput, KernelSpec, Reference};
use qed_verify::local::Sandbox;
use qed_verify::pipeline::LocalExecutor;

use super::*;

const IMAGE: &str = "ghcr.io/stubbi/qed-env@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

fn touch(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"olean").unwrap();
}

/// A library of seven modules: the umbrella `Pkg`, which declares nothing, `Pkg.A` of the module
/// system in five parts, and `Pkg.B` with `Pkg.B.C` under it.
fn library(root: &Path) -> PathBuf {
    let lib = root.join("env/lib/lean");
    for m in [
        "Pkg", "Pkg/A", "Pkg/B", "Pkg/B/C", "Pkg/D", "Pkg/E", "Other",
    ] {
        touch(&lib.join(format!("{m}.olean")));
    }
    for part in qed_verify::library_replay::PARTS {
        touch(&lib.join(format!("Pkg/A{part}")));
    }
    lib
}

/// The stand-in tools. `qed-modcheck --report` reports what the files are and one constant per
/// module, none in `Pkg` unless `$root/umbrella-declares` exists. A kernel rejects the target named
/// in `$root/reject-<kernel>`, as Lean's kernel says so, and exits 1 on the target named in
/// `$root/crash-<kernel>` with an uncaught exception that is no verdict.
fn tools(root: &Path) {
    let tools = root.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let r = root.display();
    script(
        &tools.join("qed-modcheck"),
        &format!(
            r#"[ "$1" = --report ] || exit 2
report=$2; shift 2
: > "$report"
for m in "$@"; do
  rel=$(printf '%s' "$m" | tr . /)
  f=${{LEAN_PATH%%:*}}/$rel
  [ -f "$f.olean" ] || exit 2
  if [ -f "$f.olean.private" ]; then parts=3; ms=true; else parts=1; ms=false; fi
  n=1
  if [ "$m" = Pkg ] && [ ! -e {r}/umbrella-declares ]; then n=0; fi
  printf '{{"module":"%s","parts":%s,"module_system":%s,"constants":%s}}\n' "$m" $parts $ms $n >> "$report"
done"#
        ),
    );
    for k in ["kernel-a", "kernel-b"] {
        script(
            &tools.join(k),
            &format!(
                r#"echo "$*" >> {r}/{k}.log
if [ -f {r}/reject-{k} ] && [ "$1" = "$(cat {r}/reject-{k})" ]; then
  echo "uncaught exception: while replaying declaration '$1.bad':"
  echo "(kernel) declaration type mismatch, '$1.bad' has type True but is expected to have type False"
  exit 1
fi
if [ -f {r}/crash-{k} ] && [ "$1" = "$(cat {r}/crash-{k})" ]; then
  echo "uncaught exception: failed to read file '$1.olean', invalid header"
  exit 1
fi
exit 0"#
            ),
        );
    }
}

fn environment(root: &Path) -> (Environment, Reference) {
    let tc = root.join("toolchain");
    std::fs::create_dir_all(tc.join("bin")).unwrap();
    std::fs::create_dir_all(tc.join("lib/lean")).unwrap();
    std::fs::write(tc.join("bin/lean"), "").unwrap();
    let lib = library(root);
    tools(root);
    let kernel = |name: &str, own: bool| KernelSpec {
        name: name.into(),
        input: KernelInput::Module,
        argv: vec![
            root.join("tools").join(name).display().to_string(),
            "{module}".into(),
        ],
        shared_module_imports: false,
        from: "stand-in".into(),
        version: "1".into(),
        counts: true,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: Some(name.into()),
        own,
    };
    let env = Environment {
        id: "v4.33.1-fc-test".into(),
        toolchain: "leanprover/lean4:v4.33.1".into(),
        toolchain_dir: tc,
        lean_path: vec![lib],
        read_only: vec![],
        packages: BTreeMap::from([("pkg".to_string(), "0".repeat(40))]),
        packages_dir: None,
        roots: vec![],
        exporter: root.join("tools/qed-modcheck"),
        module_check: Some(root.join("tools/qed-modcheck")),
        module_check_parts: true,
        reference: root.join("reference.json"),
        kernel_profile: "v4.33-module-replay+v4.36-advisory".into(),
        kernels: vec![kernel("kernel-a", true), kernel("kernel-b", false)],
        comparator: None,
        images: BTreeMap::from([("environment".to_string(), IMAGE.to_string())]),
        step_timeout_secs: 60,
    };
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: "819816b".into(),
        export_sha256: String::new(),
        constants: BTreeMap::new(),
    };
    (env, reference)
}

/// An App on `pool` whose only environment is the stand-in library, replayed with `max` modules
/// per root.
async fn app(pool: &sqlx::PgPool, root: &Path, max: usize) -> (App, Arc<Runtime>) {
    app_with(pool, root, max, Arc::new(LocalExecutor::new(Sandbox::None))).await
}

async fn app_with(
    pool: &sqlx::PgPool,
    root: &Path,
    max: usize,
    executor: Arc<dyn qed_verify::pipeline::Executor>,
) -> (App, Arc<Runtime>) {
    let mut app = crate::testing::app(pool, root, executor, None, "M=1");
    let (env, reference) = environment(root);
    qed_core::db::registry::upsert_environment(
        pool,
        &qed_core::db::registry::EnvironmentRow {
            id: &env.id,
            toolchain: &env.toolchain,
            packages: &serde_json::to_value(&env.packages).unwrap(),
            image_digest: None,
            kernels: &serde_json::json!([]),
            kernel_profile: &env.kernel_profile,
            reference_sha256: "r",
        },
    )
    .await
    .unwrap();
    app.environments.by_id = BTreeMap::from([(env.id.clone(), (env, reference, "r".into()))]);
    app.library_identities = identities(&app.environments);
    let setting = LibraryReplaySetting::On {
        environment: "v4.33.1-fc-test".into(),
        library_image: IMAGE.into(),
        mode: Mode::PerModule,
        modules_per_root: max,
    };
    let rt = Runtime::load(&setting, &app.library_identities).expect("a runtime");
    app.library_replay = Some(rt.clone());
    (app, rt)
}

async fn run_all(app: &App, rt: &Runtime) -> usize {
    let (_keep, cancel) = tokio::sync::watch::channel(false);
    let mut ran = 0;
    while next(app, rt, cancel.clone()).await.unwrap() {
        ran += 1;
        assert!(ran < 50, "the loop ends");
    }
    ran
}

async fn states(pool: &sqlx::PgPool, rt: &Runtime) -> BTreeMap<String, String> {
    db::roots(pool, &rt.identity.image_sha256, &rt.identity.kernels_sha256)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.outcome.root, r.outcome.state))
        .collect()
}

#[tokio::test]
async fn a_library_replay_runs_every_root_once_and_seals_a_set() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert_eq!(rt.identity.modules.len(), 7);
    assert_eq!(rt.reserved(), 1, "a planned replay holds one run's room");
    assert!(
        named_set(&app, &env).await.is_none(),
        "no set before the replay"
    );

    let ran = run_all(&app, &rt).await;
    assert_eq!(ran, rt.plan.len());
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
    assert!(
        s.contains_key("=Pkg"),
        "the umbrella is checked to declare nothing: {s:?}"
    );
    assert_eq!(rt.reserved(), 0, "a sealed replay holds no room");

    let r = named_set(&app, &env).await.expect("the run names the set");
    assert!(r.valid());
    assert_eq!(r.image, IMAGE);
    assert_eq!(r.modules, 7);
    assert_eq!(r.kernels, rt.identity.kernels.binaries());
    assert!(db::set_holds(&pool, &r).await.unwrap());
    // The set and every record are in the blob store under their digests.
    let blobs = t.path().join("blobs");
    let stored = |sha: &str| {
        walk(&blobs)
            .into_iter()
            .any(|p| p.to_string_lossy().ends_with(sha))
    };
    assert!(stored(&r.set_sha256));
    // Each kernel replayed each target once, in its own process.
    let a = std::fs::read_to_string(t.path().join("kernel-a.log")).unwrap();
    let mut targets: Vec<&str> = a.lines().collect();
    targets.sort();
    let mut planned: Vec<&str> = rt
        .plan
        .iter()
        .flat_map(|r| r.targets.iter().map(String::as_str))
        .collect();
    planned.sort();
    assert_eq!(targets, planned);
    assert!(!planned.contains(&"Pkg"), "the umbrella is no target");

    // Idempotent: nothing runs again.
    assert_eq!(run_all(&app, &rt).await, 0);
    let again = std::fs::read_to_string(t.path().join("kernel-a.log")).unwrap();
    assert_eq!(again, a);
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where root = '=Pkg'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let names: Vec<&str> = record["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["check:library-parts", "check:modules"]);
    assert_eq!(record["constants"], 0);
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    out
}

#[tokio::test]
async fn a_rejected_root_stops_the_replay_and_no_run_lists() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("reject-kernel-b"), "Other").unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    let failed: Vec<&String> = s
        .iter()
        .filter(|(_, v)| *v == "fail")
        .map(|(k, _)| k)
        .collect();
    assert_eq!(failed.len(), 1, "{s:?}");
    assert!(named_set(&app, &env).await.is_none());
    assert_eq!(rt.reserved(), 0, "a failed replay runs nothing more");
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where state = 'fail'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains("kernel:kernel-b"), "{reason}");
    assert!(
        reason.contains("(kernel) declaration type mismatch"),
        "{reason}"
    );
}

/// A kernel that exits 1 without a kernel verdict, as Lean does on a file it could not read under
/// memory pressure, gives no verdict on the library: its root is a fault, tried again until its
/// attempts run out, and never a final fail.
#[tokio::test]
async fn a_kernel_that_exits_1_without_a_verdict_faults_its_root() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("crash-kernel-b"), "Other").unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    for _ in 0..db::MAX_ATTEMPTS {
        run_all(&app, &rt).await;
        sqlx::query("update library_replays set run_after = now() where state = 'fault'")
            .execute(&pool)
            .await
            .unwrap();
    }
    let s = states(&pool, &rt).await;
    assert!(!s.values().any(|v| v == "fail"), "{s:?}");
    let rows = db::roots(
        &pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
    )
    .await
    .unwrap();
    let fault = rows
        .iter()
        .find(|r| r.outcome.state == "fault")
        .expect("a fault");
    assert_eq!(fault.attempts, db::MAX_ATTEMPTS);
    assert!(fault.outcome.modules.contains(&"Other".to_string()));
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where state = 'fault'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains("shows no kernel verdict"), "{reason}");
    assert!(named_set(&app, &env).await.is_none());
    // Each attempt ran the kernel again.
    let b = std::fs::read_to_string(t.path().join("kernel-b.log")).unwrap();
    let tried = b.lines().filter(|l| *l == "Other").count();
    assert_eq!(tried, db::MAX_ATTEMPTS as usize, "{b}");
}

#[tokio::test]
async fn a_module_with_some_parts_faults_its_root_until_attempts_run_out() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    // The n12 shape: a private part beside a module that is not of the module system.
    touch(&env.lean_path[0].join("Pkg/D.olean.private"));
    for _ in 0..db::MAX_ATTEMPTS {
        run_all(&app, &rt).await;
        sqlx::query("update library_replays set run_after = now() where state = 'fault'")
            .execute(&pool)
            .await
            .unwrap();
    }
    let rows = db::roots(
        &pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
    )
    .await
    .unwrap();
    let fault = rows
        .iter()
        .find(|r| r.outcome.state == "fault")
        .expect("a fault");
    assert_eq!(fault.attempts, db::MAX_ATTEMPTS);
    assert!(!fault.claimable);
    assert!(fault.outcome.modules.contains(&"Pkg.D".to_string()));
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where state = 'fault'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains(".olean.private"), "{reason}");
    assert!(named_set(&app, &env).await.is_none());
    assert_eq!(rt.reserved(), 0, "nothing is left that could run");
}

#[tokio::test]
async fn an_umbrella_that_declares_something_faults() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("umbrella-declares"), "").unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    assert_eq!(s["=Pkg"], "fault", "{s:?}");
    let reason: String =
        sqlx::query_scalar("select reason from library_replays where root = '=Pkg'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(reason.contains("declares 1 constants"), "{reason}");
}

#[tokio::test]
async fn a_running_root_keeps_its_jobs_and_a_stopped_worker_puts_it_back() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    let run_id = Uuid::new_v4();
    let row = db::Root {
        image_sha256: &rt.identity.image_sha256,
        kernels_sha256: &rt.identity.kernels_sha256,
        root: &root.root,
        modules_sha256: &sha,
        environment_id: &rt.identity.environment,
        kernel_profile: &rt.identity.kernels.kernel_profile,
        modules: &root.modules,
        mode: rt.mode.as_str(),
    };
    db::claim(&pool, &row, run_id, &app.config.worker_id, 60, 0)
        .await
        .unwrap()
        .unwrap();
    let running = crate::app::running_runs(&pool).await.unwrap();
    assert!(running.contains(&run_id.to_string()), "the reaper keeps it");
    // A worker that stops while a root runs puts it back without using the attempt.
    let (stop, cancel) = tokio::sync::watch::channel(false);
    stop.send(true).unwrap();
    let claim = db::Claim {
        attempt: 1,
        interruptions: 0,
        run_id,
        resumes: 0,
    };
    run_root(&app, &rt, root, run_id, claim, cancel)
        .await
        .unwrap();
    let rows = db::roots(
        &pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
    )
    .await
    .unwrap();
    let back = rows.iter().find(|r| r.outcome.root == root.root).unwrap();
    assert!(
        matches!(back.outcome.state.as_str(), "waiting" | "pass"),
        "{back:?}"
    );
    if back.outcome.state == "waiting" {
        assert_eq!(back.attempts, 0);
    }
    assert!(
        !crate::app::running_runs(&pool)
            .await
            .unwrap()
            .contains(&run_id.to_string())
    );
}

/// Once a planned root has faulted three times, no set can be sealed for this plan: the replay
/// ends without one. Its run room and the verify jobs it held are let go at once, and no other
/// root runs.
#[tokio::test]
async fn a_root_that_faults_for_good_ends_the_replay_and_lets_its_jobs_go() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    assert!(rt.plan.len() > 1, "other roots are left");
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    for _ in 0..db::MAX_ATTEMPTS {
        let run_id = Uuid::new_v4();
        let row = db::Root {
            image_sha256: &rt.identity.image_sha256,
            kernels_sha256: &rt.identity.kernels_sha256,
            root: &root.root,
            modules_sha256: &sha,
            environment_id: &rt.identity.environment,
            kernel_profile: &rt.identity.kernels.kernel_profile,
            modules: &root.modules,
            mode: rt.mode.as_str(),
        };
        db::claim(&pool, &row, run_id, &app.config.worker_id, 60, 0)
            .await
            .unwrap()
            .unwrap();
        let record = serde_json::json!({"root": root.root, "result": "fault"});
        let record_sha = qed_core::canonical::sha256_of(&record).unwrap();
        assert!(
            db::finish(
                &pool,
                run_id,
                &app.config.worker_id,
                "fault",
                "time limit",
                &record_sha,
                &record
            )
            .await
            .unwrap()
        );
        sqlx::query("update library_replays set run_after = now()")
            .execute(&pool)
            .await
            .unwrap();
    }
    // A verify job of the environment, held while the replay was pending.
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, payload, state)
         values ('s', 'e', 'pair', '{}', 'queued') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let job: Uuid =
        sqlx::query_scalar("insert into jobs (kind, payload) values ('verify', $1) returning id")
            .bind(serde_json::json!({"candidate": candidate.to_string()}))
            .fetch_one(&pool)
            .await
            .unwrap();
    let claimed = qed_core::db::jobs::claim(
        &pool,
        &app.config.worker_id,
        &["verify".to_string()],
        &["M".to_string()],
        60,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(claimed.id, job);
    assert!(
        db::hold_job(&pool, job, &app.config.worker_id, &rt.identity.environment)
            .await
            .unwrap()
    );
    assert_eq!(rt.reserved(), 1);

    assert_eq!(run_all(&app, &rt).await, 0, "no other root runs");
    assert_eq!(rt.reserved(), 0, "the replay holds no room");
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert!(!rt.holds(&env), "no job waits for it");
    let due: bool = sqlx::query_scalar("select run_after <= now() from jobs where id = $1")
        .bind(job)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(due, "the held job is due at once");
    let rows = db::roots(
        &pool,
        &rt.identity.image_sha256,
        &rt.identity.kernels_sha256,
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(!t.path().join("kernel-a.log").exists());
    assert!(named_set(&app, &env).await.is_none());
}

/// Production's worker restarted every 10 to 60 minutes on 13 and 14 Dec 2026, and each restart
/// left the running root to the next worker. Restarts say nothing about a root: after three in a
/// row on the same root, the next worker still runs it, and the replay seals its set.
#[tokio::test]
async fn worker_restarts_during_a_root_do_not_end_the_replay() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    let row = db::Root {
        image_sha256: &rt.identity.image_sha256,
        kernels_sha256: &rt.identity.kernels_sha256,
        root: &root.root,
        modules_sha256: &sha,
        environment_id: &rt.identity.environment,
        kernel_profile: &rt.identity.kernels.kernel_profile,
        modules: &root.modules,
        mode: rt.mode.as_str(),
    };
    // Each stopped worker claimed the root and never renewed its lease again.
    for stopped in 0..db::MAX_ATTEMPTS {
        let worker = format!("stopped-{stopped}");
        assert!(
            db::claim(&pool, &row, Uuid::new_v4(), &worker, 60, 0)
                .await
                .unwrap()
                .is_some()
        );
        sqlx::query(
            "update library_replays set lease_expires_at = now() - interval '1 second'
             where state = 'running'",
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
    let env = app.environments.by_id["v4.33.1-fc-test"].0.clone();
    assert!(named_set(&app, &env).await.is_some(), "the set is sealed");
    // The passing record says on which attempt it ran, and after how many cut-off runs.
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where root = $1")
            .bind(&root.root)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(record["schema"], "qed.library-replay/v2");
    assert_eq!(record["attempt"], 1);
    assert_eq!(record["interruptions"], db::MAX_ATTEMPTS);
}

/// Runs each step locally, except `kernel-a`, whose retry with more memory than a step asks for
/// finds no room in the cluster.
struct NoRoomForRetry {
    local: LocalExecutor,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for NoRoomForRetry {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        if cmd.argv.iter().any(|a| a.ends_with("kernel-a")) {
            return Err(crate::room::NoRoom {
                retry_memory: cmd.retry_memory,
                ..crate::room::NoRoom::new(
                    "no node took the step's pod in time",
                    std::time::Duration::ZERO,
                )
            }
            .into());
        }
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

/// A root whose step ran out of the step memory and found no room for its retry with 16 GiB would
/// repeat that without end. It goes back without using an attempt while it has interruptions
/// left; then the run ends with its record, a fault.
#[tokio::test]
async fn a_retry_without_room_puts_the_root_back_until_its_interruptions_are_used() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = Arc::new(NoRoomForRetry {
        local: LocalExecutor::new(Sandbox::None),
    });
    let (app, rt) = app_with(&pool, t.path(), 3, executor).await;
    let root = &rt.plan[0];
    assert!(!root.targets.is_empty(), "its kernels run");
    let (_keep, cancel) = tokio::sync::watch::channel(false);
    let row = || {
        let pool = pool.clone();
        let name = root.root.clone();
        async move {
            sqlx::query_as::<_, (String, i32, i32)>(
                "select state, attempts, interruptions from library_replays where root = $1",
            )
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert!(next(&app, &rt, cancel.clone()).await.unwrap());
    assert_eq!(row().await, ("waiting".to_string(), 0, 1));
    sqlx::query("update library_replays set interruptions = $1, run_after = now()")
        .bind(db::MAX_INTERRUPTIONS)
        .execute(&pool)
        .await
        .unwrap();
    assert!(next(&app, &rt, cancel.clone()).await.unwrap());
    assert_eq!(row().await, ("fault".to_string(), 1, db::MAX_INTERRUPTIONS));
    let reason: String = sqlx::query_scalar("select reason from library_replays where root = $1")
        .bind(&root.root)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(reason.contains("no node took the step's pod"), "{reason}");
}

/// Runs each step locally and keeps the memory it may run with once more.
struct RetryMemories {
    local: LocalExecutor,
    seen: std::sync::Mutex<Vec<(Vec<String>, Option<u64>)>>,
}

#[async_trait::async_trait]
impl qed_verify::pipeline::Executor for RetryMemories {
    async fn run(
        &self,
        cmd: qed_verify::local::Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        self.seen
            .lock()
            .unwrap()
            .push((cmd.argv.clone(), cmd.retry_memory));
        self.local.run(cmd, log).await
    }

    fn sandbox(&self) -> String {
        self.local.sandbox()
    }

    fn image(&self) -> String {
        self.local.image()
    }

    fn host(&self) -> String {
        self.local.host()
    }
}

/// A root's module check and kernel steps may run once more with 16 GiB when they use all of the
/// step memory (ADR 0048, decision 2): every step the executor runs for a root says so.
#[tokio::test]
async fn a_roots_steps_may_run_again_with_more_memory() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let executor = Arc::new(RetryMemories {
        local: LocalExecutor::new(Sandbox::None),
        seen: Default::default(),
    });
    let (app, rt) = app_with(&pool, t.path(), 3, executor.clone()).await;
    run_all(&app, &rt).await;
    let s = states(&pool, &rt).await;
    assert!(s.values().all(|v| v == "pass"), "{s:?}");
    let seen = executor.seen.lock().unwrap();
    let ran = |tool: &str| {
        seen.iter()
            .filter(|(argv, _)| argv.iter().any(|a| a.ends_with(tool)))
            .count()
    };
    assert_eq!(ran("qed-modcheck"), rt.plan.len());
    assert!(ran("kernel-a") > 0 && ran("kernel-b") > 0, "{seen:?}");
    for (argv, more) in seen.iter() {
        assert_eq!(
            *more,
            Some(qed_verify::library_replay::ROOT_RETRY_MEMORY_BYTES),
            "{argv:?}"
        );
    }
    assert_eq!(
        qed_verify::library_replay::ROOT_RETRY_MEMORY_BYTES,
        16 << 30
    );
}

/// A root's run cut off because its worker was told to stop (a deploy, SIGTERM) is put back
/// without a record. It counts as an interruption, so the root's passing record says so. From the
/// round-2 security review of stubbi/qed#279.
#[tokio::test]
async fn a_record_counts_a_run_cut_off_by_a_stopping_worker() {
    let Some(pool) = crate::testing::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let (app, rt) = app(&pool, t.path(), 3).await;
    let root = &rt.plan[0];
    let sha = root.modules_sha256();
    let row = db::Root {
        image_sha256: &rt.identity.image_sha256,
        kernels_sha256: &rt.identity.kernels_sha256,
        root: &root.root,
        modules_sha256: &sha,
        environment_id: &rt.identity.environment,
        kernel_profile: &rt.identity.kernels.kernel_profile,
        modules: &root.modules,
        mode: rt.mode.as_str(),
    };
    let run_id = Uuid::new_v4();
    let claim = db::claim(&pool, &row, run_id, &app.config.worker_id, 60, 0)
        .await
        .unwrap()
        .unwrap();
    let (stop, cancel) = tokio::sync::watch::channel(false);
    stop.send(true).unwrap();
    run_root(&app, &rt, root, run_id, claim, cancel)
        .await
        .unwrap();
    let state: String = sqlx::query_scalar("select state from library_replays where root = $1")
        .bind(&root.root)
        .fetch_one(&pool)
        .await
        .unwrap();
    if state == "pass" {
        // The root finished before the stop reached it; nothing was cut off.
        return;
    }
    assert_eq!(state, "waiting", "the run was cut off");
    sqlx::query("update library_replays set run_after = now() where state = 'waiting'")
        .execute(&pool)
        .await
        .unwrap();
    run_all(&app, &rt).await;
    let record: serde_json::Value =
        sqlx::query_scalar("select record from library_replays where root = $1")
            .bind(&root.root)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(record["result"], "pass");
    assert_eq!(
        record["interruptions"], 1,
        "one run of the root was cut off when its worker stopped"
    );
    assert_eq!(record["attempt"], 1);
}
