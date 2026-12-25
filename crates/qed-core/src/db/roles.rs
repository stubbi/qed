//! The access roles of `migrations/0401_access_roles.sql`, checked against Postgres: what each of
//! the site, the worker and the log signer may do (docs/decisions/0016-database-roles.md).

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use super::testdb;

pub(crate) const WEB: &str = "qed_web_access";
pub(crate) const WORKER: &str = "qed_worker_access";
const SIGNER: &str = "qed_signer_access";

/// The verdict, the log and what is derived from a verdict, and the record of changes to account
/// limits. Only the owner may change or remove a row of these.
const EVIDENCE: [&str; 25] = [
    "account_limit_changes",
    "verifications",
    "declarations",
    "statements",
    "log_entries",
    "log_heads",
    "log_head_anchors",
    "signing_keys",
    "module_records",
    "library_replay_sets",
    "library_replay_splits",
    "publication_records",
    "module_graphs",
    "registry_namespaces",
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
/// What the worker appends when it records a run or a publication, the sets of a library's
/// replay, and a change to an account's limits (`qed-worker limits`).
const WORKER_APPENDS: [&str; 22] = [
    "account_limit_changes",
    "verifications",
    "declarations",
    "statements",
    "log_entries",
    "module_records",
    "library_replay_sets",
    "library_replay_splits",
    "publication_records",
    "module_graphs",
    "registry_namespaces",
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
/// The rows of a library's replay: the worker writes and updates them, and never removes one
/// (`migrations/0415_library_replays.sql`).
const WORKER_KEEPS: &str = "library_replays";
/// What the signer reads, and what it appends.
const SIGNER_READS: [&str; 6] = [
    "_sqlx_migrations",
    "log_entries",
    "log_heads",
    "log_head_anchors",
    "log_rekor_attempts",
    "signing_keys",
];
const SIGNER_APPENDS: [&str; 3] = ["log_heads", "log_head_anchors", "signing_keys"];
/// Held artifact metadata is not exposed to the site until entitlement is qualified.
const ARTIFACT_LEDGER: [&str; 6] = [
    "registry_artifact_scopes",
    "registry_artifact_writers",
    "registry_artifact_allocations",
    "registry_artifact_receipts",
    "registry_artifact_byte_checks",
    "registry_artifact_selections",
];
/// Every table the site writes, and how: what crates/qed-web and the qed-core functions it calls
/// write, and what their triggers write. Anything else the site may only read.
const WEB_WRITES: [(&str, &[&str]); 43] = [
    ("account_emails", &["insert"]),
    ("account_logins", &["insert", "update"]),
    ("avatars", &["insert", "update", "delete"]),
    ("candidates", &["insert", "update"]),
    ("certificates", &["insert", "update"]),
    ("check_exports", &["insert", "delete"]),
    ("check_requests", &["insert", "update", "delete"]),
    ("check_sources", &["insert", "delete"]),
    ("check_upload_charges", &["insert", "delete"]),
    ("discussion_comments", &["insert"]),
    ("discussions", &["insert", "update"]),
    ("export_checks", &["insert"]),
    ("follows", &["insert", "delete"]),
    ("identities", &["insert", "update"]),
    ("indexnow_queue", &["insert", "update", "delete"]),
    ("input_cache_hits", &["insert"]),
    ("jobs", &["insert", "update"]),
    ("learner_answers", &["insert", "update"]),
    ("learner_checks", &["insert", "update"]),
    ("learner_episodes", &["insert", "update", "delete"]),
    ("learner_findings", &["insert", "update"]),
    ("learner_quizzes", &["insert", "update"]),
    ("learner_solved", &["insert", "update"]),
    ("learners", &["insert", "update", "delete"]),
    ("native_proof_search", &["insert"]),
    ("native_releases", &["insert"]),
    ("native_sessions", &["insert", "delete"]),
    ("native_tokens", &["insert", "update"]),
    ("owner_claims", &["insert"]),
    ("passkey_challenges", &["insert", "delete"]),
    ("passkeys", &["insert", "update", "delete"]),
    ("projects", &["insert", "update"]),
    ("search_salts", &["insert", "delete"]),
    ("search_visits", &["insert", "delete"]),
    ("sign_in_codes", &["insert", "update", "delete"]),
    ("sign_in_pending", &["insert", "delete"]),
    ("sources", &["insert"]),
    ("statement_shapes", &["update"]),
    ("toolchain_demand", &["insert", "update"]),
    ("verification_batches", &["insert"]),
    ("verification_batch_items", &["insert"]),
    ("verification_batch_checks", &["insert", "update"]),
    ("witness_runs", &["insert"]),
];

/// Tables the site inserts into by column only, and the columns: it records a publication request,
/// and never what the worker decides of it (ADR 0045).
const WEB_INSERTS_COLUMNS: [(&str, &[&str]); 5] = [
    (
        "batch_publications",
        &[
            "batch_id",
            "ordinal",
            "source_id",
            "state",
            "reason",
            "detail",
        ],
    ),
    ("publication_source_jobs", &["job_id", "source_id"]),
    ("publication_sources", &["repository", "repo_key", "commit"]),
    (
        "publication_withdrawals",
        &["batch_id", "ordinal", "reason"],
    ),
    (
        "reported_identity_claims",
        &["identity_id", "account_id", "github_id"],
    ),
];

/// Columns the site updates by column only: when a client asked again for an item that a source
/// refused for what GitHub showed (ADR 0045), the account a follow points at and its handle, and
/// the public scope of a cached verdict whose draft it publishes (ADR 0055 decision 7).
pub(crate) const WEB_UPDATES_COLUMNS: [(&str, &[&str]); 3] = [
    ("batch_publications", &["requested_at"]),
    ("follows", &["handle", "identity_id"]),
    ("input_cache", &["public_sha256"]),
];

/// Whether the site may `privilege` on `table`.
fn web_writes(table: &str, privilege: &str) -> bool {
    WEB_WRITES
        .iter()
        .any(|(t, verbs)| *t == table && verbs.contains(&privilege))
}

/// A pool on the same schema whose connections act as `role`, as a login that is a member of it
/// does in production.
pub(crate) async fn as_role(pool: &PgPool, role: &str) -> PgPool {
    let options = (*pool.connect_options()).clone().options([("role", role)]);
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("connect as an access role")
}

/// The SQLSTATE a statement fails with, or `None` when it succeeds.
pub(crate) async fn refused(pool: &PgPool, sql: &str) -> Option<String> {
    match sqlx::query(sql).execute(pool).await {
        Ok(_) => None,
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.to_string()),
        Err(e) => panic!("{sql}: {e}"),
    }
}

pub(crate) const DENIED: Option<&str> = Some("42501");

/// One verification and its log entry, numbered `i`.
async fn one_entry(pool: &PgPool, i: u32) -> Uuid {
    let mut tx = pool.begin().await.unwrap();
    let id: Uuid = sqlx::query_scalar(
        "insert into verifications
             (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
         values ('fixture', now(), now(), 'pass', '{}', $1) returning id",
    )
    .bind(format!("{i:064x}"))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    super::record::append_log(&mut tx, id, &format!("{i:064x}"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn the_worker_appends_evidence_and_never_changes_it() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    one_entry(&pool, 1).await;
    let worker = as_role(&pool, WORKER).await;
    for sql in [
        "update log_entries set prev = 'rewritten'",
        "delete from log_entries",
        "update verifications set result = 'fail'",
        "delete from verifications",
        "update declarations set name = 'x'",
        "delete from statements",
        "update module_records set compiled_sha256 = key",
        "delete from module_records",
        "update library_replay_sets set set = '{}'::jsonb",
        "delete from library_replay_sets",
        "delete from library_replays",
        "truncate verifications cascade",
        "insert into log_heads (seq, head, key_id, signature) values (1, 'h', 'k', 's')",
        "insert into signing_keys (key_id, public_key, public_key_pem) values ('k', 'p', 'p')",
        "delete from log_heads",
        "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
         values (99999, 'x', true, '\\x00', 1)",
    ] {
        assert_eq!(refused(&worker, sql).await.as_deref(), DENIED, "{sql}");
    }
    assert_eq!(
        refused(
            &worker,
            "insert into sources (id, name, kind) values ('w', 'w', 'library')"
        )
        .await,
        None
    );
    assert_eq!(
        refused(&worker, "update sources set name = 'w2' where id = 'w'").await,
        None
    );
    // The append path itself: a verification and its log entry.
    one_entry(&worker, 2).await;
    let n: i64 = sqlx::query_scalar("select count(*) from log_entries")
        .fetch_one(&worker)
        .await
        .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn the_site_reads_evidence_and_never_writes_it() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let vid = one_entry(&pool, 1).await;
    let web = as_role(&pool, WEB).await;
    for sql in [
        "insert into verifications
             (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
         values ('x', now(), now(), 'pass', '{}', 'x')",
        "insert into log_entries (seq, prev, verification_id, attestation_sha256, entry_sha256)
         select 2, entry_sha256, verification_id, 'x', 'y' from log_entries",
        "update verifications set result = 'fail'",
        "delete from log_entries",
        "insert into log_heads (seq, head, key_id, signature) values (1, 'h', 'k', 's')",
        // The projection and the runs are the worker's to write.
        "update theorems set status = 'failed'",
        "update runs set result = 'pass'",
        "delete from run_steps",
        "update witnesses set url = null",
        "update sources set name = 'x'",
        "delete from projects",
    ] {
        assert_eq!(refused(&web, sql).await.as_deref(), DENIED, "{sql}");
    }
    let found: Uuid = sqlx::query_scalar("select verification_id from log_entries where seq = 1")
        .fetch_one(&web)
        .await
        .unwrap();
    assert_eq!(found, vid);
    assert_eq!(
        refused(
            &web,
            "insert into sources (id, name, kind) values ('w', 'w', 'library')"
        )
        .await,
        None
    );
    // The summary views, which the site refreshes. PostgreSQL 16 has no MAINTAIN, and there the
    // site runs as a superuser in development only.
    let version: i32 = sqlx::query_scalar("select current_setting('server_version_num')::int")
        .fetch_one(&pool)
        .await
        .unwrap();
    if version >= 170000 {
        crate::read::stats::refresh(&web).await.unwrap();
        crate::read::stats::refresh_slow(&web).await.unwrap();
    }
}

#[tokio::test]
async fn the_signer_appends_heads_and_reads_nothing_else() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    one_entry(&pool, 1).await;
    let signer = as_role(&pool, SIGNER).await;
    let key = crate::log::LogSigner::generate();
    let entries = super::record::all_entries(&signer).await.unwrap();
    let head = crate::log::verify_chain(&entries).unwrap().unwrap();
    super::log::publish_key(
        &signer,
        &crate::log::publish_key(&key.verifying_key()).unwrap(),
    )
    .await
    .unwrap();
    assert!(
        super::log::insert_head(&signer, &key.sign_head(head.seq, &head.entry_sha256))
            .await
            .unwrap()
    );
    assert_eq!(
        super::log::latest_head(&signer).await.unwrap().unwrap().seq,
        1
    );
    for sql in [
        "insert into verifications
             (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
         values ('x', now(), now(), 'pass', '{}', 'x')",
        "select count(*) from sources",
        "select count(*) from verifications",
        "update log_heads set signature = 'x'",
        "delete from log_heads",
        "update log_entries set prev = 'x'",
        "insert into sources (id, name, kind) values ('w', 'w', 'library')",
    ] {
        assert_eq!(refused(&signer, sql).await.as_deref(), DENIED, "{sql}");
    }
    super::wait_for_schema(&signer, std::time::Duration::ZERO)
        .await
        .unwrap();
}

/// The site inserts the columns of a publication request and no other, and updates only when a
/// request was made.
#[tokio::test]
async fn the_site_writes_publication_requests_by_column() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let mut wrong = Vec::new();
    for (table, allowed) in WEB_INSERTS_COLUMNS {
        let columns: Vec<String> = sqlx::query_scalar(
            "select column_name::text from information_schema.columns
             where table_schema = current_schema() and table_name = $1",
        )
        .bind(table)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(!columns.is_empty(), "{table}");
        let updated = WEB_UPDATES_COLUMNS
            .iter()
            .find(|(t, _)| *t == table)
            .map_or(&[][..], |(_, c)| *c);
        for column in columns {
            for (privilege, allowed) in [("insert", allowed), ("update", updated)] {
                let has: bool = sqlx::query_scalar(
                    "select has_column_privilege($1, format('%I', $2::text), $3, $4)",
                )
                .bind(WEB)
                .bind(table)
                .bind(&column)
                .bind(privilege)
                .fetch_one(&pool)
                .await
                .unwrap();
                if has != allowed.contains(&column.as_str()) {
                    wrong.push(format!("{privilege} {table}.{column}: {has}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Every relation of the schema has the privileges of its kind, so that a later migration that
/// forgets a grant or a revoke fails here.
#[tokio::test]
async fn every_relation_has_the_privileges_of_its_kind() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    // A table a later migration makes gets the defaults.
    sqlx::query("create table a_later_table (id int primary key)")
        .execute(&pool)
        .await
        .unwrap();
    let maintain: bool =
        sqlx::query_scalar("select current_setting('server_version_num')::int >= 170000")
            .fetch_one(&pool)
            .await
            .unwrap();
    let relations: Vec<(String, String)> = sqlx::query_as(
        "select c.relname::text, c.relkind::text from pg_class c
         where c.relnamespace = (select oid from pg_namespace where nspname = current_schema())
           and c.relkind in ('r', 'p', 'v', 'm')
         order by c.relname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(relations.iter().any(|(t, _)| t == "a_later_table"));
    let mut wrong = Vec::new();
    for (table, kind) in &relations {
        let evidence = EVIDENCE.contains(&table.as_str());
        let migrations = table == "_sqlx_migrations";
        let writable = kind == "r" || kind == "p";
        let artifact = ARTIFACT_LEDGER.contains(&table.as_str());
        let artifact_writer = table == "registry_artifact_writers";
        let library_request = table == "registry_library_requests";
        let signer_attempts = table == "log_rekor_attempts";
        let package_index = table.starts_with("registry_package_");
        let kept = table == WORKER_KEEPS;
        let package_policy = matches!(
            table.as_str(),
            "registry_package_active_policy" | "registry_package_capture_retries"
        );
        let ordinary = writable
            && !evidence
            && !migrations
            && !artifact
            && !library_request
            && !package_index
            && !signer_attempts
            && !kept;
        for role in [WEB, WORKER, SIGNER] {
            for privilege in [
                "select",
                "insert",
                "update",
                "delete",
                "truncate",
                "references",
                "trigger",
                "maintain",
            ] {
                if privilege == "maintain" && !maintain {
                    continue;
                }
                let want = match (role, privilege) {
                    (_, "truncate" | "references" | "trigger") => false,
                    (SIGNER, "select") => SIGNER_READS.contains(&table.as_str()),
                    (SIGNER, "insert") => SIGNER_APPENDS.contains(&table.as_str()),
                    (SIGNER, _) => false,
                    (WEB, "select") => {
                        !artifact && !library_request && !package_index && !signer_attempts
                    }
                    (_, "select") => !signer_attempts,
                    (WORKER, "insert") => {
                        ordinary
                            || kept
                            || artifact
                            || (package_index && writable)
                            || WORKER_APPENDS.contains(&table.as_str())
                    }
                    (WORKER, "update") => ordinary || kept || artifact_writer || package_policy,
                    (WORKER, "delete") => ordinary,
                    (WEB, "insert" | "update" | "delete") => web_writes(table, privilege),
                    // Only the summary views it refreshes: MAINTAIN on a table allows LOCK TABLE.
                    (WEB, "maintain") => crate::read::stats::VIEWS
                        .iter()
                        .chain(&crate::read::stats::SLOW_VIEWS)
                        .any(|v| v == table),
                    _ => false,
                };
                let has: bool = sqlx::query_scalar(
                    "select has_table_privilege($1, format('%I', $2::text), $3)",
                )
                .bind(role)
                .bind(table)
                .bind(privilege)
                .fetch_one(&pool)
                .await
                .unwrap();
                if has != want {
                    wrong.push(format!("{role} {privilege} on {table} ({kind}): {has}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "privileges that differ: {wrong:#?}");
    // The pending library ledger grants the worker only inserts of the four
    // prospective input columns. No current runtime role may attach a job.
    for column in [
        "request_id",
        "scope_id",
        "build_key",
        "build_inputs",
        "pending_slot",
        "job_id",
        "requested_at",
    ] {
        let permitted: bool = sqlx::query_scalar(
            "select has_column_privilege($1, 'registry_library_requests', $2, 'insert')",
        )
        .bind(WORKER)
        .bind(column)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            permitted,
            matches!(
                column,
                "scope_id" | "build_key" | "build_inputs" | "pending_slot"
            ),
            "library request insert: {column}"
        );
    }
}
