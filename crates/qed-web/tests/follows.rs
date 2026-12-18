//! Following owners and accounts, and Home.
mod common;

use axum::http::{StatusCode, header};
use common::*;

async fn post(a: &App, path: &str, body: &str, cookie: &str) -> Resp {
    a.req(
        "POST",
        path,
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("origin", "https://qedsquare.com"),
            ("cookie", cookie),
        ],
        Some(body),
    )
    .await
}

async fn get(a: &App, path: &str, cookie: &str) -> Resp {
    a.req(
        "GET",
        path,
        &[("accept", "text/html"), ("cookie", cookie)],
        None,
    )
    .await
}

#[tokio::test]
async fn following_fills_home_and_the_mark_leads_there() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:reader', 'Reader') returning id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let secret = "ab".repeat(32);
    qed_core::db::signin::start_session(
        &db.pool,
        id,
        &qed_core::sha256_hex(b"token"),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .unwrap();
    let me = format!("__Host-qed-workspace={secret}");

    assert_eq!(
        get(&a, "/home", "").await.headers[header::LOCATION],
        "/auth"
    );
    let home = get(&a, "/home", &me).await;
    assert_eq!(home.status, StatusCode::OK);
    assert_eq!(home.headers[header::CACHE_CONTROL], "private, no-store");
    assert!(home.body.contains("You follow nobody yet"));
    assert!(
        home.body.contains("href=\"/leanprover-community\""),
        "owners are suggested"
    );

    // The mark leads Home when signed in, and to the registry otherwise.
    assert_eq!(get(&a, "/", &me).await.headers[header::LOCATION], "/home");
    assert_eq!(get(&a, "/", "").await.status, StatusCode::OK);

    // An account cannot follow itself, by its handle or by an owner it claimed.
    sqlx::query(
        "insert into owner_claims (login, identity_id, github_id) values ('readers-org', $1, '77')",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    for me_too in ["reader", "Readers-Org"] {
        post(&a, "/follows", &format!("handle={me_too}&follow=1"), &me).await;
    }
    let mine: i64 = sqlx::query_scalar("select count(*) from follows where follower_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(mine, 0);

    let followed = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=1&back=%2Fhome",
        &me,
    )
    .await;
    assert_eq!(followed.status, StatusCode::SEE_OTHER);
    assert_eq!(followed.headers[header::LOCATION], "/home");
    let home = get(&a, "/home", &me).await;
    assert!(
        home.body.contains("class=\"fd-head\""),
        "a group for Mathlib"
    );
    assert!(home.body.contains("new results"));
    assert!(home.body.contains("class=\"xp-card\""));
    assert!(home.body.contains("All from @leanprover-community"));

    let who = get(&a, "/auth/me", &me).await;
    assert!(
        who.body.contains("\"follows\":[\"leanprover-community\"]"),
        "{}",
        who.body
    );
    let page = get(&a, "/leanprover-community", "").await;
    assert!(page.body.contains("<b>1</b> follower"));
    assert!(page.body.contains("data-follow=\"leanprover-community\""));

    // A return address on another host is never followed.
    let away = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=0&back=%2F%2Fevil.example",
        &me,
    )
    .await;
    assert_eq!(away.headers[header::LOCATION], "/leanprover-community");
    // Form decoding must not turn a return path into a browser-normalized host.
    for back in [
        "%2F%09%2Fevil.example",
        "%2F%0D%2Fevil.example",
        "%2F%0A%2Fevil.example",
        "%2F%5Cevil.example",
        "%2Fhome%00",
        "%2Fhome%20next",
    ] {
        let response = post(
            &a,
            "/follows",
            &format!("handle=leanprover-community&follow=0&back={back}"),
            &me,
        )
        .await;
        assert_eq!(response.status, StatusCode::SEE_OTHER, "{back}");
        assert_eq!(response.headers[header::LOCATION], "/leanprover-community");
    }
    let local = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=0&back=%2Fexplore%3Fq%3DLean%2520proof%23results",
        &me,
    )
    .await;
    assert_eq!(
        local.headers[header::LOCATION],
        "/explore?q=Lean%20proof#results"
    );
    assert!(
        get(&a, "/home", &me)
            .await
            .body
            .contains("You follow nobody yet")
    );

    // Without a session, following asks to sign in.
    assert_eq!(
        post(&a, "/follows", "handle=x&follow=1", "").await.headers[header::LOCATION],
        "/auth"
    );
    db.drop().await;
}

async fn account(db: &Db, handle: &str) -> uuid::Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2) returning id",
    )
    .bind(format!("qed:{handle}"))
    .bind(handle)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_follow_follows_the_person() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let _a = app(&db.pool).await;
    let reader = account(&db, "reader").await;
    let alice = account(&db, "alice").await;
    assert!(
        qed_core::db::follows::follow(&db.pool, reader, "alice")
            .await
            .unwrap()
    );
    assert_eq!(
        qed_core::db::follows::followers(&db.pool, "alice")
            .await
            .unwrap(),
        1
    );

    // Alice changes her handle, and someone else takes the old one.
    sqlx::query("update identities set handle = 'qed:alice2' where id = $1")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    let newcomer = account(&db, "alice").await;

    assert_eq!(
        qed_core::db::follows::following(&db.pool, reader)
            .await
            .unwrap(),
        vec!["alice2".to_string()]
    );
    assert_eq!(
        qed_core::db::follows::followers(&db.pool, "alice")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(newcomer), "alice")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(alice), "alice2")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        qed_core::db::follows::following_count(&db.pool, reader)
            .await
            .unwrap(),
        1
    );

    // A follow of an owner nobody has claimed lands on the account that claims it later.
    qed_core::db::follows::follow(&db.pool, reader, "some-org")
        .await
        .unwrap();
    qed_core::db::signin::claim(&db.pool, alice, "some-org", "99")
        .await
        .unwrap();
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(alice), "alice2")
            .await
            .unwrap(),
        1,
        "one follower, counted once"
    );
    let stored: Option<uuid::Uuid> =
        sqlx::query_scalar("select identity_id from follows where handle = 'some-org'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored, Some(alice));
    db.drop().await;
}

/// What the feed shows: results verified per project and day, runs that checked a project again,
/// and follows, newest first and paged by an opaque cursor.
#[tokio::test]
async fn feed_events_by_scope_and_page() {
    use qed_core::read::feed::{Cursor, Event, Scope, events};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = &db.pool;
    let reader = account(&db, "reader").await;
    let b = account(&db, "b").await;
    for owner in ["leanprover-community", "lefttosolve2"] {
        assert!(
            qed_core::db::follows::follow(pool, reader, owner)
                .await
                .unwrap()
        );
    }

    // A sweep checks Mathlib again, and does not pass.
    let sweep: uuid::Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version,
             started_at, finished_at, result, kernels, attestation, attestation_sha256, runner, kind)
         select candidate_id, build_id, environment_id, verifier_version,
                now() - interval '1 hour', now(), 'fail', kernels, attestation, md5(random()::text), 'qed', kind
         from verifications v
         where v.build_id = (select b.id from builds b join projects p on p.id = b.project_id
                             where p.slug = 'mathlib' and b.toolchain = 'leanprover/lean4:v4.36.0')
         returning id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    // A hidden result of a followed project never shows.
    sqlx::query(
        "update theorems set visibility = 'private'
         where id = (select t.id from theorems t join projects p on p.id = t.project_id
                     where p.slug = 'open-math-agents' order by t.first_verified_at desc limit 1)",
    )
    .execute(pool)
    .await
    .unwrap();

    let (all, next) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert!(next.is_none(), "one page holds everything");
    assert!(
        all.windows(2).all(|w| w[0].at() >= w[1].at()),
        "newest first: {all:#?}"
    );
    let mut owners = std::collections::BTreeSet::new();
    for e in &all {
        if let Event::Verified {
            owner,
            project,
            run_day,
            count,
            more_than,
            first,
            ..
        } = e
        {
            owners.insert(owner.clone());
            let n: i64 = sqlx::query_scalar(
                "select count(*) from theorems t join projects p on p.id = t.project_id
                 where p.slug = $1 and t.status in ('verified', 'conditional')
                   and t.visibility = 'public'
                   and (t.first_verified_at at time zone 'UTC')::date = $2",
            )
            .bind(project)
            .bind(run_day)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(*count, n, "{project} on {run_day}");
            assert!(!more_than);
            assert!(!first.is_empty() && first.len() <= 2);
            for t in first {
                assert_eq!(&t.project_slug, project);
                assert_eq!(t.first_verified_at.unwrap().date_naive(), *run_day);
            }
        }
    }
    assert_eq!(
        owners.into_iter().collect::<Vec<_>>(),
        ["leanprover-community", "lefttosolve2"]
    );
    let checked: Vec<_> = all
        .iter()
        .filter_map(|e| match e {
            Event::CheckedAgain {
                project,
                run_id,
                passed,
                toolchain,
                ..
            } => Some((project.as_str(), *run_id, *passed, toolchain.clone())),
            _ => None,
        })
        .collect();
    let v436 = Some("leanprover/lean4:v4.36.0".to_string());
    let earlier: uuid::Uuid = sqlx::query_scalar(
        "select v.id from verifications v join builds b on b.id = v.build_id
         where b.toolchain = 'leanprover/lean4:v4.36.0' and v.id <> $1
           and b.project_id = (select id from projects where slug = 'mathlib')",
    )
    .bind(sweep)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        checked,
        [
            ("mathlib", sweep, false, v436.clone()),
            ("mathlib", earlier, true, v436)
        ],
        "each run once, newest first; Mathlib's first run is not a check again"
    );
    assert!(
        !all.iter().any(|e| matches!(e, Event::Followed { .. })),
        "nobody followed the reader"
    );

    // B follows the reader: the reader's own activity says so; the Following tab only once the
    // reader follows B.
    assert!(
        qed_core::db::follows::follow(pool, b, "reader")
            .await
            .unwrap()
    );
    let followed = |es: &[Event]| {
        es.iter()
            .filter_map(|e| match e {
                Event::Followed { by, .. } => Some(by.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (you, _) = events(pool, Scope::You(reader), None, 50).await.unwrap();
    assert_eq!(followed(&you), ["b"]);
    let (theirs, _) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert!(followed(&theirs).is_empty());
    qed_core::db::follows::follow(pool, reader, "b")
        .await
        .unwrap();
    let (theirs, _) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert_eq!(followed(&theirs), ["b"]);

    // New across QED shows verified results only, from every project, with the same groups as
    // the scoped walk.
    let (across, _) = events(pool, Scope::All, None, 50).await.unwrap();
    assert!(across.iter().all(|e| matches!(e, Event::Verified { .. })));
    for e in all.iter().filter(|e| matches!(e, Event::Verified { .. })) {
        assert!(
            across.iter().any(|a| a.cursor() == e.cursor()),
            "{:?} is in New across QED",
            e.cursor()
        );
    }
    let hidden: Vec<String> =
        sqlx::query_scalar("select slug from theorems where visibility = 'private'")
            .fetch_all(pool)
            .await
            .unwrap();
    for e in all.iter().chain(&across) {
        if let Event::Verified { first, .. } = e {
            assert!(first.iter().all(|t| !hidden.contains(&t.slug)));
        }
    }
    assert!(
        across.len()
            > all
                .iter()
                .filter(|e| matches!(e, Event::Verified { .. }))
                .count()
    );

    // Pages of two are disjoint, and together they are the whole list.
    for scope in [Scope::Following(reader), Scope::All, Scope::You(reader)] {
        let (whole, _) = events(pool, scope, None, 50).await.unwrap();
        let mut paged = Vec::new();
        let mut after: Option<Cursor> = None;
        loop {
            let (page, next) = events(pool, scope, after.as_ref(), 2).await.unwrap();
            assert!(page.len() <= 2);
            paged.extend(page.iter().map(Event::cursor));
            match next {
                Some(c) => {
                    let text = c.to_string();
                    assert_eq!(Cursor::parse(&text), Some(c.clone()));
                    after = Some(c);
                }
                None => break,
            }
        }
        assert_eq!(
            paged,
            whole.iter().map(Event::cursor).collect::<Vec<_>>(),
            "{scope:?}"
        );
    }
    assert_eq!(Cursor::parse("not a cursor"), None);

    // A count stops at 10,000 and says so.
    sqlx::query(
        "insert into theorems (project_id, name, slug, status, first_verified_at, last_verified_at)
         select p.id, 'Many.n' || i, 'qed-dev-examples/Many.n' || i, 'verified',
                date_trunc('day', now(), 'UTC') + interval '1 minute', now()
         from projects p, generate_series(1, 10001) i where p.slug = 'qed-dev-examples'",
    )
    .execute(pool)
    .await
    .unwrap();
    let (across, _) = events(pool, Scope::All, None, 1).await.unwrap();
    match &across[..] {
        [
            Event::Verified {
                project,
                count,
                more_than,
                ..
            },
        ] => {
            assert_eq!(project, "qed-dev-examples");
            assert_eq!((*count, *more_than), (10_000, true));
        }
        other => panic!("{other:#?}"),
    }
    db.drop().await;
}

/// Your activity covers the projects an account published on QED itself, as its profile counts
/// them, and not only those of the GitHub owners it is.
#[tokio::test]
async fn your_activity_includes_native_projects() {
    use qed_core::read::feed::{Event, Scope, events};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = &db.pool;
    let author = account(&db, "author").await;
    let (you, _) = events(pool, Scope::You(author), None, 50).await.unwrap();
    assert!(you.is_empty(), "{you:#?}");
    // A project the account published: no GitHub repository, owned by the account, with results
    // of a passing run.
    sqlx::query(
        "update projects set owner_id = $1, repo_url = null, repo_key = null
         where slug = 'qed-dev-examples'",
    )
    .bind(author)
    .execute(pool)
    .await
    .unwrap();
    let (you, _) = events(pool, Scope::You(author), None, 50).await.unwrap();
    assert!(
        you.iter().any(|e| matches!(
            e,
            Event::Verified { project, count, .. } if project == "qed-dev-examples" && *count > 0
        )),
        "{you:#?}"
    );
    db.drop().await;
}
