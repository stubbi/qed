//! The structural lane of search (`qed_core::read::constants`) on the seeded Mathlib fixture, as
//! the site's access role runs it: the constants a stored statement names, the vocabulary that
//! counts them, and search and the statement lookup with the lane and without it.
//! Needs `DATABASE_URL`.

mod common;

use common::*;
use qed_core::read::statement::MAX_STATEMENT_BYTES;
use qed_core::read::{constants, search, shapes, stats};

const WILSON_LIKE: &str = "ZMod.pow_card_sub_one_eq_one";

#[tokio::test]
async fn statements_are_found_by_the_constants_they_name() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = web_pool(&db.pool).await;
    // The site computes the constants with the shapes and counts them with the slow views. Before
    // PostgreSQL 17 its role cannot refresh a view (no MAINTAIN), so the owner does.
    while shapes::index_pending(&pool, 500).await.unwrap() > 0 {}
    let maintain: bool =
        sqlx::query_scalar("select current_setting('server_version_num')::int >= 170000")
            .fetch_one(&pool)
            .await
            .unwrap();
    let refresher = if maintain { &pool } else { &db.pool };
    assert!(stats::refresh_slow(refresher).await.unwrap());

    let stored: Vec<String> = sqlx::query_scalar(
        "select s.constants from statement_shapes s
         join theorems t on t.latest_declaration_id = s.declaration_id
         where t.name = 'Nat.Prime.two_le'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    // `∀ {p : ℕ}, Nat.Prime p → 2 ≤ p`: the bound `p` and the literal are no constants.
    assert_eq!(stored, ["LE.le", "Nat", "Nat.Prime"]);
    let (last, n): (String, i32) =
        sqlx::query_as("select last, n from web_search_constants where name = 'Nat.Prime'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(last, "prime");
    assert!(n >= 3, "{n}");

    // `Prime` resolves by its last part, `≤` by the constant it stands for, and the rarer the
    // constant, the more it weighs.
    let r = constants::resolve(&pool, &constants::mentions("Prime p → 2 ≤ p")).await;
    let group = |name: &str| r.groups.iter().find(|g| g.0.iter().any(|c| c == name));
    let (prime, le) = (group("Nat.Prime"), group("LE.le"));
    assert!(prime.is_some() && le.is_some(), "{r:?}");
    assert!(prime.unwrap().1 > le.unwrap().1, "{r:?}");

    // A statement written with notation and field access ranks the theorem that names the same
    // constants near the top, and the lane only adds matches.
    let q = "∀ {p : ℕ} [Fact p.Prime] {a : ZMod p}, a ≠ 0 → a ^ (p - 1) = 1";
    let none = search::Filters::default();
    let with = search::search_lanes(&pool, q, &none, None, 10, true, search::Lanes::default())
        .await
        .unwrap();
    let names: Vec<&str> = with.rows.iter().map(|t| t.name.as_str()).collect();
    assert!(names.iter().take(3).any(|n| *n == WILSON_LIKE), "{names:?}");
    let without = search::search_lanes(&pool, q, &none, None, 10, true, search::Lanes::LEXICAL)
        .await
        .unwrap();
    assert!(with.total >= without.total);

    // The statement lookup compares the theorems that name the statement's rare constants.
    let m = search::find_statement_lanes(
        &pool,
        Some("theorem t {p : ℕ} [Fact p.Prime] {a : ZMod p} (h : a ≠ 0) : a ^ (p - 1) = 1"),
        None,
        None,
        10,
        search::Lanes::default(),
    )
    .await
    .unwrap();
    let found: Vec<&str> = m
        .by_shape
        .iter()
        .chain(m.similar.iter().map(|(t, _)| t))
        .map(|t| t.name.as_str())
        .collect();
    assert!(found.contains(&WILSON_LIKE), "{found:?}");
    db.drop().await;
}

/// Private statements: one in a private project, one private in Mathlib, and one still marked
/// public in a project made private, each naming a constant no other statement names and the
/// constants of Fermat's little theorem, which public statements name too. Then a public twin of
/// the same shape, whose words share none with theirs, so only the lane finds it.
const PRIVATE: [(&str, &str, &str, &str); 3] = [
    (
        "hidden-lab",
        "Hidden.quux_secret",
        "Hidden.quuxSecret",
        "private",
    ),
    ("mathlib", "Nat.quux_hidden", "Nat.quuxHidden", "private"),
    (
        "hidden-lab",
        "Hidden.quux_stale",
        "Hidden.quuxStale",
        "public",
    ),
];
const TWIN: (&str, &str, &str, &str) = ("mathlib", "Twin.copy_public", "Quux.quuxPublic", "public");

fn quux_statement(constant: &str) -> String {
    format!("∀ {{p : ℕ}} [inst : Fact (Nat.Prime p)] (a : ZMod p), {constant} a = a ^ p")
}

/// List a verified theorem `name` in `project` with `statement` as its printed type. `n` keeps its
/// hashes apart from those of the other theorems a test adds.
async fn add_theorem(
    pool: &sqlx::PgPool,
    n: usize,
    project: &str,
    name: &str,
    visibility: &str,
    statement: &str,
    uses: &[&str],
) {
    let v: uuid::Uuid = sqlx::query_scalar(
        "insert into verifications (verifier_version, started_at, finished_at, result, attestation,
                                    attestation_sha256, kind, visibility)
         values ('qed-verify test', now(), now(), 'pass', '{}', $1, 'project', $2) returning id",
    )
    .bind(format!("{:064x}", 0x5ec7e7 + n))
    .bind(visibility)
    .fetch_one(pool)
    .await
    .expect("verification");
    let d: uuid::Uuid = sqlx::query_scalar(
        "insert into declarations (verification_id, name, kind, module, type_text, type_sha256, axioms, uses)
         values ($1, $2, 'theorem', 'Quux.Basic', $3, $4, '{}', $5) returning id",
    )
    .bind(v)
    .bind(name)
    .bind(statement)
    .bind(format!("{:064x}", 0xc0457 + n))
    .bind(uses)
    .fetch_one(pool)
    .await
    .expect("declaration");
    sqlx::query(
        "insert into theorems (project_id, name, slug, title, fields, latest_declaration_id,
                               latest_verification_id, status, first_verified_at, last_verified_at,
                               search, visibility)
         values ((select id from projects where slug = $1), $2, $1 || '/' || $2, 'A quux result',
                 '{mathematics}', $3, $4, 'verified', now(), now(),
                 to_tsvector('simple', replace($2, '.', ' ')), $5)",
    )
    .bind(project)
    .bind(name)
    .bind(d)
    .bind(v)
    .bind(visibility)
    .execute(pool)
    .await
    .expect("theorem");
}

async fn add_quux_theorems(pool: &sqlx::PgPool) {
    sqlx::query(
        "insert into projects (slug, source_id, name, repo_url, fields, visibility)
         values ('hidden-lab', 'submissions', 'Hidden lab', 'https://example.org/hidden-lab', '{mathematics}', 'private')",
    )
    .execute(pool)
    .await
    .expect("private project");
    for (i, (project, name, constant, visibility)) in PRIVATE.into_iter().chain([TWIN]).enumerate()
    {
        add_theorem(
            pool,
            i,
            project,
            name,
            visibility,
            &quux_statement(constant),
            &[
                "Nat",
                "Fact",
                "Nat.Prime",
                "ZMod",
                constant,
                "Eq",
                "HPow.hPow",
            ],
        )
        .await;
    }
}

#[tokio::test]
async fn private_statements_stay_out_of_the_lane() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    add_quux_theorems(&db.pool).await;
    let pool = web_pool(&db.pool).await;
    while shapes::index_pending(&pool, 500).await.unwrap() > 0 {}
    let maintain: bool =
        sqlx::query_scalar("select current_setting('server_version_num')::int >= 170000")
            .fetch_one(&pool)
            .await
            .unwrap();
    let refresher = if maintain { &pool } else { &db.pool };
    assert!(stats::refresh_slow(refresher).await.unwrap());

    // The shapes are computed for every statement, private ones too, so only the filters keep
    // them out: of the vocabulary, of resolution, and of search and the lookup.
    let stored: Vec<String> = sqlx::query_scalar(
        "select s.constants from statement_shapes s
         join theorems t on t.latest_declaration_id = s.declaration_id
         where t.name = 'Nat.quux_hidden'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(stored.iter().any(|c| c == "Nat.quuxHidden"), "{stored:?}");
    let counted = |constant: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from web_search_constants where name = $1",
            )
            .bind(constant)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    for (_, _, constant, _) in PRIVATE {
        assert_eq!(
            counted(constant).await,
            0,
            "{constant} is in web_search_constants"
        );
        let r = constants::resolve(&pool, &constants::mentions(constant)).await;
        assert!(r.is_empty(), "{constant} resolves to {r:?}");
    }
    assert_eq!(counted(TWIN.2).await, 1);
    assert!(
        !constants::resolve(&pool, &constants::mentions(TWIN.2))
            .await
            .is_empty()
    );

    // Asked for by their own statements, which share public constants, no private theorem is
    // returned, while the lane finds the public twin, which the words alone do not.
    let private_names = PRIVATE.map(|p| p.1);
    let none = search::Filters::default();
    let lookup = |constant: &str, lanes: search::Lanes| {
        let pool = pool.clone();
        let text =
            format!("theorem t {{p : ℕ}} [Fact (Nat.Prime p)] (a : ZMod p) : {constant} a = a ^ p");
        async move {
            let m = search::find_statement_lanes(&pool, Some(&text), None, None, 50, lanes)
                .await
                .unwrap();
            assert!(m.problem.is_none(), "{:?}", m.problem);
            m.by_statement
                .iter()
                .chain(&m.by_hash)
                .chain(&m.by_shape)
                .chain(&m.negations)
                .chain(m.similar.iter().map(|(t, _)| t))
                .map(|t| t.name.clone())
                .collect::<Vec<String>>()
        }
    };
    for (_, _, constant, _) in PRIVATE {
        let found = search::search_lanes(
            &pool,
            &quux_statement(constant),
            &none,
            None,
            50,
            true,
            search::Lanes::default(),
        )
        .await
        .unwrap();
        let names: Vec<&str> = found.rows.iter().map(|t| t.name.as_str()).collect();
        for n in &names {
            assert!(!private_names.contains(n), "search found {n}");
        }
        assert!(names.contains(&TWIN.1), "{names:?}");

        let names = lookup(constant, search::Lanes::default()).await;
        for n in &names {
            assert!(
                !private_names.contains(&n.as_str()),
                "find_statement found {n}"
            );
        }
        assert!(names.iter().any(|n| n == TWIN.1), "{names:?}");
        let words_only = lookup(constant, search::Lanes::LEXICAL).await;
        assert!(!words_only.iter().any(|n| n == TWIN.1), "{words_only:?}");
    }
    db.drop().await;
}

/// During a rolling update the replicas of the release before go on computing queued shapes with
/// their older `shapes::VERSION`, which leaves the constants out. `requeue_stale`, which the site
/// runs at start and then hourly, queues such a row again, and the next pass computes its
/// constants. A row a newer release computed stays as it is.
#[tokio::test]
async fn shapes_an_older_replica_computed_are_computed_again() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = web_pool(&db.pool).await;
    while shapes::index_pending(&pool, 500).await.unwrap() > 0 {}
    let declaration = |name: &'static str| {
        let pool = pool.clone();
        async move {
            let id: uuid::Uuid =
                sqlx::query_scalar("select latest_declaration_id from theorems where name = $1")
                    .bind(name)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            id
        }
    };
    let (older, newer) = (
        declaration("Nat.Prime.two_le").await,
        declaration(WILSON_LIKE).await,
    );
    for (id, version) in [(older, shapes::VERSION - 1), (newer, shapes::VERSION + 1)] {
        sqlx::query(
            "update statement_shapes set version = $2,
                    constants = case when $2 < $3 then null else constants end
             where declaration_id = $1",
        )
        .bind(id)
        .bind(version)
        .bind(shapes::VERSION)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    assert_eq!(shapes::requeue_stale(&pool).await.unwrap(), 1);
    assert_eq!(
        shapes::requeue_stale(&pool).await.unwrap(),
        0,
        "queued once"
    );
    while shapes::index_pending(&pool, 500).await.unwrap() > 0 {}
    let row = |id: uuid::Uuid| {
        let pool = pool.clone();
        async move {
            let row: (i16, Option<Vec<String>>) = sqlx::query_as(
                "select version, constants from statement_shapes where declaration_id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            row
        }
    };
    let (version, constants) = row(older).await;
    assert_eq!(version, shapes::VERSION);
    assert_eq!(
        constants.as_deref(),
        Some(&["LE.le".to_string(), "Nat".into(), "Nat.Prime".into()][..])
    );
    assert_eq!(row(newer).await.0, shapes::VERSION + 1);
    db.drop().await;
}

/// One statement listed twice, padded with spaces to `MAX_STATEMENT_BYTES` and to a byte more.
/// Spaces change neither its shape nor its constants. Indexing leaves the longer one out, and a
/// statement lookup reads no stored statement over the limit, even one an older release indexed,
/// in any lane: the same text, the shape lanes, the structural lane and the words.
#[tokio::test]
async fn statements_over_the_size_limit_stay_out_of_the_lookup() {
    const AT: &str = "Huge.at_limit";
    const OVER: &str = "Huge.over_limit";
    const BODY: &str = "∀ (n : Nat), Big.quuxSize n = n";
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    for (n, name, bytes) in [
        (10, AT, MAX_STATEMENT_BYTES),
        (11, OVER, MAX_STATEMENT_BYTES + 1),
    ] {
        let text = format!("{BODY}{}", " ".repeat(bytes - BODY.len()));
        assert_eq!(text.len(), bytes);
        add_theorem(
            &db.pool,
            n,
            "mathlib",
            name,
            "public",
            &text,
            &["Nat", "Big.quuxSize", "Eq"],
        )
        .await;
    }
    let pool = web_pool(&db.pool).await;
    while shapes::index_pending(&pool, 500).await.unwrap() > 0 {}

    let row = |name: &'static str| {
        let pool = pool.clone();
        async move {
            let row: (Option<String>, Option<String>, Option<Vec<String>>, bool) = sqlx::query_as(
                "select s.shape_md5, s.loose_md5, s.constants, s.pending from statement_shapes s
                 join theorems t on t.latest_declaration_id = s.declaration_id
                 where t.name = $1",
            )
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap();
            row
        }
    };
    let (shape, loose, constants, pending) = row(AT).await;
    assert!(shape.is_some() && loose.is_some() && !pending);
    assert!(
        constants
            .unwrap_or_default()
            .iter()
            .any(|c| c == "Big.quuxSize")
    );
    let (shape, loose, constants, pending) = row(OVER).await;
    assert!(shape.is_none() && loose.is_none() && !pending);
    assert_eq!(constants.unwrap_or_default(), Vec::<String>::new());

    // A release before the limit computed shapes and constants for every statement.
    sqlx::query(
        "update statement_shapes o
         set shape_md5 = a.shape_md5, negates_md5 = a.negates_md5, loose_md5 = a.loose_md5,
             negates_loose_md5 = a.negates_loose_md5, constants = a.constants
         from statement_shapes a
         where o.declaration_id = (select latest_declaration_id from theorems where name = $1)
           and a.declaration_id = (select latest_declaration_id from theorems where name = $2)",
    )
    .bind(OVER)
    .bind(AT)
    .execute(&db.pool)
    .await
    .unwrap();
    let maintain: bool =
        sqlx::query_scalar("select current_setting('server_version_num')::int >= 170000")
            .fetch_one(&pool)
            .await
            .unwrap();
    let refresher = if maintain { &pool } else { &db.pool };
    assert!(stats::refresh_slow(refresher).await.unwrap());

    let lookup = |asked: &'static str, lanes: search::Lanes| {
        let pool = pool.clone();
        async move {
            let m = search::find_statement_lanes(&pool, Some(asked), None, None, 50, lanes)
                .await
                .unwrap();
            assert!(m.problem.is_none(), "{:?}", m.problem);
            let same: Vec<String> = m.by_shape.iter().map(|t| t.name.clone()).collect();
            let similar: Vec<String> = m.similar.iter().map(|(t, _)| t.name.clone()).collect();
            let all: Vec<&String> = (m.by_statement.iter().chain(&m.by_hash).chain(&m.negations))
                .map(|t| &t.name)
                .chain(&same)
                .chain(&similar)
                .collect();
            assert!(!all.iter().any(|n| *n == OVER), "{asked}: {all:?}");
            (same, similar)
        }
    };

    // The same statement, as written and as stored: the shape lanes and the same text.
    for asked in ["theorem t (n : ℕ) : Big.quuxSize n = n", BODY] {
        for lanes in [search::Lanes::LEXICAL, search::Lanes::default()] {
            let (same, _) = lookup(asked, lanes).await;
            assert!(same.iter().any(|n| n == AT), "{asked}: {same:?}");
        }
    }

    // A close statement, whose words neither name has: only the structural lane finds it.
    let close = "theorem t (n : ℕ) : Big.quuxSize n = n + 0";
    let (same, similar) = lookup(close, search::Lanes::LEXICAL).await;
    assert!(!same.iter().chain(&similar).any(|n| n == AT), "{similar:?}");
    let (_, similar) = lookup(close, search::Lanes::default()).await;
    assert!(similar.iter().any(|n| n == AT), "{similar:?}");

    // With the statement's words in their search text, the word lane finds it as well.
    sqlx::query(
        "update theorems set search = to_tsvector('simple', 'big quux size')
         where name = any($1)",
    )
    .bind([AT, OVER])
    .execute(&db.pool)
    .await
    .unwrap();
    let (_, similar) = lookup(close, search::Lanes::LEXICAL).await;
    assert!(similar.iter().any(|n| n == AT), "{similar:?}");
    db.drop().await;
}
