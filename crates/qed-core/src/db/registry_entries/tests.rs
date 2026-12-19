//! Registry entries against Postgres: scopes, the closure limit, counting and
//! `entry_not_counted`, the cascade under a `may_accept` record, and a withdrawal.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, Ordering};

use super::super::testdb;
use super::*;
use crate::registry_entries::counting::{Effect, LibraryImage, Reason};

const E: &str = "v4.33.1-fc-e";
const S: &str = "v4.33.1-fc-s";
const IMAGE: &str = "ghcr.io/stubbi/qed-env@sha256:e";
const NEW_IMAGE: &str = "ghcr.io/stubbi/qed-env@sha256:s";

fn h(c: char) -> String {
    c.to_string().repeat(64)
}

fn verifier() -> String {
    h('9')
}

static N: AtomicU32 = AtomicU32::new(1);

/// A name table that has `Lib.c` with closure hash `lib_c`, and declares `declares`.
struct Table {
    digest: &'static str,
    lib_c: String,
    declares: BTreeSet<String>,
}

impl LibraryImage for Table {
    fn digest(&self) -> &str {
        self.digest
    }
    fn closure_sha256(&self, module: &str, name: &str) -> Option<String> {
        (module == "Lib" && name == "Lib.c").then(|| self.lib_c.clone())
    }
    fn name_conflict(&self, c: &ConstantFacts) -> Option<String> {
        self.declares.get(&c.name).cloned()
    }
}

fn table(digest: &'static str, lib_c: char) -> Table {
    Table {
        digest,
        lib_c: h(lib_c),
        declares: BTreeSet::new(),
    }
}

fn link<'a>(environment: &str, earlier: &[&str], image: &'a Table) -> Link<'a> {
    Link {
        environment: environment.into(),
        earlier: earlier.iter().map(|e| e.to_string()).collect(),
        image,
    }
}

struct Fx {
    pool: PgPool,
    alice: Uuid,
    bob: Uuid,
    gate: ExportChecks,
}

async fn fixture() -> Option<Fx> {
    let pool = testdb::pool().await?;
    for env in [E, S] {
        sqlx::query(
            "insert into environments (id, toolchain) values ($1, 'leanprover/lean4:v4.33.1')",
        )
        .bind(env)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for name in ["alice", "bob"] {
        let id: Uuid = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name) values ('person', $1, $2)
             returning id",
        )
        .bind(format!("qed:{name}"))
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        ids.push(id);
    }
    Some(Fx {
        pool,
        alice: ids[0],
        bob: ids[1],
        gate: ExportChecks::parse(&format!("{E},{S}")).unwrap(),
    })
}

impl Fx {
    /// A sealed verification in `environment` of a candidate `owner` asked for with `visibility`.
    async fn verification(&self, owner: Uuid, visibility: &str, environment: &str) -> Uuid {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let candidate: Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, visibility, owner_id)
             values ('s', $1, 'pair', $2, $3) returning id",
        )
        .bind(format!("c{n}"))
        .bind(visibility)
        .bind(owner)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        sqlx::query_scalar(
            "insert into verifications (candidate_id, environment_id, verifier_version,
                 started_at, finished_at, result, attestation, attestation_sha256, visibility,
                 owner_id)
             values ($1, $2, 'test', now(), now(), 'pass', '{}', $3, $4, $5) returning id",
        )
        .bind(candidate)
        .bind(environment)
        .bind(format!("{n:064x}"))
        .bind(visibility)
        .bind((visibility == "private").then_some(owner))
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Record `m`, committing only when it is recorded.
    async fn record(&self, m: &NewModule) -> Result<Recorded, RecordError> {
        self.record_with(m, &Limits::INITIAL).await
    }

    async fn record_with(&self, m: &NewModule, limits: &Limits) -> Result<Recorded, RecordError> {
        let mut tx = self.pool.begin().await.unwrap();
        let r = record_module(&mut tx, &self.gate, limits, m).await;
        if r.is_ok() {
            tx.commit().await.unwrap();
        }
        r
    }

    /// A module of `owner`'s with one theorem `name`, `bytes` long, importing `imports`.
    async fn module(
        &self,
        owner: Uuid,
        visibility: &str,
        namespace: &str,
        lean_module: &str,
        name: &str,
        imports: &[&Recorded],
    ) -> NewModule {
        NewModule {
            environment: E.into(),
            image_digest: IMAGE.into(),
            name_table_sha256: h('7'),
            lean_module: lean_module.into(),
            imports: std::iter::once(Import::Library("Lib".into()))
                .chain(
                    imports
                        .iter()
                        .map(|r| Import::Registry(r.module_sha256.clone())),
                )
                .collect(),
            namespace: namespace.into(),
            entries: vec![theorem(name, 64)],
            verification_id: self.verification(owner, visibility, E).await,
            verifier_sha256: verifier(),
            kernels: kernels("lc", "l4l"),
        }
    }
}

/// `m` with its one theorem `bytes` long.
fn sized(mut m: NewModule, bytes: usize) -> NewModule {
    let name = m.entries[0].constants[0].name.clone();
    m.entries[0] = theorem(&name, bytes);
    m
}

fn theorem(name: &str, bytes: usize) -> Entry {
    let head = format!("#THM {name}\n");
    let pad = bytes.saturating_sub(head.len());
    Entry {
        environment: E.into(),
        kind: EntryKind::Theorem,
        levels: vec![],
        constants: vec![Constant {
            name: name.into(),
            kind: ConstantKind::Theorem,
            type_sha256: h('1'),
            value_sha256: Some(h('2')),
            statement_sha256: Some(h('3')),
        }],
        form: "qed.canonical-export/v1".into(),
        lines: format!("{head}{}", "x".repeat(pad)),
        library: vec![LibraryRef {
            module: "Lib".into(),
            name: "Lib.c".into(),
            closure_sha256: h('c'),
        }],
        entries: vec![],
        closure_sha256: h('4'),
        axioms: vec!["propext".into()],
        statement: false,
        copy: false,
    }
}

/// Two counted kernels whose binaries are named after `a` and `b`.
fn kernels(a: &str, b: &str) -> Vec<KernelResult> {
    [("qed-leanchecker", a), ("qed-lean4lean", b)]
        .iter()
        .map(|(k, bin)| KernelResult {
            kernel: (*k).into(),
            binary_sha256: crate::sha256_hex(bin.as_bytes()),
            kernel_build_sha256: crate::sha256_hex(format!("build-{bin}").as_bytes()),
            parser: format!("{k}@0000000:src/export.rs"),
            accepted: true,
            cpu_ms: 120,
        })
        .collect()
}

fn binary(name: &str) -> String {
    crate::sha256_hex(name.as_bytes())
}

fn defect(id: &str, effect: Effect, affects: &[String]) -> Defect {
    Defect {
        id: id.into(),
        effect,
        affects: affects.iter().cloned().collect(),
    }
}

fn export(bytes: u64) -> Sizes {
    Sizes {
        bytes,
        lines: 1,
        declarations: 1,
        modules: 0,
    }
}

macro_rules! fixture {
    () => {
        match fixture().await {
            Some(f) => f,
            None => {
                eprintln!("DATABASE_URL not set; skipped");
                return;
            }
        }
    };
}

/// A private module is its owner's alone: by hash, by name, as an import and through a closure,
/// another account gets what a module that does not exist gives. A public request sees public
/// modules only, its owner's own private ones included.
#[tokio::test]
async fn private_entries_never_resolve_for_another_account() {
    let fx = fixture!();
    let (alice, bob) = (fx.alice, fx.bob);
    let p = fx
        .record(
            &fx.module(alice, "private", "alice/drafts", "Draft.A", "A.secret", &[])
                .await,
        )
        .await
        .unwrap();
    let q = fx
        .record(
            &fx.module(alice, "public", "alice/public", "Pub.B", "B.open", &[])
                .await,
        )
        .await
        .unwrap();
    let mine = Scope::Owner(alice);
    let theirs = Scope::Owner(bob);
    let missing = h('e');

    assert!(
        find_module(&fx.pool, mine, &p.module_sha256)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        resolve_name(&fx.pool, mine, "alice/drafts", "A.secret")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        resolve_module(&fx.pool, mine, "alice/drafts", "Draft.A")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        find_entry(&fx.pool, mine, &p.entries[0])
            .await
            .unwrap()
            .is_some()
    );
    for scope in [theirs, Scope::Public] {
        assert_eq!(
            find_module(&fx.pool, scope, &p.module_sha256)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            find_entry(&fx.pool, scope, &p.entries[0]).await.unwrap(),
            None
        );
        assert_eq!(
            resolve_name(&fx.pool, scope, "alice/drafts", "A.secret")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            resolve_module(&fx.pool, scope, "alice/drafts", "Draft.A")
                .await
                .unwrap(),
            None
        );
        // The same response as a hash that does not exist, word for word.
        let seen = closure(
            &fx.pool,
            scope,
            std::slice::from_ref(&p.module_sha256),
            export(1),
            &Limits::INITIAL,
        )
        .await
        .unwrap_err();
        let none = closure(
            &fx.pool,
            scope,
            std::slice::from_ref(&missing),
            export(1),
            &Limits::INITIAL,
        )
        .await
        .unwrap_err();
        assert_eq!(seen.code(), "registry_module_unknown");
        assert_eq!(
            seen.to_string().replace(&p.module_sha256, "<hash>"),
            none.to_string().replace(&missing, "<hash>")
        );
        assert_eq!(seen.next_step(), none.next_step());
        // Public modules resolve for everyone.
        let q_ref = find_module(&fx.pool, scope, &q.module_sha256)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (q_ref.visibility.as_str(), q_ref.namespace.as_str()),
            ("public", "alice/public")
        );
        assert!(
            resolve_name(&fx.pool, scope, "alice/public", "B.open")
                .await
                .unwrap()
                .is_some()
        );
    }

    // A public result never rests on a private entry: a public run cannot import one.
    let public_on_private = fx
        .module(alice, "public", "alice/public", "Pub.C", "C.open", &[&p])
        .await;
    assert!(matches!(
        fx.record(&public_on_private).await,
        Err(RecordError::UnknownImport(h)) if h == p.module_sha256
    ));
    // Bob's identical private declaration is his own entry; Alice's scope holds hers once.
    let bobs = fx
        .record(
            &fx.module(bob, "private", "bob/drafts", "Draft.A", "A.secret", &[])
                .await,
        )
        .await
        .unwrap();
    assert_eq!(bobs.module_sha256, p.module_sha256);
    assert_eq!(
        find_module(&fx.pool, theirs, &p.module_sha256)
            .await
            .unwrap()
            .unwrap()
            .namespace,
        "bob/drafts"
    );
    let again = fx
        .module(
            alice,
            "private",
            "alice/drafts2",
            "Draft.A",
            "A.secret",
            &[],
        )
        .await;
    assert!(matches!(
        fx.record(&again).await,
        Err(RecordError::ModuleExists(_))
    ));
    // A namespace belongs to the account whose name it starts with.
    let squat = fx
        .module(bob, "private", "alice/x", "Draft.Z", "Z.z", &[])
        .await;
    assert!(matches!(
        fx.record(&squat).await,
        Err(RecordError::NamespaceNotOwned(_))
    ));
}

/// A namespace binds a Lean module name and a declaration name once, for good.
#[tokio::test]
async fn a_namespace_binds_each_name_once() {
    let fx = fixture!();
    let a = fx.alice;
    fx.record(
        &fx.module(a, "private", "alice/pr-1", "Sol", "OMA.solution", &[])
            .await,
    )
    .await
    .unwrap();
    let mut same_name = fx
        .module(a, "private", "alice/pr-1", "Sol2", "OMA.solution", &[])
        .await;
    same_name.entries[0].lines.push('y');
    assert!(matches!(
        fx.record(&same_name).await,
        Err(RecordError::NameBound(n)) if n == "OMA.solution"
    ));
    let same_module = fx
        .module(a, "private", "alice/pr-1", "Sol", "OMA.other", &[])
        .await;
    assert!(matches!(
        fx.record(&same_module).await,
        Err(RecordError::ModuleNameBound(_))
    ));
    // Another namespace, the unit of work Left to Solve uses per pull request, binds it again.
    let mut next = fx
        .module(a, "private", "alice/pr-2", "Sol", "OMA.solution", &[])
        .await;
    next.entries[0].lines.push('z');
    fx.record(&next).await.unwrap();
}

/// Decision 1 holds for the whole closure, read from stored sizes: a chain of 100 private
/// modules, each well within the limits, together with a submission's export goes over 16 MiB
/// and is refused at intake with the closure's size. The module limit holds at record and at
/// intake. A union of overlapping closures is counted once.
#[tokio::test]
async fn the_closure_limit_covers_a_chain_of_private_modules() {
    let fx = fixture!();
    let a = fx.alice;
    let each = 160 << 10;
    let mut chain: Vec<Recorded> = Vec::new();
    for i in 0..100 {
        let imports: Vec<&Recorded> = chain.last().into_iter().collect();
        let m = fx
            .module(
                a,
                "private",
                "alice/chain",
                &format!("Chain.M{i}"),
                &format!("T{i}"),
                &imports,
            )
            .await;
        let m = sized(m, each);
        chain.push(fx.record(&m).await.unwrap());
    }
    let last = chain.last().unwrap();
    let scope = Scope::Owner(a);
    let row: (i64, i32, i32) = sqlx::query_as(
        "select closure_bytes, closure_modules, depth from registry_modules where module_sha256 = $1",
    )
    .bind(&last.module_sha256)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(row, (100 * each as i64, 99, 99));

    let within = closure(
        &fx.pool,
        scope,
        std::slice::from_ref(&last.module_sha256),
        export(1000),
        &Limits::INITIAL,
    )
    .await
    .unwrap();
    assert_eq!(within.modules().len(), 100);
    assert_eq!(within.sizes().bytes, 100 * each as u64 + 1000);
    // Import order: each module after the one it imports.
    assert_eq!(within.modules()[0].lean_module, "Chain.M0");
    assert_eq!(within.modules()[99].lean_module, "Chain.M99");

    let over = 16 * 1024 * 1024 - 100 * each as u64 + 1;
    match closure(
        &fx.pool,
        scope,
        std::slice::from_ref(&last.module_sha256),
        export(over),
        &Limits::INITIAL,
    )
    .await
    {
        Err(IntakeError::OverLimit(e)) => {
            assert_eq!(e.sizes.bytes, (16 << 20) + 1);
            assert_eq!(e.sizes.modules, 100);
            assert!(
                e.to_string().contains(&format!("{} bytes", (16 << 20) + 1)),
                "{e}"
            );
        }
        other => panic!("{other:?}"),
    }

    // Two imports whose closures overlap: their sums exceed the limit, their union does not.
    let tight = Limits {
        modules: 101,
        ..Limits::INITIAL
    };
    let side = fx
        .module(
            a,
            "private",
            "alice/chain",
            "Chain.Side",
            "Side",
            &[&chain[98]],
        )
        .await;
    let side = fx.record(&side).await.unwrap();
    let both = closure(
        &fx.pool,
        scope,
        &[last.module_sha256.clone(), side.module_sha256.clone()],
        export(1),
        &tight,
    )
    .await
    .unwrap();
    assert_eq!(both.modules().len(), 101);
    let fewer = Limits {
        modules: 100,
        ..tight
    };
    assert!(matches!(
        closure(&fx.pool, scope, &[last.module_sha256.clone(), side.module_sha256.clone()], export(1), &fewer).await,
        Err(IntakeError::OverLimit(e)) if e.limit == crate::registry_entries::Limit::Modules
    ));
    // The module limit at record time.
    let child = fx
        .module(a, "private", "alice/chain", "Chain.Child", "Child", &[last])
        .await;
    assert!(matches!(
        fx.record_with(
            &child,
            &Limits {
                modules: 99,
                ..Limits::INITIAL
            }
        )
        .await,
        Err(RecordError::OverLimit(_))
    ));
}

/// Decision 6: a module counts where it was made and in later links of its chain, until a
/// library constant it names changes or a re-check rejects it; `entry_not_counted` names why.
#[tokio::test]
async fn counting_follows_the_chain_the_image_and_rechecks() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx
        .record(&fx.module(a, "public", "alice/lib", "Lib.X", "X", &[]).await)
        .await
        .unwrap();
    let y = fx
        .record(
            &fx.module(a, "public", "alice/lib", "Lib.Y", "Y", &[&x])
                .await,
        )
        .await
        .unwrap();
    let scope = Scope::Public;
    let c = closure(
        &fx.pool,
        scope,
        std::slice::from_ref(&y.module_sha256),
        export(1),
        &Limits::INITIAL,
    )
    .await
    .unwrap();
    let same = table(IMAGE, 'c');
    let v = verifier();
    assert_eq!(
        counting(&fx.pool, &c, &link(E, &[], &same), &[], &v)
            .await
            .unwrap(),
        vec![]
    );
    // Decision 13: a successor counts it at once.
    assert_eq!(
        counting(&fx.pool, &c, &link(S, &[E], &same), &[], &v)
            .await
            .unwrap()
            .len(),
        2,
        "trusted checks are due in S"
    );
    // Outside the chain it does not count.
    let other = counting(&fx.pool, &c, &link(S, &[], &same), &[], &v)
        .await
        .unwrap_err();
    assert_eq!(other.code(), "entry_not_counted");

    // A successor whose image changed Lib.c: X waits for S's re-check, and Y with it.
    let changed = table(NEW_IMAGE, 'd');
    match counting(&fx.pool, &c, &link(S, &[E], &changed), &[], &v).await {
        Err(IntakeError::NotCounted(n)) => {
            assert_eq!(n.findings.len(), 2);
            assert_eq!(n.findings[0].module_sha256, x.module_sha256);
            assert_eq!(
                n.findings[0].reason,
                Reason::LibraryChanged {
                    entry: "X".into(),
                    constant: "Lib.c".into()
                }
            );
            assert!(n.to_string().contains("Lib.c"), "{n}");
        }
        other => panic!("{other:?}"),
    }
    // S's kernels re-check both with S's image; then they count there.
    for r in [&x, &y] {
        let mut tx = fx.pool.begin().await.unwrap();
        record_check(
            &mut tx,
            r.id,
            &NewCheck {
                verification_id: fx.verification(a, "public", S).await,
                environment: S.into(),
                image_digest: NEW_IMAGE.into(),
                verifier_sha256: v.clone(),
                kernels: kernels("lc", "l4l"),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    assert!(
        counting(&fx.pool, &c, &link(S, &[E], &changed), &[], &v)
            .await
            .is_ok()
    );

    // A rejection in a re-check takes X back, with Y, whose closure holds it.
    let mut tx = fx.pool.begin().await.unwrap();
    let mut rejecting = kernels("lc", "l4l-new");
    rejecting[1].accepted = false;
    let rv = fx.verification(a, "public", S).await;
    record_check(
        &mut tx,
        x.id,
        &NewCheck {
            verification_id: rv,
            environment: S.into(),
            image_digest: IMAGE.into(),
            verifier_sha256: v.clone(),
            kernels: rejecting,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    match module_counting(&fx.pool, y.id, &link(S, &[E], &same), &[], &v).await {
        Err(IntakeError::NotCounted(n)) => {
            assert_eq!(n.subject.as_deref(), Some(y.module_sha256.as_str()));
            assert_eq!(n.findings.len(), 1);
            assert!(matches!(&n.findings[0].reason,
                Reason::Rejected { verification_id, .. } if *verification_id == rv));
            assert!(n.to_string().contains("rests on Lib.X"), "{n}");
        }
        other => panic!("{other:?}"),
    }

    // Trusted checks under a new verifier are due once, and a refusal is recorded per verifier.
    let v2 = h('8');
    let fresh = fx
        .record(&fx.module(a, "public", "alice/lib", "Lib.Z", "Z", &[]).await)
        .await
        .unwrap();
    let cz = closure(
        &fx.pool,
        scope,
        std::slice::from_ref(&fresh.module_sha256),
        export(1),
        &Limits::INITIAL,
    )
    .await
    .unwrap();
    let due = counting(&fx.pool, &cz, &link(E, &[], &same), &[], &v2)
        .await
        .unwrap();
    assert_eq!(
        due,
        vec![Due {
            id: fresh.id,
            module_sha256: fresh.module_sha256.clone()
        }]
    );
    record_trusted_check(&fx.pool, fresh.id, &v2, E, Err("a name is declared twice"))
        .await
        .unwrap();
    record_trusted_check(&fx.pool, fresh.id, &v2, E, Ok(()))
        .await
        .unwrap();
    match counting(&fx.pool, &cz, &link(E, &[], &same), &[], &v2).await {
        Err(IntakeError::NotCounted(n)) => assert!(matches!(
            &n.findings[0].reason,
            Reason::TrustedCheckRefused { verifier, reason } if *verifier == v2 && reason == "a name is declared twice"
        )),
        other => panic!("{other:?}"),
    }
}

/// Decision 13: a `may_accept` record against a binary that accepted X takes back X and
/// everything whose closure held it, at once; a module beside it keeps counting. A re-check by
/// unaffected kernels in a successor counts there.
#[tokio::test]
async fn a_may_accept_record_takes_back_everything_whose_closure_held_it() {
    let fx = fixture!();
    let a = fx.alice;
    let mut xm = fx.module(a, "public", "alice/lib", "Lib.X", "X", &[]).await;
    xm.kernels = kernels("lc", "l4l-bad");
    let x = fx.record(&xm).await.unwrap();
    let y = fx
        .record(
            &fx.module(a, "public", "alice/lib", "Lib.Y", "Y", &[&x])
                .await,
        )
        .await
        .unwrap();
    let z = fx
        .record(
            &fx.module(a, "private", "alice/pr-1", "Sol", "OMA.solution", &[&y])
                .await,
        )
        .await
        .unwrap();
    let w = fx
        .record(&fx.module(a, "public", "alice/lib", "Lib.W", "W", &[]).await)
        .await
        .unwrap();
    let r = defect("qed-defect-1", Effect::MayAccept, &[binary("l4l-bad")]);
    let same = table(IMAGE, 'c');
    let v = verifier();
    let l = link(E, &[], &same);

    let touched = touched_by(&fx.pool, &r, None, 100).await.unwrap();
    let ids: Vec<ModuleId> = touched.iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![x.id, y.id, z.id]);
    assert_eq!(touched[2].scope_owner, Some(a));
    let runs: Vec<Uuid> = sqlx::query_scalar(
        "select verification_id from registry_modules where id = any($1) order by id",
    )
    .bind(ids.iter().map(|i| i.0).collect::<Vec<_>>())
    .fetch_all(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        touched
            .iter()
            .map(|t| t.verification_id)
            .collect::<Vec<_>>(),
        runs
    );
    // Pages.
    let page = touched_by(&fx.pool, &r, Some(x.id), 1).await.unwrap();
    assert_eq!(page.iter().map(|t| t.id).collect::<Vec<_>>(), vec![y.id]);

    for m in [x.id, y.id, z.id] {
        match module_counting(&fx.pool, m, &l, std::slice::from_ref(&r), &v).await {
            Err(IntakeError::NotCounted(n)) => {
                assert_eq!(n.findings.len(), 1, "only X fails on its own account");
                assert_eq!(n.findings[0].module_sha256, x.module_sha256);
                assert_eq!(
                    n.findings[0].reason,
                    Reason::MayAccept {
                        records: vec!["qed-defect-1".into()]
                    }
                );
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(
        module_counting(&fx.pool, w.id, &l, std::slice::from_ref(&r), &v)
            .await
            .is_ok()
    );
    // At intake, an import of Z is refused with entry_not_counted, naming X.
    let c = closure(
        &fx.pool,
        Scope::Owner(a),
        std::slice::from_ref(&z.module_sha256),
        export(1),
        &Limits::INITIAL,
    )
    .await
    .unwrap();
    let e = counting(&fx.pool, &c, &l, std::slice::from_ref(&r), &v)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "entry_not_counted");
    assert!(
        e.to_string().contains("Lib.X") && e.to_string().contains("qed-defect-1"),
        "{e}"
    );

    // S's unaffected kernels re-check X: it counts in S, and still not in E.
    let mut tx = fx.pool.begin().await.unwrap();
    record_check(
        &mut tx,
        x.id,
        &NewCheck {
            verification_id: fx.verification(a, "public", S).await,
            environment: S.into(),
            image_digest: IMAGE.into(),
            verifier_sha256: v.clone(),
            kernels: kernels("lc", "l4l-fixed"),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(
        module_counting(
            &fx.pool,
            z.id,
            &link(S, &[E], &same),
            std::slice::from_ref(&r),
            &v
        )
        .await
        .is_ok()
    );
    assert!(
        module_counting(&fx.pool, z.id, &l, std::slice::from_ref(&r), &v)
            .await
            .is_err()
    );
}

/// A record that withdraws a defect gives back what it took, except what another active record
/// still holds (ADR 0052, decision 5).
#[tokio::test]
async fn a_withdrawal_gives_back_only_what_no_other_record_holds() {
    let fx = fixture!();
    let a = fx.alice;
    let mut xm = fx.module(a, "public", "alice/lib", "Lib.X", "X", &[]).await;
    xm.kernels = kernels("lc", "l4l-1");
    let x = fx.record(&xm).await.unwrap();
    let mut wm = fx.module(a, "public", "alice/lib", "Lib.W", "W", &[]).await;
    wm.kernels = kernels("lc-2", "l4l-2");
    let w = fx.record(&wm).await.unwrap();
    let y = fx
        .record(
            &fx.module(a, "public", "alice/lib", "Lib.Y", "Y", &[&x])
                .await,
        )
        .await
        .unwrap();
    let both = fx
        .record(
            &fx.module(a, "public", "alice/lib", "Lib.XW", "XW", &[&x, &w])
                .await,
        )
        .await
        .unwrap();
    let r1 = defect("r1", Effect::MayAccept, &[binary("l4l-1")]);
    let r2 = defect("r2", Effect::MayAccept, &[binary("lc-2")]);
    let same = table(IMAGE, 'c');
    let v = verifier();
    let l = link(E, &[], &same);
    let counts = |m: ModuleId, active: Vec<Defect>| {
        let pool = fx.pool.clone();
        let v = v.clone();
        let same = &same;
        async move {
            module_counting(&pool, m, &link(E, &[], same), &active, &v)
                .await
                .is_ok()
        }
    };
    for m in [x.id, y.id, w.id, both.id] {
        assert!(!counts(m, vec![r1.clone(), r2.clone()]).await);
    }
    // r1 is withdrawn: relist asks again of everything it touched, under r2 alone.
    let touched: Vec<ModuleId> = touched_by(&fx.pool, &r1, None, 100)
        .await
        .unwrap()
        .iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(touched, vec![x.id, y.id, both.id]);
    let after: BTreeMap<ModuleId, bool> = {
        let mut m = BTreeMap::new();
        for id in &touched {
            m.insert(*id, counts(*id, vec![r2.clone()]).await);
        }
        m
    };
    assert!(after[&x.id]);
    assert!(after[&y.id]);
    assert!(!after[&both.id], "W is still held by r2");
    match module_counting(&fx.pool, both.id, &l, std::slice::from_ref(&r2), &v).await {
        Err(IntakeError::NotCounted(n)) => {
            assert_eq!(n.findings[0].module_sha256, w.module_sha256);
            assert_eq!(
                n.findings[0].reason,
                Reason::MayAccept {
                    records: vec!["r2".into()]
                }
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!counts(w.id, vec![r2.clone()]).await);
    assert!(counts(both.id, vec![]).await);
}

/// What the kernels read: every entry of the closure with its lines, in import order, each hash
/// checked again. A stored entry that no longer hashes to its key is refused.
#[tokio::test]
async fn loading_a_closure_checks_every_hash() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx
        .record(&fx.module(a, "public", "alice/lib", "Lib.X", "X", &[]).await)
        .await
        .unwrap();
    let mut ym = fx
        .module(a, "private", "alice/pr-1", "Sol", "OMA.solution", &[&x])
        .await;
    ym.entries[0].entries = vec![x.entries[0].clone()];
    let y = fx.record(&ym).await.unwrap();
    let c = closure(
        &fx.pool,
        Scope::Owner(a),
        std::slice::from_ref(&y.module_sha256),
        export(1),
        &Limits::INITIAL,
    )
    .await
    .unwrap();
    let loaded = load(&fx.pool, &c).await.unwrap();
    assert_eq!(
        loaded
            .iter()
            .map(|m| m.lean_module.as_str())
            .collect::<Vec<_>>(),
        ["Lib.X", "Sol"]
    );
    assert_eq!(loaded[1].entries[0].entry, ym.entries[0]);
    assert_eq!(loaded[1].imports, ym.imports);
    assert_eq!(loaded[1].entries[0].entry_sha256, y.entries[0]);

    // An entry may refer only to entries of its closure, never to a statement entry.
    let mut stray = fx
        .module(a, "private", "alice/pr-2", "Sol", "OMA.solution", &[])
        .await;
    stray.entries[0].entries = vec![x.entries[0].clone()];
    assert!(matches!(
        fx.record(&stray).await,
        Err(RecordError::Invalid(_))
    ));

    sqlx::query("update registry_entries set lines = lines || ' ' where entry_sha256 = $1")
        .bind(&x.entries[0])
        .execute(&fx.pool)
        .await
        .unwrap();
    let e = load(&fx.pool, &c).await.unwrap_err();
    assert_eq!(e.code(), "registry_entry_damaged");
    assert!(e.to_string().contains(&x.module_sha256), "{e}");
}

/// Nothing is recorded unless QED_EXPORT_CHECKS names the environment, and only a sealed QED run
/// whose kernels all accepted makes entries.
#[tokio::test]
async fn nothing_is_recorded_while_the_path_is_off() {
    let mut fx = fixture!();
    let a = fx.alice;
    let m = fx
        .module(a, "private", "alice/pr-1", "Sol", "OMA.solution", &[])
        .await;
    fx.gate = ExportChecks::off();
    assert!(matches!(
        fx.record(&m).await,
        Err(RecordError::ExportChecksOff(_))
    ));
    fx.gate = ExportChecks::parse(S).unwrap();
    assert!(matches!(
        fx.record(&m).await,
        Err(RecordError::ExportChecksOff(_))
    ));
    let n: i64 = sqlx::query_scalar("select count(*) from registry_modules")
        .fetch_one(&fx.pool)
        .await
        .unwrap();
    assert_eq!(n, 0);

    fx.gate = ExportChecks::parse(E).unwrap();
    let mut rejected = m.clone();
    rejected.kernels[1].accepted = false;
    assert!(matches!(
        fx.record(&rejected).await,
        Err(RecordError::Invalid(_))
    ));
    let mut fault = m.clone();
    fault.verification_id = fx.verification(a, "private", E).await;
    sqlx::query("update verifications set result = 'fault' where id = $1")
        .bind(fault.verification_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    assert!(matches!(
        fx.record(&fault).await,
        Err(RecordError::Verification(_))
    ));
    fx.record(&m).await.unwrap();
}

/// The worker appends records and never changes or removes one; the site only reads them.
#[tokio::test]
async fn the_worker_appends_and_the_site_reads() {
    let fx = fixture!();
    let worker = super::super::roles::as_role(&fx.pool, "qed_worker_access").await;
    let m = fx
        .module(fx.alice, "public", "alice/lib", "Lib.X", "X", &[])
        .await;
    let mut tx = worker.begin().await.unwrap();
    let x = record_module(&mut tx, &fx.gate, &Limits::INITIAL, &m)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let web = super::super::roles::as_role(&fx.pool, "qed_web_access").await;
    assert!(
        find_module(&web, Scope::Public, &x.module_sha256)
            .await
            .unwrap()
            .is_some()
    );
    for (p, sql) in [
        (&worker, "update registry_entries set lines = 'x'"),
        (&worker, "delete from registry_bindings"),
        (
            &worker,
            "update registry_check_kernels set verdict = 'accepted'",
        ),
        (&worker, "delete from registry_trusted_checks"),
        (
            &web,
            "insert into registry_namespaces (name, owner_id) select 'bob/x', id from identities limit 1",
        ),
        (&web, "delete from registry_modules"),
    ] {
        let e = sqlx::query(sql).execute(p).await.unwrap_err();
        let code = e
            .as_database_error()
            .and_then(|d| d.code())
            .map(|c| c.to_string());
        assert_eq!(code.as_deref(), Some("42501"), "{sql}");
    }
}
