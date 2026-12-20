//! A lost process can leave a claim behind, but never a check without its request identity.
use super::*;
use qed_core::db::checks::{self as intake, Binding, Keyed};
use qed_core::export_check::{Stored, Via};

#[tokio::test]
async fn a_crash_while_binding_a_key_or_item_cannot_leave_a_second_job() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, _) = client(&db.pool, "c").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let request = check(&sha(&bytes), "batchc/run-1");
    let batch = batch(vec![item("a", &sha(&bytes))]);

    // PostgreSQL stops the transaction just as the check id is written to either parent.
    sqlx::raw_sql(
        "create function stop_link() returns trigger language plpgsql as $$
         begin raise exception 'test: interrupted before recording the check id'; end; $$;
         create trigger stop_key before update of check_id on check_requests
             for each row execute function stop_link();
         create trigger stop_item before update of check_id on verification_batch_checks
             for each row execute function stop_link();",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let before = count(&db.pool, "jobs where kind = 'export_check'").await;
    let failed = post_keyed(&site.app, &auth, "k", &request).await;
    assert!(failed.status.is_server_error(), "{}", failed.body);
    let failed = send(&site.app, &auth, &batch).await;
    assert!(failed.status.is_server_error(), "{}", failed.body);
    assert_eq!(count(&db.pool, "export_checks").await, 0);
    assert_eq!(
        count(&db.pool, "jobs where kind = 'export_check'").await,
        before
    );
    assert_eq!(
        count(
            &db.pool,
            "verification_batch_checks where settled_at is null"
        )
        .await,
        1
    );

    sqlx::raw_sql(
        "drop trigger stop_key on check_requests;
         drop trigger stop_item on verification_batch_checks;
         update verification_batch_checks set claimed_at = now() - interval '3 minutes';",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    for _ in 0..2 {
        let response = post_keyed(&site.app, &auth, "k", &request).await;
        assert!(response.status.is_success(), "{}", response.body);
        let response = send(&site.app, &auth, &batch).await;
        assert!(response.status.is_success(), "{}", response.body);
        assert!(body(&response)["checks"][0]["check"]["id"].is_string());
    }
    assert_eq!(count(&db.pool, "export_checks").await, 2);
    assert_eq!(
        count(&db.pool, "jobs where kind = 'export_check'").await,
        before + 2
    );
    db.drop().await;
}

#[tokio::test]
async fn only_the_current_claim_can_bind_a_key_or_item_or_record_a_refusal() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = client(&db.pool, "c").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let web = common::web_pool(&db.pool).await;
    let checks = site.checks();
    let export = intake::export(&web, owner, &sha(&bytes))
        .await
        .unwrap()
        .unwrap();
    let source = "theorem t : True := trivial";
    let source = Stored {
        sha256: sha(source.as_bytes()),
        bytes: source.len() as u64,
    };
    let sent = serde_json::from_value(check(&sha(&bytes), "batchc/run-1")).unwrap();
    let request = intake::request(owner, &sent, &export, source.clone(), Via::Rest);
    let digest = sha(&serde_json::to_vec(&sent).unwrap());
    let Keyed::Make(old_key) = intake::keyed(&web, owner, "k", &digest).await.unwrap() else {
        panic!("no first claim")
    };
    sqlx::query("update check_requests set created_at = now() - interval '2 minutes'")
        .execute(&db.pool)
        .await
        .unwrap();
    let Keyed::Make(new_key) = intake::keyed(&web, owner, "k", &digest).await.unwrap() else {
        panic!("no second claim")
    };
    let before = count(&db.pool, "jobs where kind = 'export_check'").await;
    assert!(
        intake::create(
            &web,
            &checks.serving,
            &request,
            Some(Binding::Key(&old_key)),
            &sent.fields.source,
            &site.store(),
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(count(&db.pool, "export_checks").await, 0);
    assert!(
        intake::create(
            &web,
            &checks.serving,
            &request,
            Some(Binding::Key(&new_key)),
            &sent.fields.source,
            &site.store(),
        )
        .await
        .unwrap()
        .is_some()
    );

    let batch = batch(vec![item("a", &sha(&bytes)), item("b", &sha(&bytes))]);
    let (id, _) = qed_core::db::verification_batches::submit(
        &web,
        auth.strip_prefix("Bearer ").unwrap(),
        &serde_json::from_value(batch).unwrap(),
    )
    .await
    .unwrap();
    let old = intake::claim(&web, owner, id).await.unwrap();
    sqlx::query(
        "update verification_batch_checks set created_at = now() - interval '8 days',
         claimed_at = now() - interval '3 minutes'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let new = intake::claim(&web, owner, id).await.unwrap();
    assert_eq!(new.len(), 2);
    let request = intake::request(owner, &old[0].request, &export, source, Via::Batch);
    assert!(
        intake::create(
            &web,
            &checks.serving,
            &request,
            Some(Binding::Item(&old[0])),
            &sent.fields.source,
            &site.store(),
        )
        .await
        .unwrap()
        .is_none()
    );
    intake::release_batch(&web, &old[0]).await.unwrap();
    intake::refuse(&web, &old[0], "late", "late", "retry")
        .await
        .unwrap();
    assert_eq!(intake::sweep(&web, false).await.unwrap().expired_items, 0);
    assert!(
        intake::create(
            &web,
            &checks.serving,
            &request,
            Some(Binding::Item(&new[0])),
            &sent.fields.source,
            &site.store(),
        )
        .await
        .unwrap()
        .is_some()
    );
    assert_eq!(count(&db.pool, "export_checks").await, 2);
    assert_eq!(
        count(&db.pool, "jobs where kind = 'export_check'").await,
        before + 2
    );

    // One item was never recovered. Its quota is released without touching the completed one.
    sqlx::query("update verification_batch_checks set claimed_at = now() - interval '3 minutes'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(intake::sweep(&web, false).await.unwrap().expired_items, 1);
    assert_eq!(
        count(
            &db.pool,
            "verification_batch_checks where code = 'batch_item_expired'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db.pool,
            "verification_batch_checks where check_id is not null"
        )
        .await,
        1
    );
    assert_eq!(intake::sweep(&web, false).await.unwrap().expired_items, 0);
    db.drop().await;
}

#[tokio::test]
async fn source_storage_failure_rolls_back_the_key_and_job_and_allows_a_fresh_retry() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = token(&db.pool, "alice", "a").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let broken = reopen(&site, |c| c.store = Some(Arc::new(Unstorable))).await;
    let mut request = check(&sha(&bytes), "alice/run-1");
    request["fresh"] = json!(true);
    let source = request["source"].as_str().unwrap().as_bytes();
    let before = count(&db.pool, "jobs where kind = 'export_check'").await;
    for failed in [
        post_keyed(&broken.app, &auth, "storage", &request).await,
        post(&broken.app, &auth, &request).await,
    ] {
        assert_eq!(
            failed.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            failed.body
        );
        assert_eq!(failed.headers["retry-after"], "1");
        assert!(!failed.body.contains("theorem"));
    }
    for table in ["check_sources", "export_checks", "check_requests"] {
        assert_eq!(count(&db.pool, table).await, 0, "{table}");
    }
    assert_eq!(
        count(&db.pool, "jobs where kind = 'export_check'").await,
        before
    );
    assert!(
        !intake::source_known(&db.pool, owner, &sha(source))
            .await
            .unwrap()
    );
    let stored = post_keyed(&site.app, &auth, "storage", &request).await;
    assert_eq!(stored.status, StatusCode::ACCEPTED, "{}", stored.body);
    assert_eq!(site.store().get(&sha(source)).await.unwrap(), source);
    let replay = post_keyed(&broken.app, &auth, "storage", &request).await;
    assert_eq!(replay.status, StatusCode::OK, "{}", replay.body);
    assert_eq!(body(&stored)["id"], body(&replay)["id"]);
    // A genuinely fresh check can use the owner's receipt without another store call.
    let another = post(&broken.app, &auth, &request).await;
    assert_eq!(another.status, StatusCode::ACCEPTED, "{}", another.body);
    assert_ne!(body(&another)["id"], body(&stored)["id"]);
    assert_eq!(count(&db.pool, "check_sources").await, 1);
    // A second account can never rely on Alice's receipt, even for identical source bytes.
    let (bob, _) = token(&db.pool, "bob", "b").await;
    assert_eq!(
        put(&site.app, &bob, &bytes).await.status,
        StatusCode::CREATED
    );
    request["namespace"] = json!("bob/run-1");
    let refused = post(&broken.app, &bob, &request).await;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.body
    );
    assert_eq!(count(&db.pool, "export_checks").await, 2);
    db.drop().await;
}

#[tokio::test]
async fn a_later_batch_error_keeps_the_earlier_source_and_releases_the_rest() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = client(&db.pool, "c").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let items = ["first", "second", "third"].map(|key| {
        let mut i = item(key, &sha(&bytes));
        i["input"]["source"] = json!(format!("theorem {key} : True := trivial"));
        i
    });
    let sources = items
        .each_ref()
        .map(|i| i["input"]["source"].as_str().unwrap().to_string());
    let request = batch(Vec::from(items));
    sqlx::raw_sql(
        "create function stop_second() returns trigger language plpgsql as $$
         begin if new.client_key = 'second' then raise exception 'test: interrupted second admission';
         end if; return new; end; $$;
         create trigger stop_second before update of check_id on verification_batch_checks
             for each row execute function stop_second();",
    ).execute(&db.pool).await.unwrap();
    let failed = send(&site.app, &auth, &request).await;
    assert!(failed.status.is_server_error(), "{}", failed.body);
    assert_eq!(count(&db.pool, "export_checks").await, 1);
    assert_eq!(count(&db.pool, "check_sources").await, 1);
    assert_eq!(
        count(
            &db.pool,
            "verification_batch_checks where claimed_at is null and settled_at is null"
        )
        .await,
        2
    );
    let store = site.store();
    for (i, source) in sources.iter().enumerate() {
        let hash = sha(source.as_bytes());
        assert_eq!(
            intake::source_known(&db.pool, owner, &hash).await.unwrap(),
            i == 0
        );
        assert_eq!(store.exists(&hash).await.unwrap(), i == 0);
    }
    sqlx::query("drop trigger stop_second on verification_batch_checks")
        .execute(&db.pool)
        .await
        .unwrap();
    let broken = reopen(&site, |c| c.store = Some(Arc::new(Unstorable))).await;
    let failed = send(&broken.app, &auth, &request).await;
    assert_eq!(
        failed.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        failed.body
    );
    assert_eq!(count(&db.pool, "export_checks").await, 1);
    assert_eq!(count(&db.pool, "check_sources").await, 1);
    for _ in 0..2 {
        let response = send(&site.app, &auth, &request).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        for i in 0..3 {
            assert!(body(&response)["checks"][i]["check"]["id"].is_string());
        }
    }
    for source in sources {
        assert_eq!(
            store.get(&sha(source.as_bytes())).await.unwrap(),
            source.as_bytes()
        );
    }
    assert_eq!(count(&db.pool, "export_checks").await, 3);
    assert_eq!(count(&db.pool, "check_sources").await, 3);
    db.drop().await;
}

#[tokio::test]
async fn simultaneous_sources_spend_the_remaining_bytes_once_and_a_narrowed_key_is_hidden() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let site = site(&db.pool, true).await;
    let (auth, owner) = client(&db.pool, "c").await;
    let bytes = export("t").into_bytes();
    assert_eq!(
        put(&site.app, &auth, &bytes).await.status,
        StatusCode::CREATED
    );
    let request = check(&sha(&bytes), "batchc/run-1");
    let mut other = request.clone();
    other["source"] = json!("theorem u : True := trivial");
    let limit = (bytes.len() + request["source"].as_str().unwrap().len()) as i64;
    set_limits(&db.pool, owner, &[(Limit::UploadBytesPerDay, limit)]).await;
    let (a, b) = tokio::join!(
        post_keyed(&site.app, &auth, "first", &request),
        post_keyed(&site.app, &auth, "second", &other)
    );
    let (accepted, rejected, key, saved, changed) = if a.status == StatusCode::ACCEPTED {
        (a, b, "first", &request, &other)
    } else {
        (b, a, "second", &other, &request)
    };
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    assert_eq!(code(&rejected), "upload_budget", "{}", rejected.body);
    assert_eq!(
        intake::uploaded_today(&db.pool, owner).await.unwrap(),
        limit as u64
    );
    assert_eq!(count(&db.pool, "check_sources").await, 1);
    let mut new = item("new", &sha(&bytes));
    new["input"]["source"] = changed["source"].clone();
    let mut old = item("old", &sha(&bytes));
    old["input"]["source"] = saved["source"].clone();
    let result = send(&site.app, &auth, &batch(vec![new, old])).await;
    assert_eq!(result.status, StatusCode::ACCEPTED, "{}", result.body);
    assert_eq!(body(&result)["checks"][0]["code"], "upload_budget");
    assert!(body(&result)["checks"][1]["check"]["id"].is_string());
    assert_eq!(count(&db.pool, "check_sources").await, 1);

    sqlx::query("update verification_clients set environments = array['v4.36.0-ca45ccf8'] where owner_id = $1")
        .bind(owner).execute(&db.pool).await.unwrap();
    for (k, r) in [(key, saved), (key, changed), ("new", changed)] {
        let hidden = post_keyed(&site.app, &auth, k, r).await;
        assert_eq!(hidden.status, StatusCode::FORBIDDEN, "{}", hidden.body);
        assert_eq!(code(&hidden), "export_checks_off");
    }
    assert_eq!(count(&db.pool, "check_requests").await, 1);
    db.drop().await;
}
