//! The structural lane of search (`qed_core::read::constants`) on the seeded Mathlib fixture, as
//! the site's access role runs it: the constants a stored statement names, the vocabulary that
//! counts them, and search and the statement lookup with the lane and without it.
//! Needs `DATABASE_URL`.

mod common;

use common::*;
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
