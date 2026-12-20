//! Registry entries against Postgres: scopes, the closure limit, counting and
//! `entry_not_counted`, the cascade under a `may_accept` record, a withdrawal, and the round 1
//! review's findings.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, Ordering};

use super::super::testdb;
use super::*;
use crate::registry_entries::counting::{Effect, LibraryImage, Reason};
use crate::run::{StepKind, StepVerdict};

const E: &str = "v4.33.1-fc-e";
const S: &str = "v4.33.1-fc-s";
const T: &str = "v4.33.1-fc-t";
const IMAGE: &str = "ghcr.io/stubbi/qed-env@sha256:e";
const NEW_IMAGE: &str = "ghcr.io/stubbi/qed-env@sha256:s";
const LC: &str = "qed-leanchecker";
const L4L: &str = "qed-lean4lean";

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
        counted: [E, S, T]
            .iter()
            .map(|e| (e.to_string(), [LC, L4L].map(String::from).into()))
            .collect(),
    }
}

/// A counted kernel's result: its name, the name its binary's hash is made from, and whether it
/// accepted.
type Kernel = (&'static str, String, bool);

fn kernels(lc: &str, l4l: &str) -> Vec<Kernel> {
    vec![(LC, lc.into(), true), (L4L, l4l.into(), true)]
}

fn binary(name: &str) -> String {
    crate::sha256_hex(name.as_bytes())
}

/// A sealed attestation of a run in `env` with `image`, whose counted kernels checked the
/// registry module `module_sha256`.
fn attestation(env: &str, image: &str, module_sha256: &str, kernels: &[Kernel]) -> Attestation {
    let mut a = crate::attestation::tests::sample();
    a.environment.id = env.into();
    a.environment
        .images
        .insert("environment".into(), image.into());
    a.environment.verifier_sha256 = verifier();
    a.run.run_id = format!("r{}", N.fetch_add(1, Ordering::Relaxed));
    let step = a.steps[0].clone();
    a.steps = kernels
        .iter()
        .enumerate()
        .map(|(i, (name, bin, accepted))| {
            let mut s = step.clone();
            s.idx = i as u32;
            s.name = format!("kernel:{name}");
            s.kind = StepKind::Kernel;
            s.counts = true;
            s.verdict = if *accepted {
                StepVerdict::Ok
            } else {
                StepVerdict::Rejected
            };
            for (k, v) in [
                ("registry_module_sha256", module_sha256.to_string()),
                ("binary_sha256", binary(bin)),
                ("kernel_build_sha256", binary(&format!("build-{bin}"))),
                ("parser", format!("{name}@0000000:src/export.rs")),
            ] {
                s.outputs.insert(k.into(), v.into());
            }
            s
        })
        .collect();
    a.claim.result = RunResult::of_steps(&a.steps);
    a.seal().unwrap()
}

/// `a` with an analysis step that rejected, so the run failed though its kernels accepted.
fn failing(mut a: Attestation) -> Attestation {
    let mut s = a.steps[0].clone();
    s.idx = a.steps.len() as u32;
    s.name = "analyze".into();
    s.kind = StepKind::Analyze;
    s.verdict = StepVerdict::Rejected;
    s.outputs.clear();
    a.steps.push(s);
    a.claim.result = RunResult::of_steps(&a.steps);
    a.seal().unwrap()
}

struct Fx {
    pool: PgPool,
    alice: Uuid,
    bob: Uuid,
    gate: ExportChecks,
}

async fn fixture() -> Option<Fx> {
    let pool = testdb::pool().await?;
    for env in [E, S, T] {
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
        gate: ExportChecks::parse(&format!("{E},{S},{T}")).unwrap(),
    })
}

/// A module to record: one theorem `name` of 64 bytes, importing the library module `Lib`, checked
/// in E with E's image by both counted kernels.
#[derive(Clone)]
struct Draft {
    owner: Uuid,
    visibility: &'static str,
    namespace: String,
    lean_module: String,
    imports: Vec<Import>,
    entries: Vec<Entry>,
    kernels: Vec<Kernel>,
}

fn draft(
    owner: Uuid,
    visibility: &'static str,
    namespace: &str,
    lean_module: &str,
    name: &str,
) -> Draft {
    Draft {
        owner,
        visibility,
        namespace: namespace.into(),
        lean_module: lean_module.into(),
        imports: vec![Import::Library("Lib".into())],
        entries: vec![theorem(name, 64)],
        kernels: kernels("lc", "l4l"),
    }
}

impl Draft {
    fn on(mut self, imports: &[&Recorded]) -> Self {
        self.imports.extend(
            imports
                .iter()
                .map(|r| Import::Registry(r.module_sha256.clone())),
        );
        self
    }
    fn sized(mut self, bytes: usize) -> Self {
        let name = self.entries[0].constants[0].name.clone();
        self.entries[0] = theorem(&name, bytes);
        self
    }
    fn binaries(mut self, lc: &str, l4l: &str) -> Self {
        self.kernels = kernels(lc, l4l);
        self
    }
    fn with(mut self, entry: Entry) -> Self {
        self.entries.push(entry);
        self
    }
    fn new_module(&self, verification_id: Uuid) -> NewModule {
        NewModule {
            verification_id,
            lean_module: self.lean_module.clone(),
            imports: self.imports.clone(),
            namespace: self.namespace.clone(),
            entries: self.entries.clone(),
        }
    }
    fn sha(&self) -> String {
        self.new_module(Uuid::nil()).module_sha256(E, IMAGE)
    }
}

impl Fx {
    /// A sealed run of a candidate `owner` asked for with `visibility`.
    async fn run(&self, owner: Uuid, visibility: &str, a: &Attestation) -> Uuid {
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
        let v: Uuid = sqlx::query_scalar(
            "insert into verifications (candidate_id, environment_id, verifier_version,
                 started_at, finished_at, result, attestation, attestation_sha256, visibility,
                 owner_id)
             values ($1, $2, 'test', now(), now(), $3, $4, $5, $6, $7) returning id",
        )
        .bind(candidate)
        .bind(&a.environment.id)
        .bind(a.claim.result.as_str())
        .bind(serde_json::to_value(a).unwrap())
        .bind(&a.attestation_sha256)
        .bind(visibility)
        .bind((visibility == "private").then_some(owner))
        .fetch_one(&self.pool)
        .await
        .unwrap();
        self.log(v, &a.attestation_sha256).await;
        v
    }

    /// The transparency log's entry for the run `v` with the attestation `sha`.
    async fn log(&self, v: Uuid, sha: &str) {
        let n = N.fetch_add(1, Ordering::Relaxed);
        sqlx::query(
            "insert into log_entries (seq, prev, verification_id, attestation_sha256, entry_sha256)
             values ($1, $2, $3, $4, $5)",
        )
        .bind(n as i64)
        .bind(h('0'))
        .bind(v)
        .bind(sha)
        .bind(crate::sha256_hex(format!("log-{n}").as_bytes()))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// The module `d` with a sealed run whose kernels checked it.
    async fn seal(&self, d: &Draft) -> NewModule {
        let a = attestation(E, IMAGE, &d.sha(), &d.kernels);
        d.new_module(self.run(d.owner, d.visibility, &a).await)
    }

    async fn record(&self, m: &NewModule) -> Result<Recorded, RecordError> {
        self.record_with(m, &Limits::INITIAL).await
    }

    async fn record_with(&self, m: &NewModule, limits: &Limits) -> Result<Recorded, RecordError> {
        let mut tx = self.pool.begin().await.unwrap();
        let r = record_module(&mut tx, &self.gate, limits, m).await;
        tx.commit().await.unwrap();
        r
    }

    async fn add(&self, d: Draft) -> Recorded {
        let m = self.seal(&d).await;
        self.record(&m).await.unwrap()
    }

    /// A re-check of `r` in `env` with `image` by `kernels`, run by `owner` with `visibility`.
    async fn recheck(
        &self,
        r: &Recorded,
        (owner, visibility): (Uuid, &str),
        (env, image): (&str, &str),
        kernels: &[Kernel],
    ) -> Result<Uuid, RecordError> {
        let a = attestation(env, image, &r.module_sha256, kernels);
        let v = self.run(owner, visibility, &a).await;
        let mut tx = self.pool.begin().await.unwrap();
        let result = record_check(&mut tx, &self.gate, r.id, v).await;
        tx.commit().await.unwrap();
        result.map(|()| v)
    }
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

/// Every run `d` touches, read in pages of two.
async fn touched(pool: &PgPool, d: &Defect) -> Vec<Touched> {
    let mut all: Vec<Touched> = Vec::new();
    loop {
        let after = all.last().map(|t| t.verification_id);
        let page = touched_by(pool, d, after, 2).await.unwrap();
        assert!(page.len() <= 2);
        let done = page.len() < 2;
        all.extend(page);
        if done {
            return all;
        }
    }
}

async fn count(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(&format!("select count(*) from {table}"))
        .fetch_one(pool)
        .await
        .unwrap()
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
        .add(draft(
            alice,
            "private",
            "alice/drafts",
            "Draft.A",
            "A.secret",
        ))
        .await;
    let q = fx
        .add(draft(alice, "public", "alice/public", "Pub.B", "B.open"))
        .await;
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
        .seal(&draft(alice, "public", "alice/public", "Pub.C", "C.open").on(&[&p]))
        .await;
    assert!(matches!(
        fx.record(&public_on_private).await,
        Err(RecordError::UnknownImport(h)) if h == p.module_sha256
    ));
    // Bob's identical private declaration is his own entry; Alice's scope holds hers once.
    let bobs = fx
        .add(draft(bob, "private", "bob/drafts", "Draft.A", "A.secret"))
        .await;
    assert_eq!(bobs.module_sha256, p.module_sha256);
    assert_eq!(bobs.reused, 0);
    assert_eq!(
        find_module(&fx.pool, theirs, &p.module_sha256)
            .await
            .unwrap()
            .unwrap()
            .namespace,
        "bob/drafts"
    );
    // A namespace belongs to the account whose name it starts with.
    let squat = fx
        .seal(&draft(bob, "private", "alice/x", "Draft.Z", "Z.z"))
        .await;
    assert!(matches!(
        fx.record(&squat).await,
        Err(RecordError::NamespaceNotOwned(_))
    ));
}

/// A namespace binds a Lean module name and a declaration name once, for good, and a display
/// name once: `_private.Sol2.0.foo` prints as `foo`, which the namespace binds already (boundary
/// review, round 1, L5). A private name of another module is refused.
#[tokio::test]
async fn a_namespace_binds_each_name_and_display_name_once() {
    let fx = fixture!();
    let a = fx.alice;
    fx.add(draft(a, "private", "alice/pr-1", "Sol", "OMA.solution"))
        .await;
    let mut same_name = draft(a, "private", "alice/pr-1", "Sol2", "OMA.solution");
    same_name.entries[0].lines.push('y');
    let same_name = fx.seal(&same_name).await;
    assert!(matches!(
        fx.record(&same_name).await,
        Err(RecordError::NameBound(n)) if n == "OMA.solution"
    ));
    let same_module = fx
        .seal(&draft(a, "private", "alice/pr-1", "Sol", "OMA.other"))
        .await;
    assert!(matches!(
        fx.record(&same_module).await,
        Err(RecordError::ModuleNameBound(_))
    ));
    // Another namespace, the unit of work Left to Solve uses per pull request, binds it again.
    let mut next = draft(a, "private", "alice/pr-2", "Sol", "OMA.solution");
    next.entries[0].lines.push('z');
    fx.add(next).await;

    // Display names.
    let shown = fx
        .seal(&draft(
            a,
            "private",
            "alice/pr-1",
            "Sol2",
            "_private.Sol2.0.OMA.solution",
        ))
        .await;
    assert!(matches!(
        fx.record(&shown).await,
        Err(RecordError::NameBound(n)) if n == "_private.Sol2.0.OMA.solution"
    ));
    let foreign = fx
        .seal(&draft(
            a,
            "private",
            "alice/pr-3",
            "Sol",
            "_private.Mathlib.X.0.Nat.Prime",
        ))
        .await;
    assert!(matches!(
        fx.record(&foreign).await,
        Err(RecordError::Invalid(p)) if p.contains("Mathlib.X")
    ));
    let own = fx
        .add(draft(
            a,
            "private",
            "alice/pr-3",
            "Sol",
            "_private.Sol.0.helper",
        ))
        .await;
    let n = resolve_name(
        &fx.pool,
        Scope::Owner(a),
        "alice/pr-3",
        "_private.Sol.0.helper",
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(n.entry_sha256, own.entries[0]);
}

/// Production review, round 1, H1. A run that repeats a declaration its scope holds already
/// lists the stored entry again instead of failing, in another namespace and in the same one;
/// a module may list only entries the scope holds (decision 6's known declarations).
#[tokio::test]
async fn a_run_that_repeats_an_entry_lists_it_again() {
    let fx = fixture!();
    let a = fx.alice;
    let pr1 = fx
        .add(draft(a, "private", "alice/pr-1", "Sol", "aux").with(theorem("sol1", 64)))
        .await;
    let pr2 = fx
        .add(draft(a, "private", "alice/pr-2", "Sol", "aux").with(theorem("sol2", 64)))
        .await;
    assert_eq!(pr2.reused, 1);
    assert_eq!(pr2.entries[0], pr1.entries[0]);
    assert_eq!(count(&fx.pool, "registry_entries").await, 3);
    // In the same namespace too: the name stays bound to the same entry.
    let again = fx
        .add(draft(a, "private", "alice/pr-1", "Sol3", "aux").with(theorem("sol3", 64)))
        .await;
    assert_eq!(again.reused, 1);
    // A module of entries the scope holds only.
    let known = fx
        .add(draft(a, "private", "alice/known", "Known", "aux").with(theorem("sol1", 64)))
        .await;
    assert_eq!(known.reused, 2);
    assert_eq!(count(&fx.pool, "registry_entries").await, 4);
    // Each module loads its own list, the shared entry included.
    let scope = Scope::Owner(a);
    for r in [&pr1, &pr2, &again, &known] {
        let c = closure(
            &fx.pool,
            scope,
            std::slice::from_ref(&r.module_sha256),
            export(1),
            &Limits::INITIAL,
        )
        .await
        .unwrap();
        let loaded = load(&fx.pool, &c).await.unwrap();
        assert_eq!(
            loaded[0]
                .entries
                .iter()
                .map(|e| e.entry_sha256.clone())
                .collect::<Vec<_>>(),
            r.entries
        );
        let same = table(IMAGE, 'c');
        assert_eq!(
            module_counting(&fx.pool, r.id, &link(E, &[], &same), &[], &verifier())
                .await
                .unwrap(),
            vec![]
        );
    }
    // A public run's identical declaration is a public entry of its own.
    let public = fx
        .add(draft(a, "public", "alice/lib", "Lib.Aux", "aux"))
        .await;
    assert_eq!(public.reused, 0);
    assert_eq!(
        find_entry(&fx.pool, Scope::Public, &pr1.entries[0])
            .await
            .unwrap()
            .unwrap()
            .module
            .id,
        public.id
    );
}

/// Production review, round 1, M2. A module refused after some of its rows were written leaves
/// none of them, though the caller commits the transaction it ran in; its hash stays free.
#[tokio::test]
async fn a_refused_module_leaves_nothing() {
    let fx = fixture!();
    let a = fx.alice;
    fx.add(draft(a, "private", "alice/pr-1", "Sol", "OMA.solution"))
        .await;
    let tables = [
        "registry_modules",
        "registry_module_closure",
        "registry_entries",
        "registry_module_entries",
        "registry_constants",
        "registry_library_refs",
        "registry_bindings",
        "registry_checks",
        "registry_check_kernels",
        "registry_trusted_checks",
        "registry_run_imports",
    ];
    let mut before = Vec::new();
    for t in tables {
        before.push(count(&fx.pool, t).await);
    }
    // Refused at its bindings, after its module, entries and constants were written.
    let late = draft(a, "private", "alice/pr-1", "Sol2", "fresh").with(theorem("OMA.solution", 80));
    let m = fx.seal(&late).await;
    let mut tx = fx.pool.begin().await.unwrap();
    let r = record_module(&mut tx, &fx.gate, &Limits::INITIAL, &m).await;
    assert!(matches!(r, Err(RecordError::NameBound(_))), "{r:?}");
    // The caller's transaction is usable and commits.
    sqlx::query("select 1").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    for (t, b) in tables.iter().zip(&before) {
        assert_eq!(count(&fx.pool, t).await, *b, "{t}");
    }
    // The same module in another namespace records.
    let mut elsewhere = m.clone();
    elsewhere.namespace = "alice/pr-2".into();
    fx.record(&elsewhere).await.unwrap();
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
        let d = draft(
            a,
            "private",
            "alice/chain",
            &format!("Chain.M{i}"),
            &format!("T{i}"),
        )
        .on(&imports)
        .sized(each);
        chain.push(fx.add(d).await);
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
        .add(draft(a, "private", "alice/chain", "Chain.Side", "Side").on(&[&chain[98]]))
        .await;
    let both = [last.module_sha256.clone(), side.module_sha256.clone()];
    let union = closure(&fx.pool, scope, &both, export(1), &tight)
        .await
        .unwrap();
    assert_eq!(union.modules().len(), 101);
    let fewer = Limits {
        modules: 100,
        ..tight
    };
    assert!(matches!(
        closure(&fx.pool, scope, &both, export(1), &fewer).await,
        Err(IntakeError::OverLimit(e)) if e.limit == crate::registry_entries::Limit::Modules
    ));
    // The module limit at record time.
    let child = fx
        .seal(&draft(a, "private", "alice/chain", "Chain.Child", "Child").on(&[last]))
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
    let public = (a, "public");
    let x = fx.add(draft(a, "public", "alice/lib", "Lib.X", "X")).await;
    let y = fx
        .add(draft(a, "public", "alice/lib", "Lib.Y", "Y").on(&[&x]))
        .await;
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
    // Boundary review, round 2, BL1: E's image changes under its id, Lib.c unchanged. The made
    // acceptance still stands in, but the trusted checks run again with the new image.
    let moved = table(NEW_IMAGE, 'c');
    assert_eq!(
        counting(&fx.pool, &c, &link(E, &[], &moved), &[], &v)
            .await
            .unwrap()
            .len(),
        2
    );
    // Decision 13: a successor counts it at once; its trusted checks are due there.
    assert_eq!(
        counting(&fx.pool, &c, &link(S, &[E], &same), &[], &v)
            .await
            .unwrap()
            .len(),
        2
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
        fx.recheck(r, public, (S, NEW_IMAGE), &kernels("lc", "l4l"))
            .await
            .unwrap();
    }
    assert!(
        counting(&fx.pool, &c, &link(S, &[E], &changed), &[], &v)
            .await
            .is_ok()
    );

    // A rejection in a re-check takes X back, with Y, whose closure holds it.
    let mut rejecting = kernels("lc", "l4l-new");
    rejecting[1].2 = false;
    let rv = fx
        .recheck(&x, public, (S, IMAGE), &rejecting)
        .await
        .unwrap();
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
    let fresh = fx.add(draft(a, "public", "alice/lib", "Lib.Z", "Z")).await;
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
    record_trusted_check(
        &fx.pool,
        fresh.id,
        &v2,
        E,
        IMAGE,
        Err("a name is declared twice"),
    )
    .await
    .unwrap();
    record_trusted_check(&fx.pool, fresh.id, &v2, E, IMAGE, Ok(()))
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

/// Boundary review, round 1, M1 and M2, from stored records: an acceptance made with another
/// image does not stand in for the made one, and a re-check by one counted kernel is no
/// acceptance.
#[tokio::test]
async fn only_a_full_acceptance_with_the_links_image_or_the_made_one_counts() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx
        .add(draft(a, "public", "alice/lib", "Lib.X", "X").binaries("lc", "l4l-bad"))
        .await;
    let bad = defect("d1", Effect::MayAccept, &[binary("l4l-bad")]);
    let v = verifier();
    // S, where Lib.c changed, re-checks X with both kernels and accepts it.
    fx.recheck(&x, (a, "public"), (S, NEW_IMAGE), &kernels("lc", "l4l"))
        .await
        .unwrap();
    // T goes back to E's image: S's acceptance proves nothing there, and E's is taken back.
    let e_image = table(IMAGE, 'c');
    match module_counting(
        &fx.pool,
        x.id,
        &link(T, &[E, S], &e_image),
        std::slice::from_ref(&bad),
        &v,
    )
    .await
    {
        Err(IntakeError::NotCounted(n)) => assert_eq!(n.findings[0].reason, Reason::NotRechecked),
        other => panic!("{other:?}"),
    }
    // A re-check by one of T's kernels alone is no acceptance either.
    fx.recheck(&x, (a, "public"), (T, IMAGE), &kernels("lc", "l4l")[..1])
        .await
        .unwrap();
    assert!(
        module_counting(
            &fx.pool,
            x.id,
            &link(T, &[E, S], &e_image),
            std::slice::from_ref(&bad),
            &v
        )
        .await
        .is_err()
    );
    // Both of T's kernels: it counts in T.
    fx.recheck(&x, (a, "public"), (T, IMAGE), &kernels("lc-t", "l4l-t"))
        .await
        .unwrap();
    assert!(
        module_counting(&fx.pool, x.id, &link(T, &[E, S], &e_image), &[bad], &v)
            .await
            .is_ok()
    );
}

/// Boundary review, round 1, M3. What a module and a check record comes from the sealed run, and
/// a run is the check of the one module its kernels name, in that module's scope.
#[tokio::test]
async fn a_check_is_read_from_its_sealed_run() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx.add(draft(a, "public", "alice/lib", "Lib.X", "X")).await;
    let y = fx.add(draft(a, "public", "alice/lib", "Lib.Y", "Y")).await;
    // A run whose kernels checked X is no check of Y.
    let run_x = fx
        .run(
            a,
            "public",
            &attestation(S, IMAGE, &x.module_sha256, &kernels("lc", "l4l")),
        )
        .await;
    let mut tx = fx.pool.begin().await.unwrap();
    let r = record_check(&mut tx, &fx.gate, y.id, run_x).await;
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("another module")),
        "{r:?}"
    );
    record_check(&mut tx, &fx.gate, x.id, run_x).await.unwrap();
    // Recording it again is ignored.
    record_check(&mut tx, &fx.gate, x.id, run_x).await.unwrap();
    tx.commit().await.unwrap();
    let checks: i64 =
        sqlx::query_scalar("select count(*) from registry_checks where verification_id = $1")
            .bind(run_x)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(checks, 1);
    // A private copy of X in Alice's scope has X's hash; the public run is no check of it.
    let private_x = fx
        .add(draft(a, "private", "alice/drafts", "Lib.X", "X"))
        .await;
    assert_eq!(private_x.module_sha256, x.module_sha256);
    let mut tx = fx.pool.begin().await.unwrap();
    let r = record_check(&mut tx, &fx.gate, private_x.id, run_x).await;
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("scope")),
        "{r:?}"
    );
    tx.rollback().await.unwrap();
    // A stored attestation that no longer hashes to its seal gives nothing.
    let run = fx
        .run(
            a,
            "public",
            &attestation(S, IMAGE, &x.module_sha256, &kernels("lc", "l4l")),
        )
        .await;
    sqlx::query(
        "update verifications set attestation = jsonb_set(attestation, '{environment,images,environment}', '\"other@sha256:x\"')
         where id = $1",
    )
    .bind(run)
    .execute(&fx.pool)
    .await
    .unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    let r = record_check(&mut tx, &fx.gate, x.id, run).await;
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("seal")),
        "{r:?}"
    );
    tx.rollback().await.unwrap();
    // Boundary review, round 2, BL3: a run that failed, though every counted kernel accepted X,
    // is no acceptance of X.
    let failed = fx
        .run(
            a,
            "public",
            &failing(attestation(
                S,
                NEW_IMAGE,
                &x.module_sha256,
                &kernels("lc", "l4l"),
            )),
        )
        .await;
    let mut tx = fx.pool.begin().await.unwrap();
    let r = record_check(&mut tx, &fx.gate, x.id, failed).await;
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("did not pass")),
        "{r:?}"
    );
    tx.rollback().await.unwrap();
    // Boundary review, round 2, BL4: a row whose attestation and hash were replaced together
    // agrees with itself, but not with the log.
    let logged = fx
        .run(
            a,
            "public",
            &attestation(S, IMAGE, &x.module_sha256, &kernels("lc", "l4l")),
        )
        .await;
    let swapped = attestation(S, NEW_IMAGE, &x.module_sha256, &kernels("lc", "l4l"));
    sqlx::query("update verifications set attestation = $2, attestation_sha256 = $3 where id = $1")
        .bind(logged)
        .bind(serde_json::to_value(&swapped).unwrap())
        .bind(&swapped.attestation_sha256)
        .execute(&fx.pool)
        .await
        .unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    let r = record_check(&mut tx, &fx.gate, x.id, logged).await;
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("logged")),
        "{r:?}"
    );
    tx.rollback().await.unwrap();
    // A module whose run's kernels named another module is refused.
    let d = draft(a, "public", "alice/lib", "Lib.W", "W");
    let wrong = fx
        .run(
            a,
            "public",
            &attestation(E, IMAGE, &y.module_sha256, &d.kernels),
        )
        .await;
    let r = fx.record(&d.new_module(wrong)).await;
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("another module")),
        "{r:?}"
    );
}

/// Decision 13: a `may_accept` record against a binary that accepted X takes back X and
/// everything whose closure held it, at once; a module beside it keeps counting. A re-check by
/// unaffected kernels in a successor counts there. Every run it touches is read in one pass,
/// runs that made no module but imported one included (production review, round 1, M3, M4).
#[tokio::test]
async fn a_may_accept_record_takes_back_everything_whose_closure_held_it() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx
        .add(draft(a, "public", "alice/lib", "Lib.X", "X").binaries("lc", "l4l-bad"))
        .await;
    let y = fx
        .add(draft(a, "public", "alice/lib", "Lib.Y", "Y").on(&[&x]))
        .await;
    let z = fx
        .add(draft(a, "private", "alice/pr-1", "Sol", "OMA.solution").on(&[&y]))
        .await;
    let w = fx.add(draft(a, "public", "alice/lib", "Lib.W", "W")).await;
    // A run that imported Y and made no module, and one that imported W only.
    let pair_run = fx
        .run(
            a,
            "private",
            &attestation(E, IMAGE, &h('a'), &kernels("lc", "l4l")),
        )
        .await;
    let beside_run = fx
        .run(
            a,
            "private",
            &attestation(E, IMAGE, &h('b'), &kernels("lc", "l4l")),
        )
        .await;
    let mut tx = fx.pool.begin().await.unwrap();
    record_sealed_imports(
        &mut tx,
        pair_run,
        a,
        E,
        &[crate::export_check::Import {
            module: "Lib.Y".into(),
            hash: y.module_sha256.clone(),
        }],
    )
    .await
    .unwrap();
    record_run_imports(&mut tx, beside_run, &[w.id])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let r = defect("qed-defect-1", Effect::MayAccept, &[binary("l4l-bad")]);
    let same = table(IMAGE, 'c');
    let v = verifier();
    let l = link(E, &[], &same);

    let runs: BTreeMap<Uuid, Option<ModuleId>> = touched(&fx.pool, &r)
        .await
        .into_iter()
        .map(|t| (t.verification_id, t.module))
        .collect();
    let made: Vec<(Uuid, i64)> =
        sqlx::query_as("select verification_id, id from registry_modules where id = any($1)")
            .bind([x.id, y.id, z.id].map(|m| m.0).to_vec())
            .fetch_all(&fx.pool)
            .await
            .unwrap();
    let mut expected: BTreeMap<Uuid, Option<ModuleId>> = made
        .into_iter()
        .map(|(v, id)| (v, Some(ModuleId(id))))
        .collect();
    expected.insert(pair_run, None);
    assert_eq!(runs, expected);
    // In order of verification id, each once.
    let order: Vec<Uuid> = touched(&fx.pool, &r)
        .await
        .iter()
        .map(|t| t.verification_id)
        .collect();
    assert!(order.windows(2).all(|p| p[0] < p[1]));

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
    // The run that made no module: relist, and its listing, ask run_counting.
    assert_eq!(
        run_counting(&fx.pool, pair_run, &l, std::slice::from_ref(&r), &v)
            .await
            .unwrap_err()
            .code(),
        "entry_not_counted"
    );
    assert!(run_counting(&fx.pool, pair_run, &l, &[], &v).await.is_ok());
    assert!(
        run_counting(&fx.pool, beside_run, &l, std::slice::from_ref(&r), &v)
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
    fx.recheck(&x, (a, "public"), (S, IMAGE), &kernels("lc", "l4l-fixed"))
        .await
        .unwrap();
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
    // A run's imports stay in its scope: Bob's run cannot name Alice's private module.
    let bobs = fx
        .run(
            fx.bob,
            "private",
            &attestation(E, IMAGE, &h('c'), &kernels("lc", "l4l")),
        )
        .await;
    let mut tx = fx.pool.begin().await.unwrap();
    assert!(matches!(
        record_run_imports(&mut tx, bobs, &[z.id]).await,
        Err(RecordError::UnknownImport(_))
    ));
}

/// A record that withdraws a defect gives back what it took, except what another active record
/// still holds (ADR 0052, decision 5).
#[tokio::test]
async fn a_withdrawal_gives_back_only_what_no_other_record_holds() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx
        .add(draft(a, "public", "alice/lib", "Lib.X", "X").binaries("lc", "l4l-1"))
        .await;
    let w = fx
        .add(draft(a, "public", "alice/lib", "Lib.W", "W").binaries("lc-2", "l4l-2"))
        .await;
    let y = fx
        .add(draft(a, "public", "alice/lib", "Lib.Y", "Y").on(&[&x]))
        .await;
    let both = fx
        .add(draft(a, "public", "alice/lib", "Lib.XW", "XW").on(&[&x, &w]))
        .await;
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
    let touched_modules: Vec<ModuleId> = touched(&fx.pool, &r1)
        .await
        .iter()
        .filter_map(|t| t.module)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(touched_modules, vec![x.id, y.id, both.id]);
    let mut after = BTreeMap::new();
    for id in &touched_modules {
        after.insert(*id, counts(*id, vec![r2.clone()]).await);
    }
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
/// checked again. A stored entry whose lines or any field beside its key changed is refused
/// (boundary review, round 1, L4), and so is a module whose image changed.
#[tokio::test]
async fn loading_a_closure_checks_every_hash() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx.add(draft(a, "public", "alice/lib", "Lib.X", "X")).await;
    let mut yd = draft(a, "private", "alice/pr-1", "Sol", "OMA.solution").on(&[&x]);
    yd.entries[0].entries = vec![x.entries[0].clone()];
    let y = fx.add(yd.clone()).await;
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
    assert_eq!(loaded[1].entries[0].entry, yd.entries[0]);
    assert_eq!(loaded[1].imports, yd.imports);
    assert_eq!(loaded[1].image_digest, IMAGE);
    assert_eq!(loaded[1].entries[0].entry_sha256, y.entries[0]);

    // An entry may refer only to entries of its closure, never to a statement entry.
    let mut stray = draft(a, "private", "alice/pr-2", "Sol", "OMA.solution");
    stray.entries[0].entries = vec![x.entries[0].clone()];
    let stray = fx.seal(&stray).await;
    assert!(matches!(
        fx.record(&stray).await,
        Err(RecordError::Invalid(_))
    ));

    for tamper in [
        "update registry_entries set lines = lines || ' ' where entry_sha256 = $1",
        "update registry_entries set statement = true, axioms = '{propext,sorryAx}' where entry_sha256 = $1",
        "update registry_entries set axioms = '{}' where entry_sha256 = $1",
        "update registry_entries set copy = true where entry_sha256 = $1",
        "update registry_constants set type_sha256 = repeat('8', 64)
          where entry_id = (select id from registry_entries where entry_sha256 = $1)",
        "update registry_modules set image_digest = 'other@sha256:x'
          where id = (select me.module_id from registry_module_entries me
                      join registry_entries e on e.id = me.entry_id where e.entry_sha256 = $1)",
    ] {
        sqlx::query(tamper)
            .bind(&x.entries[0])
            .execute(&fx.pool)
            .await
            .unwrap();
        let c = closure(
            &fx.pool,
            Scope::Owner(a),
            std::slice::from_ref(&y.module_sha256),
            export(1),
            &Limits::INITIAL,
        )
        .await
        .unwrap();
        let e = load(&fx.pool, &c).await.unwrap_err();
        assert_eq!(e.code(), "registry_entry_damaged", "{tamper}");
        assert!(e.to_string().contains(&x.module_sha256), "{e}");
        // Put it back for the next change.
        sqlx::query(
            "update registry_entries set lines = rtrim(lines, ' '), statement = false,
                 axioms = '{propext}', copy = false
             where entry_sha256 = $1",
        )
        .bind(&x.entries[0])
        .execute(&fx.pool)
        .await
        .unwrap();
        sqlx::query(
            "update registry_constants set type_sha256 = repeat('1', 64)
             where entry_id = (select id from registry_entries where entry_sha256 = $1)",
        )
        .bind(&x.entries[0])
        .execute(&fx.pool)
        .await
        .unwrap();
        sqlx::query("update registry_modules set image_digest = $1")
            .bind(IMAGE)
            .execute(&fx.pool)
            .await
            .unwrap();
        // Read again: the closure carries each module's image as it was read.
        let c = closure(
            &fx.pool,
            Scope::Owner(a),
            std::slice::from_ref(&y.module_sha256),
            export(1),
            &Limits::INITIAL,
        )
        .await
        .unwrap();
        load(&fx.pool, &c).await.unwrap();
    }
}

/// Nothing is recorded unless QED_EXPORT_CHECKS names the environment, and only a sealed QED run
/// that passed, whose counted kernels all accepted, makes entries.
#[tokio::test]
async fn nothing_is_recorded_while_the_path_is_off() {
    let mut fx = fixture!();
    let a = fx.alice;
    let d = draft(a, "private", "alice/pr-1", "Sol", "OMA.solution");
    let m = fx.seal(&d).await;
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
    assert_eq!(count(&fx.pool, "registry_modules").await, 0);
    assert_eq!(count(&fx.pool, "registry_namespaces").await, 0);

    fx.gate = ExportChecks::parse(E).unwrap();
    let mut rejected = d.clone();
    rejected.kernels[1].2 = false;
    let rejected = fx.seal(&rejected).await;
    assert!(matches!(
        fx.record(&rejected).await,
        Err(RecordError::Verification(_))
    ));
    let fault = fx.seal(&d).await;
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

/// Production review, round 1, L5, with round 2's BL5: a namespace binds a name once, so a name
/// lookup reads that one binding on `registry_bindings_key`, never a scan, and answers another
/// account as it answers a missing name.
#[tokio::test]
async fn name_lookups_read_one_binding_on_its_key() {
    let fx = fixture!();
    fx.add(draft(
        fx.alice,
        "private",
        "alice/pr-1",
        "Sol",
        "OMA.solution",
    ))
    .await;
    for (sql, kind, name) in [
        (resolve_module_sql(), "module", "Sol"),
        (resolve_name_sql(), "constant", "OMA.solution"),
    ] {
        let mut tx = fx.pool.begin().await.unwrap();
        sqlx::query("set local enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let plan: Vec<String> = sqlx::query_scalar(&format!("explain (costs off) {sql}"))
            .bind("alice/pr-1")
            .bind(kind)
            .bind(name)
            .bind(Some(fx.bob))
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains("registry_bindings_key"), "{plan}");
        assert!(
            plan.lines()
                .any(|l| l.contains("Index Cond") && l.contains("name =")),
            "{plan}"
        );
        assert!(!plan.contains("Seq Scan"), "{plan}");
    }
    let bob = Scope::Owner(fx.bob);
    assert_eq!(
        resolve_module(&fx.pool, bob, "alice/pr-1", "Sol")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        resolve_name(&fx.pool, bob, "alice/pr-1", "OMA.solution")
            .await
            .unwrap(),
        None
    );
    assert!(
        resolve_name(
            &fx.pool,
            Scope::Owner(fx.alice),
            "alice/pr-1",
            "OMA.solution"
        )
        .await
        .unwrap()
        .is_some()
    );
}

/// The worker appends records and never changes or removes one; the site only reads them.
#[tokio::test]
async fn the_worker_appends_and_the_site_reads() {
    let fx = fixture!();
    let worker = super::super::roles::as_role(&fx.pool, "qed_worker_access").await;
    let m = fx
        .seal(&draft(fx.alice, "public", "alice/lib", "Lib.X", "X"))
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
        (&worker, "delete from registry_module_entries"),
        (&worker, "delete from registry_run_imports"),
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

/// Production review, round 2, M1. The same module sent again into another namespace, or into
/// the same one by another run, is recorded against the module the scope holds: the run gets its
/// check, imports and names, and relist reaches it. A worker that retries after its commit gets
/// what the run recorded, and adds nothing.
#[tokio::test]
async fn the_same_module_records_again_in_another_namespace_and_on_retry() {
    let fx = fixture!();
    let a = fx.alice;
    let first = fx
        .seal(&draft(a, "private", "alice/pr-1", "Sol", "OMA.solution"))
        .await;
    let p = fx.record(&first).await.unwrap();
    let second = fx
        .seal(&draft(a, "private", "alice/pr-2", "Sol", "OMA.solution"))
        .await;
    let q = fx.record(&second).await.unwrap();
    assert_eq!(
        (q.id, &q.module_sha256, &q.entries),
        (p.id, &p.module_sha256, &p.entries)
    );
    assert_eq!(q.reused, 1);
    let mine = Scope::Owner(a);
    assert_eq!(
        resolve_module(&fx.pool, mine, "alice/pr-2", "Sol")
            .await
            .unwrap()
            .unwrap()
            .id,
        p.id
    );
    assert_eq!(
        resolve_name(&fx.pool, mine, "alice/pr-2", "OMA.solution")
            .await
            .unwrap()
            .unwrap()
            .entry_sha256,
        p.entries[0]
    );
    let third = fx
        .seal(&draft(a, "private", "alice/pr-1", "Sol", "OMA.solution"))
        .await;
    assert_eq!(fx.record(&third).await.unwrap().id, p.id);

    let tables = [
        "registry_modules",
        "registry_entries",
        "registry_checks",
        "registry_bindings",
        "registry_run_imports",
    ];
    let mut before = Vec::new();
    for t in tables {
        before.push(count(&fx.pool, t).await);
    }
    for m in [&first, &second, &third] {
        let r = fx.record(m).await.unwrap();
        assert_eq!((r.id, &r.entries), (p.id, &p.entries));
    }
    for (t, b) in tables.iter().zip(&before) {
        assert_eq!(count(&fx.pool, t).await, *b, "{t}");
    }

    let d = defect("d", Effect::MayAccept, &[binary("lc")]);
    let mut expected: Vec<Touched> = [&first, &second, &third]
        .iter()
        .map(|m| Touched {
            verification_id: m.verification_id,
            module: Some(p.id),
        })
        .collect();
    expected.sort_by_key(|t| t.verification_id);
    assert_eq!(touched(&fx.pool, &d).await, expected);
    let same = table(IMAGE, 'c');
    let l = link(E, &[], &same);
    for m in [&first, &second, &third] {
        let refused = run_counting(
            &fx.pool,
            m.verification_id,
            &l,
            std::slice::from_ref(&d),
            &verifier(),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.code(), "entry_not_counted");
        assert!(
            run_counting(&fx.pool, m.verification_id, &l, &[], &verifier())
                .await
                .is_ok()
        );
    }
}

/// Boundary review, round 2, BL5. A namespace binds a name once, whatever the scope: its owner's
/// public and private entries never print alike in it, and a public binding never changes what a
/// private one resolves to.
#[tokio::test]
async fn a_public_and_a_private_binding_of_one_name_collide() {
    let fx = fixture!();
    let a = fx.alice;
    let public = fx
        .add(draft(a, "public", "alice/lib", "Lib.Foo", "foo"))
        .await;
    // The same declaration, private, is another scope's entry, so the name would bind another.
    let private = fx
        .seal(&draft(a, "private", "alice/lib", "Drafts.Foo", "foo"))
        .await;
    assert!(matches!(
        fx.record(&private).await,
        Err(RecordError::NameBound(n)) if n == "foo"
    ));
    let shown = fx
        .seal(&draft(
            a,
            "private",
            "alice/lib",
            "Drafts.Bar",
            "_private.Drafts.Bar.0.foo",
        ))
        .await;
    assert!(matches!(
        fx.record(&shown).await,
        Err(RecordError::NameBound(_))
    ));
    let module = fx
        .seal(&draft(a, "private", "alice/lib", "Lib.Foo", "bar"))
        .await;
    assert!(matches!(
        fx.record(&module).await,
        Err(RecordError::ModuleNameBound(_))
    ));
    // A private name first, then a public one.
    fx.add(draft(a, "private", "alice/mixed", "Drafts.Baz", "baz"))
        .await;
    let later = fx
        .seal(&draft(a, "public", "alice/mixed", "Lib.Baz", "baz"))
        .await;
    assert!(matches!(
        fx.record(&later).await,
        Err(RecordError::NameBound(n)) if n == "baz"
    ));
    // Each name resolves to what it was first bound to, for the scopes that may see it.
    let mine = Scope::Owner(a);
    assert_eq!(
        resolve_name(&fx.pool, mine, "alice/lib", "foo")
            .await
            .unwrap()
            .unwrap()
            .entry_sha256,
        public.entries[0]
    );
    assert!(
        resolve_name(&fx.pool, Scope::Public, "alice/mixed", "baz")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        resolve_name(&fx.pool, mine, "alice/mixed", "baz")
            .await
            .unwrap()
            .is_some()
    );
}

/// Production review, round 2, L1 and L4. Two records of one module at once, and two modules
/// that share 4,000 entries in opposite orders at once, each in its own transaction: both
/// succeed. Entries are inserted in key order, so the two never wait on each other in a cycle.
#[tokio::test]
async fn records_at_once_of_one_module_or_shared_entries_both_succeed() {
    let fx = fixture!();
    let a = fx.alice;
    let one = fx
        .seal(&draft(a, "private", "alice/a", "Sol", "OMA.solution"))
        .await;
    let two = fx
        .seal(&draft(a, "private", "alice/b", "Sol", "OMA.solution"))
        .await;
    let (r1, r2) = tokio::join!(fx.record(&one), fx.record(&two));
    let (r1, r2) = (r1.unwrap(), r2.unwrap());
    assert_eq!(r1.id, r2.id);
    assert_eq!(count(&fx.pool, "registry_modules").await, 1);
    assert_eq!(count(&fx.pool, "registry_checks").await, 2);

    let many: Vec<Entry> = (0..4000).map(|i| theorem(&format!("E{i}"), 64)).collect();
    let mut forward = draft(a, "private", "alice/fwd", "Fwd", "E0");
    forward.entries = many.clone();
    let mut backward = draft(a, "private", "alice/rev", "Rev", "E0");
    backward.entries = many.into_iter().rev().collect();
    let (f, b) = (fx.seal(&forward).await, fx.seal(&backward).await);
    let (rf, rb) = tokio::join!(fx.record(&f), fx.record(&b));
    let (rf, rb) = (rf.unwrap(), rb.unwrap());
    assert_eq!(rf.reused + rb.reused, 4000);
    assert_eq!(count(&fx.pool, "registry_entries").await, 4001);
}

/// Production review, round 2, L3. A module of the limit's 20,000 entries, each referring to the
/// one before it, is resolved with one lookup per reference, not a scan of the earlier entries,
/// which takes seconds.
#[test]
fn references_to_earlier_entries_resolve_in_one_pass() {
    let n: usize = 20_000;
    let keys: Vec<String> = (0..n).map(|i| format!("{i:064x}")).collect();
    let entries: Vec<Entry> = (0..n)
        .map(|i| {
            let mut e = theorem(&format!("T{i}"), 64);
            e.entries = keys[i.saturating_sub(1)..i].to_vec();
            e
        })
        .collect();
    let none = HashSet::new();
    let start = std::time::Instant::now();
    assert!(unresolved_reference(&entries, &keys, &none).is_none());
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_millis(300), "{took:?}");

    let named = |found: Option<(&Entry, &str)>| {
        found.map(|(e, r)| (e.constants[0].name.clone(), r.to_string()))
    };
    // A later entry, or an earlier statement entry, is no dependency; one in the closure is.
    let mut later = entries[..3].to_vec();
    later[0].entries = vec![keys[2].clone()];
    assert_eq!(
        named(unresolved_reference(&later, &keys[..3], &none)),
        Some(("T0".to_string(), keys[2].clone()))
    );
    let closure: HashSet<String> = [keys[2].clone()].into();
    assert!(unresolved_reference(&later, &keys[..3], &closure).is_none());
    let mut statement = entries[..3].to_vec();
    statement[1].statement = true;
    assert_eq!(
        named(unresolved_reference(&statement, &keys[..3], &none)),
        Some(("T2".to_string(), keys[1].clone()))
    );
}

/// Round 3, the first Low. A run recorded as a re-check makes no module: when its re-check was
/// committed before, and when it commits while `record_module` waits on its row. Nothing of
/// either attempt stays.
#[tokio::test]
async fn a_run_recorded_as_a_recheck_makes_no_module() {
    let fx = fixture!();
    let a = fx.alice;
    let x = fx.add(draft(a, "public", "alice/lib", "Lib.X", "X")).await;
    let d = draft(a, "public", "alice/again", "Lib.X", "X");
    let checked = || attestation(E, IMAGE, &x.module_sha256, &d.kernels);

    let settled = fx.run(a, "public", &checked()).await;
    let mut tx = fx.pool.begin().await.unwrap();
    record_check(&mut tx, &fx.gate, x.id, settled)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let r = fx.record(&d.new_module(settled)).await;
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("re-check")),
        "{r:?}"
    );

    // record_module reads no check of the run, then waits on the re-check's uncommitted row.
    let racing = fx.run(a, "public", &checked()).await;
    let mut check_tx = fx.pool.begin().await.unwrap();
    record_check(&mut check_tx, &fx.gate, x.id, racing)
        .await
        .unwrap();
    let pool = fx.pool.clone();
    let commit_once_waiting = async move {
        for _ in 0..500 {
            let waiting: i64 = sqlx::query_scalar(
                "select count(*) from pg_stat_activity
                 where wait_event_type = 'Lock' and query like 'insert into registry_checks%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        check_tx.commit().await.unwrap();
    };
    let m = d.new_module(racing);
    let (r, ()) = tokio::join!(fx.record(&m), commit_once_waiting);
    assert!(
        matches!(r, Err(RecordError::Verification(ref w)) if w.contains("re-check")),
        "{r:?}"
    );
    let bound: i64 = sqlx::query_scalar(
        "select count(*) from registry_bindings b
         join registry_namespaces n on n.id = b.namespace_id where n.name = 'alice/again'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(bound, 0);
}

/// Round 3, the second Low. Two records into one namespace at once whose names print alike in
/// crossing orders (`_private.A.0.n0` and `n0`, `n1` and `_private.B.0.n1`, and so on): bindings
/// go in display-name order, so one records and the other is refused with `NameBound`, never a
/// deadlock.
#[tokio::test]
async fn two_records_into_one_namespace_never_deadlock_on_bindings() {
    let fx = fixture!();
    let a = fx.alice;
    // The namespace exists, so neither record waits on making it.
    fx.add(draft(a, "private", "alice/ns", "Seed", "seed"))
        .await;
    let named = |module: &str, private_when_even: bool| {
        let mut d = draft(a, "private", "alice/ns", module, "unused");
        d.entries = (0..2000)
            .map(|i| {
                let name = if (i % 2 == 0) == private_when_even {
                    format!("_private.{module}.0.n{i}")
                } else {
                    format!("n{i}")
                };
                theorem(&name, 64)
            })
            .collect();
        d
    };
    let (one, two) = (
        fx.seal(&named("A", true)).await,
        fx.seal(&named("B", false)).await,
    );
    let (r1, r2) = tokio::join!(fx.record(&one), fx.record(&two));
    let outcomes = [&r1, &r2].map(|r| match r {
        Ok(_) => "recorded".to_string(),
        Err(RecordError::NameBound(_)) => "name bound".to_string(),
        Err(e) => format!("{e:?}"),
    });
    let mut sorted = outcomes.clone();
    sorted.sort();
    assert_eq!(sorted, ["name bound", "recorded"], "{outcomes:?}");
}

/// Round 3, the third Low. A declaration name or library constant name longer than an index
/// entry holds is refused by name, not by the database's index error.
#[tokio::test]
async fn a_name_too_long_to_index_is_refused_by_name() {
    let fx = fixture!();
    let a = fx.alice;
    let name = |bytes: usize| format!("N.{}", "x".repeat(bytes - 2));
    let longest = fx
        .seal(&draft(
            a,
            "private",
            "alice/long",
            "Long",
            &name(MAX_INDEXED_NAME_BYTES),
        ))
        .await;
    fx.record(&longest).await.unwrap();
    for bytes in [MAX_INDEXED_NAME_BYTES + 1, 3000] {
        let d = fx
            .seal(&draft(a, "private", "alice/long", "Longer", &name(bytes)))
            .await;
        let r = fx.record(&d).await;
        assert!(
            matches!(r, Err(RecordError::Invalid(ref w)) if w.contains("1024 bytes")),
            "{bytes}: {r:?}"
        );
    }
    let mut library = draft(a, "private", "alice/long", "Lib", "short");
    library.entries[0].library[0].name = name(3000);
    let library = fx.seal(&library).await;
    let r = fx.record(&library).await;
    assert!(
        matches!(r, Err(RecordError::Invalid(ref w)) if w.contains("1024 bytes")),
        "{r:?}"
    );
}

#[tokio::test]
async fn current_imports_require_scope_counting_and_this_verifiers_trusted_check() {
    let fx = fixture!();
    let a = fx
        .add(draft(
            fx.alice,
            "private",
            "alice/drafts",
            "Draft.A",
            "A.secret",
        ))
        .await;
    let b = fx
        .add(draft(fx.alice, "private", "alice/drafts", "Draft.B", "B.secret").on(&[&a]))
        .await;
    let roots = [crate::export_check::Import {
        module: "Draft.B".into(),
        hash: b.module_sha256.clone(),
    }];
    let same = table(IMAGE, 'c');
    let l = link(E, &[], &same);
    let v = verifier();
    let fetch = |owner| current_imports(&fx.pool, owner, &roots, export(1), &l, &[], &v);
    fn send<T: Send>(t: T) -> T {
        t
    }
    let CurrentImports::Ready(modules) = send(fetch(fx.alice)).await.unwrap() else {
        panic!("missing current checks")
    };
    assert_eq!(modules.len(), 2);
    assert!(matches!(
        fetch(fx.bob).await,
        Err(IntakeError::UnknownModule(_))
    ));
    let mut alias = roots.clone();
    alias[0].module = "Other".into();
    assert!(matches!(
        current_imports(&fx.pool, fx.alice, &alias, export(1), &l, &[], &v).await,
        Err(IntakeError::UnknownModule(_))
    ));
    assert!(
        matches!(current_imports(&fx.pool,fx.alice,&roots,export(1),&l,&[],&h('3')).await.unwrap(),CurrentImports::Recheck(due) if due.len()==2)
    );
    let defect = Defect {
        id: "blocked".into(),
        effect: Effect::MayAccept,
        affects: [E.to_owned()].into(),
    };
    assert!(matches!(
        current_imports(&fx.pool, fx.alice, &roots, export(1), &l, &[defect], &v).await,
        Err(IntakeError::NotCounted(_))
    ));
}
