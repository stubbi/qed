use super::*;
use crate::db::{roles::as_role, testdb};

const SPEC: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn fixture() -> Option<(PgPool, Ledger, Writer)> {
    let admin = testdb::pool().await?;
    let ledger = Ledger::new(
        as_role(&admin, "qed_worker_access").await,
        "qed-verify",
        "qed-lean",
    )
    .unwrap();
    let writer = ledger.acquire(Uuid::new_v4(), None).await.unwrap();
    Some((admin, ledger, writer))
}

// Only the migration owner in an isolated test schema can arrange this state.
// There is deliberately no production opening API or external closure assertion.
async fn fixture_open(admin: &PgPool, writer: Writer) {
    sqlx::query("update run_placement_scopes set opened = true where id = $1")
        .bind(writer.scope)
        .execute(admin)
        .await
        .unwrap();
}

#[tokio::test]
async fn scope_is_closed_and_worker_cannot_open_or_release() {
    let Some((admin, ledger, writer)) = fixture().await else {
        return;
    };
    assert!(matches!(
        ledger.initial(writer, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Closed)
    ));
    for sql in [
        "update run_placement_scopes set opened=true",
        "delete from run_placement_scopes",
        "update run_placement_reservations set released_at=now()",
        "delete from run_placement_grants",
    ] {
        assert_eq!(
            sqlx::query(sql)
                .execute(&ledger.pool)
                .await
                .unwrap_err()
                .as_database_error()
                .unwrap()
                .code()
                .as_deref(),
            Some("42501")
        );
    }
    let web = as_role(&admin, "qed_web_access").await;
    assert_eq!(
        sqlx::query("select * from run_placement_grants")
            .execute(&web)
            .await
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .code()
            .as_deref(),
        Some("42501")
    );
}

#[tokio::test]
async fn competing_initials_keep_one_unknown_and_never_reuse_grants() {
    let Some((admin, ledger, writer)) = fixture().await else {
        return;
    };
    fixture_open(&admin, writer).await;
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let ga = Uuid::new_v4();
    let gb = Uuid::new_v4();
    let (one, two) = tokio::join!(ledger.initial(writer, a, ga), ledger.initial(writer, b, gb));
    let first = match (one, two) {
        (Ok(g), Err(Error::Wait)) | (Err(Error::Wait), Ok(g)) => g,
        pair => panic!("unexpected {pair:?}"),
    };
    assert_eq!(first.excluded, Vec::<String>::new());
    ledger.bind_spec(writer, first.grant, SPEC).await.unwrap();
    ledger.bind_spec(writer, first.grant, SPEC).await.unwrap();
    assert!(matches!(
        ledger.bind_spec(writer, first.grant, &"b".repeat(64)).await,
        Err(Error::Invalid)
    ));
    assert_eq!(
        ledger
            .observe(writer, first.grant, "job-one", "pod-one", "node-a")
            .await
            .unwrap(),
        Observation::Assigned
    );
    let next_run = if first.run == a { b } else { a };
    let next = ledger
        .initial(writer, next_run, Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(next.excluded, vec!["node-a"]);
    assert!(matches!(
        ledger.followup(writer, first.run, first.grant).await,
        Err(Error::Invalid)
    ));
    let followup = ledger
        .followup(writer, first.run, Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(followup.required.as_deref(), Some("node-a"));
}

#[tokio::test]
async fn writer_change_closes_scope_and_preserves_grants() {
    let Some((admin, ledger, first)) = fixture().await else {
        return;
    };
    fixture_open(&admin, first).await;
    let grant = ledger
        .initial(first, Uuid::new_v4(), Uuid::new_v4())
        .await
        .unwrap();
    let new = ledger
        .acquire(Uuid::new_v4(), Some(first.epoch))
        .await
        .unwrap();
    assert_eq!(new.epoch, first.epoch + 1);
    assert!(matches!(
        ledger.bind_spec(first, grant.grant, SPEC).await,
        Err(Error::Fenced)
    ));
    assert!(matches!(
        ledger.initial(new, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Closed)
    ));
    let retained: bool =
        sqlx::query_scalar("select draining from run_placement_reservations where run_id=$1")
            .bind(grant.run)
            .fetch_one(&admin)
            .await
            .unwrap();
    assert!(retained);
    assert!(matches!(
        ledger.acquire(Uuid::new_v4(), Some(first.epoch)).await,
        Err(Error::Fenced)
    ));
}

#[tokio::test]
async fn shared_uid_conflict_makes_both_reservations_ambiguous() {
    let Some((admin, ledger, writer)) = fixture().await else {
        return;
    };
    fixture_open(&admin, writer).await;
    let a = ledger
        .initial(writer, Uuid::new_v4(), Uuid::new_v4())
        .await
        .unwrap();
    ledger.bind_spec(writer, a.grant, SPEC).await.unwrap();
    assert_eq!(
        ledger
            .observe(writer, a.grant, "job-a", "pod-a", "node-a")
            .await
            .unwrap(),
        Observation::Assigned
    );
    let b = ledger
        .initial(writer, Uuid::new_v4(), Uuid::new_v4())
        .await
        .unwrap();
    ledger.bind_spec(writer, b.grant, SPEC).await.unwrap();
    assert_eq!(
        ledger
            .observe(writer, b.grant, "pod-a", "pod-b", "node-b")
            .await
            .unwrap(),
        Observation::Ambiguous
    );
    let count: i64 = sqlx::query_scalar(
        "select count(*) from run_placement_reservations where ambiguous and draining",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(count, 2);
    assert!(matches!(
        ledger.initial(writer, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Wait)
    ));
}

#[tokio::test]
async fn exact_job_readback_does_not_release_unknown_gate() {
    let Some((admin, ledger, writer)) = fixture().await else {
        return;
    };
    fixture_open(&admin, writer).await;
    let first = ledger
        .initial(writer, Uuid::new_v4(), Uuid::new_v4())
        .await
        .unwrap();
    ledger.bind_spec(writer, first.grant, SPEC).await.unwrap();
    assert_eq!(
        ledger
            .observe_job(writer, first.grant, "job-1")
            .await
            .unwrap(),
        Observation::Passive
    );
    assert!(matches!(
        ledger.initial(writer, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Wait)
    ));
    assert_eq!(
        ledger
            .observe(writer, first.grant, "job-1", "pod-1", "node-a")
            .await
            .unwrap(),
        Observation::Assigned
    );
    let second = ledger
        .initial(writer, Uuid::new_v4(), Uuid::new_v4())
        .await
        .unwrap();
    ledger.bind_spec(writer, second.grant, SPEC).await.unwrap();
    assert_eq!(
        ledger
            .observe_job(writer, second.grant, "pod-1")
            .await
            .unwrap(),
        Observation::Ambiguous
    );
    assert!(matches!(
        ledger.followup(writer, first.run, Uuid::new_v4()).await,
        Err(Error::Wait)
    ));
}

#[tokio::test]
async fn ledger_caps_three_and_closes_on_restart() {
    let Some((admin, ledger, writer)) = fixture().await else {
        return;
    };
    fixture_open(&admin, writer).await;
    for i in 0..3 {
        let grant = ledger
            .initial(writer, Uuid::new_v4(), Uuid::new_v4())
            .await
            .unwrap();
        ledger.bind_spec(writer, grant.grant, SPEC).await.unwrap();
        assert_eq!(
            ledger
                .observe(
                    writer,
                    grant.grant,
                    &format!("job-{i}"),
                    &format!("pod-{i}"),
                    &format!("node-{i}")
                )
                .await
                .unwrap(),
            Observation::Assigned
        );
    }
    assert!(matches!(
        ledger.initial(writer, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Wait)
    ));
    let new = ledger
        .acquire(Uuid::new_v4(), Some(writer.epoch))
        .await
        .unwrap();
    assert!(matches!(
        ledger.initial(new, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Closed)
    ));
    // Even the fixture owner may not open a scope with retained reservations.
    assert_eq!(
        sqlx::query("update run_placement_scopes set opened=true where id=$1")
            .bind(new.scope)
            .execute(&admin)
            .await
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .code()
            .as_deref(),
        Some("23514")
    );
}

#[tokio::test]
async fn cancellation_keeps_unknown_grants_and_late_observations_do_not_reopen() {
    let Some((admin, ledger, writer)) = fixture().await else {
        return;
    };
    fixture_open(&admin, writer).await;
    let grant = ledger
        .initial(writer, Uuid::new_v4(), Uuid::new_v4())
        .await
        .unwrap();
    ledger.bind_spec(writer, grant.grant, SPEC).await.unwrap();
    ledger.cancel(writer, grant.run).await.unwrap();
    assert!(matches!(
        ledger.initial(writer, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Wait)
    ));
    assert!(matches!(
        ledger.followup(writer, grant.run, Uuid::new_v4()).await,
        Err(Error::Invalid)
    ));
    assert_eq!(
        ledger
            .observe_job(writer, grant.grant, "job-late")
            .await
            .unwrap(),
        Observation::Passive
    );
    assert_eq!(
        ledger
            .observe(writer, grant.grant, "job-late", "pod-late", "node-a")
            .await
            .unwrap(),
        Observation::Ambiguous
    );
    let row: (Option<String>, bool, bool) = sqlx::query_as(
        "select node,draining,ambiguous from run_placement_reservations where run_id=$1",
    )
    .bind(grant.run)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(row, (None, true, true));
    assert!(matches!(
        ledger.initial(writer, Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::Wait)
    ));
}
