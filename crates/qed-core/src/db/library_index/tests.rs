//! The library index tables against Postgres (skipped without `DATABASE_URL`).

use super::*;
use crate::db::testdb;
use crate::library_index::{LeftOut, Path};
use crate::search::keys;

const ENV: &str = "v4.33.1-fc-9097e2f9";
const GITHASH: &str = "819816b2e0a3bf405af45ae5c7af2491d8f5bee6";

fn digest(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn path(k: &[&str]) -> Path {
    let keys = keys::parse_path(k).unwrap();
    Path {
        head: keys::head(&keys).map(str::to_string),
        constants: keys::constants(&keys)
            .into_iter()
            .map(str::to_string)
            .collect(),
        keys,
    }
}

fn decl(name: &str, cites: &[&str]) -> Declaration {
    Declaration {
        name: name.into(),
        kind: "theorem".into(),
        type_text: Some("∀ (n : Nat), n = n".into()),
        signature: Some(format!("{name} (n : Nat) : n = n")),
        conclusion: Some(path(&["c2:Eq", "*", "*"])),
        relation: Some("eq".into()),
        lhs: Some(path(&["*"])),
        rhs: Some(path(&["*"])),
        constants: vec!["Eq".into(), "Nat".into()],
        explicit_binders: Some(1),
        explicit_hypotheses: Some(0),
        axioms: vec![],
        nonstandard_axioms: false,
        instance_class: None,
        instance_priority: None,
        simp: false,
        deprecated: false,
        deprecated_by: None,
        cites: cites.iter().map(|c| c.to_string()).collect(),
        truncated: false,
        errors: vec![],
    }
}

fn module(name: &str, imports: &[&str], decls: Vec<Declaration>) -> Module {
    Module {
        name: name.into(),
        imports: imports.iter().map(|m| m.to_string()).collect(),
        constants: decls.len() as u64 + 1,
        tokens: vec![],
        declarations: decls,
        syntax: vec![],
        left_out: LeftOut {
            auxiliary: 1,
            ..Default::default()
        },
        dropped: LeftOut::default(),
        truncated: 0,
        errors: 0,
        bytes: 0,
        longest_line: 0,
    }
}

fn plan() -> Vec<(Vec<String>, u64)> {
    vec![
        (vec!["A".to_string()], 10),
        (vec!["B".to_string(), "C".to_string()], 20),
    ]
}

async fn begin_at(pool: &PgPool, image_sha256: &str, parts: &[(Vec<String>, u64)]) -> bool {
    try_begin(pool, image_sha256, parts).await.unwrap()
}

async fn try_begin(
    pool: &PgPool,
    image_sha256: &str,
    parts: &[(Vec<String>, u64)],
) -> anyhow::Result<bool> {
    let image = format!("ghcr.io/stubbi/qed-env@sha256:{image_sha256}");
    begin(
        pool,
        &Begin {
            image_sha256,
            environment_id: ENV,
            image: &image,
            basis: crate::library_index::basis(ENV, image_sha256),
            format: crate::library_index::FORMAT,
            lean_githash: GITHASH,
            parts,
        },
    )
    .await
}

/// Claim and load every part of the environment's building index, the modules given by name.
async fn load_all(pool: &PgPool, rows: &[Module]) {
    while let Some(c) = claim(pool, ENV, "w", Uuid::new_v4(), 60).await.unwrap() {
        let mods: Vec<Module> = c
            .modules
            .iter()
            .map(|m| rows.iter().find(|r| &r.name == m).unwrap().clone())
            .collect();
        assert!(
            load(pool, &c, "w", &mods, Measured::default())
                .await
                .unwrap()
        );
    }
}

fn rows() -> Vec<Module> {
    vec![
        module(
            "A",
            &["Init"],
            vec![decl("A.x", &[]), decl("A.y", &["A.x"])],
        ),
        module("B", &["Init", "A"], vec![decl("B.z", &["A.x", "A.y"])]),
        module("C", &["Init", "B"], vec![decl("C.w", &["A.x"])]),
    ]
}

#[tokio::test]
async fn every_row_carries_its_basis_and_digest_and_the_index_is_ready_once_loaded() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let given = crate::library_index::GIVEN[0].image_sha256;
    assert!(begin_at(&pool, given, &plan()).await);
    assert!(!begin_at(&pool, given, &plan()).await, "begun once");
    assert_eq!(ready(&pool, given).await.unwrap(), None);
    load_all(&pool, &rows()).await;
    let index = ready(&pool, given).await.unwrap().unwrap();
    assert_eq!((index.parts, index.loaded, index.faults), (2, 2, 0));
    assert_eq!(index.basis, "given");
    for table in ["library_index_modules", "library_index_decls"] {
        let (n, good): (i64, i64) = sqlx::query_as(&format!(
            "select count(*), count(*) filter (where image_sha256 = $1 and basis = 'given')
             from {table}"
        ))
        .bind(given)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(n > 0 && n == good, "{table}: {good} of {n}");
    }
    // The module graph is the imports each module records.
    let imports: Vec<String> = sqlx::query_scalar(
        "select imports from library_index_modules where image_sha256 = $1 and module = 'C'",
    )
    .bind(given)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(imports, ["Init", "B"]);
    let keys: Vec<String> = sqlx::query_scalar(
        "select keys from library_index_decls where image_sha256 = $1 and name = 'B.z'",
    )
    .bind(given)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(keys, ["c2:Eq", "*", "*"]);
    // An image QED does not take as given is `replayed`.
    assert_eq!(crate::library_index::basis(ENV, &digest('e')), "replayed");
}

#[tokio::test]
async fn a_library_proofs_cited_names_give_its_use_counts_once() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let image = digest('a');
    begin_at(&pool, &image, &plan()).await;
    // A first run of part 0 loses its lease; its load writes nothing.
    let lost = claim(&pool, ENV, "old", Uuid::new_v4(), 60)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("update library_index_parts set lease_expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!heartbeat(&pool, &lost, "old", 60).await.unwrap());
    assert!(!put_back(&pool, &lost, "old").await.unwrap());
    assert!(!fail(&pool, &lost, "old", "late").await.unwrap());
    assert!(
        !load(&pool, &lost, "old", &rows()[..1], Measured::default())
            .await
            .unwrap()
    );
    let taken = claim(&pool, ENV, "new", Uuid::new_v4(), 60)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.part, lost.part);
    assert_eq!(
        (taken.attempt, taken.interruptions),
        (1, 1),
        "a takeover uses no attempt"
    );
    let all = rows();
    assert!(
        !load(&pool, &lost, "old", &all[..1], Measured::default())
            .await
            .unwrap()
    );
    assert!(!heartbeat(&pool, &lost, "old", 60).await.unwrap());
    assert!(heartbeat(&pool, &taken, "new", 60).await.unwrap());
    assert!(
        load(&pool, &taken, "new", &all[..1], Measured::default())
            .await
            .unwrap()
    );
    load_all(&pool, &all).await;
    let uses: Vec<(String, i32)> = sqlx::query_as(
        "select name, uses from library_index_uses where image_sha256 = $1 order by name",
    )
    .bind(&image)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(uses, [("A.x".to_string(), 3), ("A.y".to_string(), 1)]);
}

#[tokio::test]
async fn a_new_digest_builds_a_new_index_and_the_old_one_answers_nothing() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let (old, new) = (digest('b'), digest('c'));
    begin_at(&pool, &old, &plan()).await;
    load_all(&pool, &rows()).await;
    assert!(ready(&pool, &old).await.unwrap().is_some());

    assert!(begin_at(&pool, &new, &plan()).await);
    assert!(try_begin(&pool, &old, &plan()).await.is_err());
    assert_eq!(
        status(&pool, &old).await.unwrap().unwrap().state,
        "superseded"
    );
    assert_eq!(ready(&pool, &old).await.unwrap(), None);
    assert_eq!(ready(&pool, &new).await.unwrap(), None, "building");
    let c = claim(&pool, ENV, "w", Uuid::new_v4(), 60)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(c.image_sha256, new, "only the new index is built");
    assert!(put_back(&pool, &c, "w").await.unwrap());
    load_all(&pool, &rows()).await;
    assert!(ready(&pool, &new).await.unwrap().is_some());

    // The old rows go in batches, then the old index.
    let mut deleted = 0;
    loop {
        let n = prune(&pool, 2).await.unwrap();
        if n == 0 {
            break;
        }
        deleted += n;
    }
    assert_eq!(deleted, 4 + 1);
    assert_eq!(status(&pool, &old).await.unwrap(), None);
    let left: i64 =
        sqlx::query_scalar("select count(*) from library_index_decls where image_sha256 = $1")
            .bind(&new)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 4);
}

#[tokio::test]
async fn a_part_that_keeps_failing_ends_as_a_fault() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let image = digest('d');
    begin_at(&pool, &image, &plan()[..1]).await;
    for attempt in 1..=MAX_ATTEMPTS {
        let c = claim(&pool, ENV, "w", Uuid::new_v4(), 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c.attempt, attempt);
        assert!(fail(&pool, &c, "w", "exit 1").await.unwrap());
        sqlx::query("update library_index_parts set run_after = now()")
            .execute(&pool)
            .await
            .unwrap();
    }
    assert_eq!(
        claim(&pool, ENV, "w", Uuid::new_v4(), 60).await.unwrap(),
        None
    );
    let s = status(&pool, &image).await.unwrap().unwrap();
    assert_eq!((s.state.as_str(), s.faults), ("building", 1));
}

#[tokio::test]
async fn simultaneous_begins_and_last_parts_leave_one_ready_index() {
    let Some(pool) = testdb::pool().await else {
        return;
    };
    let (a, b, parts) = (digest('e'), digest('f'), plan());
    let (x, y) = tokio::join!(begin_at(&pool, &a, &parts), begin_at(&pool, &b, &parts));
    assert!(x && y);
    let first = claim(&pool, ENV, "one", Uuid::new_v4(), 60)
        .await
        .unwrap()
        .unwrap();
    let second = claim(&pool, ENV, "two", Uuid::new_v4(), 60)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.image_sha256, second.image_sha256);
    let other = if first.image_sha256 == a { &b } else { &a };
    assert_eq!(
        status(&pool, other).await.unwrap().unwrap().state,
        "superseded"
    );
    let modules = [
        module("A", &[], vec![]),
        module("B", &[], vec![]),
        module("C", &[], vec![]),
    ];
    let (x, y) = tokio::join!(
        load(&pool, &first, "one", &modules[..1], Measured::default()),
        load(&pool, &second, "two", &modules[1..], Measured::default())
    );
    assert!(x.unwrap() && y.unwrap());
    assert!(ready(&pool, &first.image_sha256).await.unwrap().is_some());
}

#[tokio::test]
async fn repeated_lease_loss_cannot_starve_the_next_part() {
    let Some(pool) = testdb::pool().await else {
        return;
    };
    let image = digest('e');
    begin_at(&pool, &image, &plan()).await;
    let first = claim(&pool, ENV, "old", Uuid::new_v4(), 60)
        .await
        .unwrap()
        .unwrap();
    sqlx::query(
        "update library_index_parts set attempts = $1, interruptions = $2,
                 lease_expires_at = now() - interval '1 second' where state = 'running'",
    )
    .bind(MAX_ATTEMPTS)
    .bind(MAX_INTERRUPTIONS)
    .execute(&pool)
    .await
    .unwrap();
    let next = claim(&pool, ENV, "new", Uuid::new_v4(), 60)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.part, next.part);
    assert_eq!(status(&pool, &image).await.unwrap().unwrap().faults, 1);
}
