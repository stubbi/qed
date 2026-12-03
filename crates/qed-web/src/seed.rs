//! Development fixtures for the site: real Mathlib names and statements, the pairs of the
//! open-math-agents repository as pending candidates, and verification records shaped like QED's attestations.
//!
//! Every verdict this module writes is a fixture. Each attestation carries `"fixture": true`,
//! each verifier version says "development fixture", and the site refuses to start in
//! production while any fixture is in the database. Three runs (`qed-dev-examples`,
//! `qed-dev-native`, `qed-dev-broken`) carry real logs: their steps were run locally with the
//! Lean v4.36.0 toolchain and its bundled kernels, and their output is kept verbatim.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, bail};
use chrono::{DateTime, Duration, TimeZone, Utc};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::config::{DEV_LOG_KEY_ID, DEV_LOG_KEY_SEED};
use crate::util::{canonical_json, sha256_hex};
use qed_core::read::fields::field_for_module;
use qed_core::read::search::{SEARCH_VECTOR_SQL, words};

/// The fixture marker written into every attestation.
pub const FIXTURE_NOTE: &str =
    "Development fixture written by qed-web's seed tool. This is not a verification.";
pub const VERIFIER: &str = "qed-verify (development fixture)";

const MATHLIB_JSON: &str = include_str!("../fixtures/mathlib-theorems.json");
const PAIRS_SAMPLE: &str = include_str!("../fixtures/pairs-sample.json");
const RUN_EXAMPLES: &str = include_str!("../fixtures/runs/examples.json");
const RUN_NATIVE: &str = include_str!("../fixtures/runs/native.json");
const RUN_NATIVE_FAULT: &str = include_str!("../fixtures/runs/native-fault.json");
const RUN_BROKEN: &str = include_str!("../fixtures/runs/broken.json");

/// Options for one seeding.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// All pairs, from `pairs_extract.py`; the embedded sample when `None`.
    pub pairs_path: Option<String>,
    /// Empty every registry table first.
    pub reset: bool,
}

/// What was written.
#[derive(Debug, Default)]
pub struct Summary {
    pub theorems: usize,
    pub verifications: usize,
    pub candidates: usize,
    pub log_entries: usize,
}

/// The repository the pair fixtures come from. Provenance, linked like every other repository.
const PAIRS_REPO: &str = "https://github.com/lefttosolve2/open-math-agents";

const MATHLIB_NEW: &str = "fc4f59e577feb1a4956671bc04ac18aaaf8cd842";
const MATHLIB_OLD: &str = "0df444a360eaa60ab8c11dca51a86af692955474";

fn t(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn fake_hash(parts: &[&str]) -> String {
    sha256_hex(format!("qed-fixture\n{}", parts.join("\n")).as_bytes())
}

/// Seal an attestation: SHA-256 over its canonical JSON, without its own digest field.
pub fn seal(att: &mut Value) -> String {
    if let Some(o) = att.as_object_mut() {
        o.remove("attestation_sha256");
    }
    let h = sha256_hex(canonical_json(att).as_bytes());
    if let Some(o) = att.as_object_mut() {
        o.insert("attestation_sha256".into(), Value::String(h.clone()));
    }
    h
}

/// Apply the migrations, then write the fixtures.
pub async fn run(pool: &PgPool, opts: &Options) -> anyhow::Result<Summary> {
    sqlx::migrate!("../../migrations")
        .run(pool)
        .await
        .context("applying migrations")?;
    let mut tx = pool.begin().await?;
    if opts.reset {
        sqlx::query(
            "truncate log_heads, log_entries, submissions, jobs, theorems, declarations, verifications,
             candidates, builds, projects, environments, sources restart identity cascade",
        )
        .execute(&mut *tx)
        .await?;
    } else {
        let n: i64 = sqlx::query_scalar("select count(*) from sources")
            .fetch_one(&mut *tx)
            .await?;
        if n > 0 {
            bail!(
                "the database already holds sources; run again with --reset to replace everything"
            );
        }
    }
    let mut s = Summary::default();
    let mut w = Writer {
        tx,
        runs: Vec::new(),
        renames: Vec::new(),
    };
    w.sources().await?;
    w.environments().await?;
    let projects = w.projects().await?;
    s.theorems += w.mathlib(&projects).await?;
    s.theorems += w.genuine_runs(&projects).await?;
    s.theorems += w.renames(&projects).await?;
    let pairs: Value = match &opts.pairs_path {
        Some(p) => serde_json::from_str(
            &std::fs::read_to_string(p).with_context(|| format!("reading {p}"))?,
        )?,
        None => serde_json::from_str(PAIRS_SAMPLE)?,
    };
    let (th, cand) = w.repository_pairs(&projects, &pairs).await?;
    s.theorems += th;
    s.candidates += cand;
    s.verifications = w.runs.len();
    s.log_entries = w.log().await?;
    w.rename_rows().await?;
    w.jobs_and_submissions().await?;
    w.tx.commit().await?;
    qed_core::read::stats::refresh(pool).await?;
    Ok(s)
}

struct Writer {
    tx: Transaction<'static, Postgres>,
    /// Every verification written, for the log: (finished_at, id, attestation_sha256).
    runs: Vec<(DateTime<Utc>, Uuid, String)>,
    /// Renames to record once the log holds the runs they come from.
    renames: Vec<RenameFixture>,
}

/// A row of `theorem_renames` before its run's log entry exists.
struct RenameFixture {
    project: Uuid,
    from: String,
    to: String,
    type_sha256: String,
    from_declaration: Uuid,
    to_declaration: Uuid,
    verification: Uuid,
    at: DateTime<Utc>,
}

struct Projects {
    mathlib: Uuid,
    oma: Uuid,
    examples: Uuid,
    native: Uuid,
    broken: Uuid,
    renames: Uuid,
}

fn kernels_all(versions: &str, base: f64) -> Value {
    json!([
        {"name": "Lean default", "version": versions, "verdict": "accepted", "seconds": base * 0.9},
        {"name": "Lean paranoid", "version": versions, "verdict": "accepted", "seconds": base * 1.6},
        {"name": "nanoda", "version": "0.4.17", "verdict": "accepted", "seconds": base * 0.8},
        {"name": "lean4lean", "version": versions, "verdict": "accepted", "seconds": base * 2.4},
        {"name": "con-leche", "version": versions, "verdict": "accepted", "seconds": base * 2.9},
        {"name": "con-ron", "version": versions, "verdict": "accepted", "seconds": base * 1.9}
    ])
}

fn fixture_step(
    key: &str,
    name: &str,
    seconds: f64,
    at: DateTime<Utc>,
    exit: i64,
    outputs: Value,
) -> Value {
    json!({
        "key": key, "name": name, "status": if exit == 0 {"passed"} else {"failed"},
        "started_at": at.to_rfc3339(), "finished_at": (at + Duration::milliseconds((seconds * 1000.0) as i64)).to_rfc3339(),
        "seconds": seconds, "exit_code": exit,
        "image_digest": format!("sha256:{}", fake_hash(&["image", key])),
        "outputs": outputs,
        "log": {"text": format!("{FIXTURE_NOTE}\nNo command ran for this step, so there is no output to show.\n"), "truncated": false}
    })
}

/// Where the repository keeps a pair's statement: the module its proof imports, as a path.
fn statement_path(r: &Value) -> Option<String> {
    let module = r["attestation"]["subject"]["target_module"]
        .as_str()
        .or_else(|| r["imports"].get(0).and_then(|i| i.as_str()))?;
    Some(format!("{}.lean", module.replace('.', "/")))
}

impl Writer {
    async fn sources(&mut self) -> anyhow::Result<()> {
        let rows: &[(&str, &str, &str, &str, &str, &str)] = &[
            (
                "mathlib",
                "Mathlib",
                "library",
                "https://github.com/leanprover-community/mathlib4",
                "Apache-2.0",
                "The community library of mathematics for Lean 4. QED verifies each release tag.",
            ),
            (
                "open-math-agents",
                "open-math-agents",
                "repository",
                PAIRS_REPO,
                "Apache-2.0 (Lean files); problem texts from OEIS, MathOverflow and Mathematics Stack Exchange are CC BY-SA 4.0",
                "A Lean repository of problem statements and proofs of them. QED checks each proof file against its statement file as a pair.",
            ),
            (
                "physlib",
                "Physlib",
                "library",
                "https://github.com/leanprover-community/physlib",
                "Apache-2.0",
                "A Lean 4 library of results in physics.",
            ),
            (
                "cslib",
                "CSLib",
                "library",
                "https://github.com/leanprover/cslib",
                "Apache-2.0",
                "A Lean 4 library of results in computer science.",
            ),
            (
                "submissions",
                "Direct submissions",
                "submissions",
                "",
                "",
                "Repositories and challenge-solution pairs sent to QED through the site, the API or MCP.",
            ),
        ];
        for (id, name, kind, url, lic, desc) in rows {
            sqlx::query("insert into sources (id, name, kind, url, licence, description, config) values ($1,$2,$3,nullif($4,''),nullif($5,''),$6,$7)")
                .bind(id).bind(name).bind(kind).bind(url).bind(lic).bind(desc)
                .bind(json!({"fixture": true}))
                .execute(&mut *self.tx).await?;
        }
        Ok(())
    }

    async fn environments(&mut self) -> anyhow::Result<()> {
        let k436 = json!([
            {"name": "Lean default", "version": "4.36.0"}, {"name": "Lean paranoid", "version": "4.36.0"},
            {"name": "nanoda", "version": "0.4.17"}, {"name": "lean4lean", "version": "4.36.0"},
            {"name": "con-leche", "version": "4.36.0"}, {"name": "con-ron", "version": "4.36.0"}
        ]);
        let envs = [
            (
                "v4.36.0-54500a67",
                "leanprover/lean4:v4.36.0",
                json!({
                "mathlib": MATHLIB_NEW, "Physlib": "7d983883c51c3b2519026b9fff4a1d9d6bc44ad2", "cslib": "22b39634cb3dc80d829683ad1f65c5680b722309",
                "batteries": "b4b25a3886a16daacaf6615c2eea7170a6e8f458", "aesop": "66ff77cf0c4c898799e4b94d14db55f7a02d0c5a",
                "Qq": "ff055a2fcc835935e0ae607339b455a5f5896b4b", "plausible": "054b228ce0ac61d767c6e71ba73a24728f191b72"}),
                k436.clone(),
            ),
            (
                "v4.36.0-ca45ccf8",
                "leanprover/lean4:v4.36.0",
                json!({}),
                k436.clone(),
            ),
            (
                "v4.33.1-0df444a3",
                "leanprover/lean4:v4.33.1",
                json!({
                "mathlib": MATHLIB_OLD, "batteries": "4488d40d070b9700d4d5a6aa342f0d40c31b2a2d", "aesop": "3448c0bcc5ce01b2d1546e483ec3620e32df3d0e",
                "Qq": "92c15be17b7caf78c2ad767ec40f89052d908d81", "plausible": "b7eb3304aeae834b12dda98993a37f6a41f6f0bb"}),
                json!([{"name": "Lean default", "version": "4.33.1"}, {"name": "Lean paranoid", "version": "4.33.1"}, {"name": "nanoda", "version": "0.4.15"}, {"name": "lean4lean", "version": "4.33.1"}]),
            ),
        ];
        for (id, tc, pk, k) in envs {
            sqlx::query("insert into environments (id, toolchain, packages, image_digest, kernels, created_at) values ($1,$2,$3,$4,$5,$6)")
                .bind(id).bind(tc).bind(pk).bind(format!("sha256:{}", fake_hash(&["env", id])))
                .bind(k).bind(t("2026-11-10T09:00:00Z"))
                .execute(&mut *self.tx).await?;
        }
        Ok(())
    }

    async fn projects(&mut self) -> anyhow::Result<Projects> {
        #[allow(clippy::too_many_arguments)]
        async fn p(
            tx: &mut Transaction<'static, Postgres>,
            slug: &str,
            src: &str,
            name: &str,
            repo: Option<&str>,
            home: Option<&str>,
            lic: &str,
            desc: &str,
            fields: &[&str],
        ) -> anyhow::Result<Uuid> {
            // Keyed like the worker keys a repository, so a submission of the same repository
            // joins the fixture's project.
            let key = repo
                .map(qed_core::project::RepoId::parse)
                .transpose()?
                .map(|r| r.key().to_string());
            let id: Uuid = sqlx::query_scalar("insert into projects (slug, source_id, name, repo_url, homepage, licence, description, fields, repo_key) values ($1,$2,$3,$4,$5,$6,$7,$8,$9) returning id")
                .bind(slug).bind(src).bind(name).bind(repo).bind(home).bind(lic).bind(desc)
                .bind(fields.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .bind(key)
                .fetch_one(&mut **tx).await?;
            Ok(id)
        }
        let tx = &mut self.tx;
        Ok(Projects {
            mathlib: p(tx, "mathlib", "mathlib", "Mathlib", Some("https://github.com/leanprover-community/mathlib4"), Some("https://leanprover-community.github.io"), "Apache-2.0", "The community library of mathematics for Lean 4.", &["mathematics"]).await?,
            oma: p(tx, "open-math-agents", "open-math-agents", "open-math-agents", Some(PAIRS_REPO), None, "Apache-2.0", "Lean statements of problems and proofs of them. Each proof is checked as a pair: the repository's statement file and its proof file.", &["mathematics"]).await?,
            examples: p(tx, "qed-dev-examples", "submissions", "QED development examples", None, None, "Apache-2.0", "A small core-Lean project used as a development fixture. Its run was made locally with Lean 4.36.0 and its six kernels.", &["mathematics/arithmetic"]).await?,
            native: p(tx, "qed-dev-native", "submissions", "QED native_decide example", None, None, "Apache-2.0", "A one-theorem fixture proved with native_decide, which adds the axiom Lean.ofReduceBool.", &["computer-science"]).await?,
            broken: p(tx, "qed-dev-broken", "submissions", "QED failing example", None, None, "Apache-2.0", "A fixture whose build fails, to show a failed run.", &["mathematics/arithmetic"]).await?,
            renames: p(tx, "qed-dev-renames", "submissions", "QED renames example", None, None, "Apache-2.0", "A fixture verified at two commits: a deprecated alias, two renames and a changed statement, to show how QED's addresses follow them.", &["mathematics/arithmetic"]).await?,
        })
    }

    async fn build(
        &mut self,
        project: Uuid,
        commit: &str,
        env: &str,
        tc: &str,
        at: DateTime<Utc>,
    ) -> anyhow::Result<Uuid> {
        Ok(sqlx::query_scalar("insert into builds (project_id, commit, environment_id, toolchain, manifest_sha256, created_at) values ($1,$2,$3,$4,$5,$6)
             on conflict (project_id, commit, toolchain) do update set environment_id = excluded.environment_id returning id")
            .bind(project).bind(commit).bind(env).bind(tc).bind(fake_hash(&["manifest", commit])).bind(at)
            .fetch_one(&mut *self.tx).await?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn verification(
        &mut self,
        candidate: Option<Uuid>,
        build: Option<Uuid>,
        env: &str,
        started: DateTime<Utc>,
        finished: DateTime<Utc>,
        result: &str,
        reason: Option<&str>,
        kernels: Value,
        stats: Value,
        mut att: Value,
    ) -> anyhow::Result<Uuid> {
        let h = seal(&mut att);
        let id: Uuid = sqlx::query_scalar(
            "insert into verifications (candidate_id, build_id, environment_id, verifier_version, started_at, finished_at, result, reason, kernels, stats, attestation, attestation_sha256, created_at)
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$6) returning id")
            .bind(candidate).bind(build).bind(env).bind(VERIFIER).bind(started).bind(finished).bind(result).bind(reason)
            .bind(kernels).bind(stats).bind(&att).bind(&h)
            .fetch_one(&mut *self.tx).await?;
        self.runs.push((finished, id, h));
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn declaration(
        &mut self,
        verification: Uuid,
        name: &str,
        module: Option<&str>,
        line: Option<i64>,
        type_text: &str,
        axioms: &[String],
        doc: Option<&str>,
        uses: &[String],
    ) -> anyhow::Result<Uuid> {
        Ok(sqlx::query_scalar(
            "insert into declarations (verification_id, name, kind, module, file, line, type_text, type_sha256, value_sha256, axioms, docstring, uses)
             values ($1,$2,'theorem',$3,$4,$5,$6,$7,$8,$9,$10,$11) returning id")
            .bind(verification).bind(name).bind(module)
            .bind(module.map(crate::util::module_file)).bind(line.map(|l| l as i32)).bind(type_text)
            .bind(sha256_hex(format!("type\n{type_text}").as_bytes())).bind(fake_hash(&["value", name]))
            .bind(axioms).bind(doc).bind(uses)
            .fetch_one(&mut *self.tx).await?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn theorem(
        &mut self,
        project: Uuid,
        project_slug: &str,
        name: &str,
        title: Option<&str>,
        fields: &[String],
        decl: Uuid,
        verification: Uuid,
        status: &str,
        first: Option<DateTime<Utc>>,
        last: Option<DateTime<Utc>>,
        doc: Option<&str>,
        type_text: &str,
    ) -> anyhow::Result<()> {
        let sql = format!(
            "insert into theorems (project_id, name, slug, title, fields, latest_declaration_id, latest_verification_id, status, first_verified_at, last_verified_at, search)
             values ($5,$6,$7,$8,$9,$10,$11,$12,$13,$14, {SEARCH_VECTOR_SQL})"
        );
        sqlx::query(&sql)
            .bind(format!("{} {}", words(name), name))
            .bind(title)
            .bind(doc)
            .bind(type_text)
            .bind(project)
            .bind(name)
            .bind(format!("{project_slug}/{name}"))
            .bind(title)
            .bind(fields)
            .bind(decl)
            .bind(verification)
            .bind(status)
            .bind(first)
            .bind(last)
            .execute(&mut *self.tx)
            .await?;
        Ok(())
    }

    /// Real Mathlib theorems, verified twice: on Mathlib 0df444a3 with Lean 4.33.1 (four kernels)
    /// and on Mathlib fc4f59e5 with Lean 4.36.0 (six kernels).
    async fn mathlib(&mut self, p: &Projects) -> anyhow::Result<usize> {
        let items: Vec<Value> = serde_json::from_str(MATHLIB_JSON)?;
        let old_at = t("2026-11-18T03:12:00Z");
        let new_at = t("2026-12-01T22:40:00Z");
        let b_old = self
            .build(
                p.mathlib,
                MATHLIB_OLD,
                "v4.33.1-0df444a3",
                "leanprover/lean4:v4.33.1",
                old_at - Duration::hours(4),
            )
            .await?;
        let b_new = self
            .build(
                p.mathlib,
                MATHLIB_NEW,
                "v4.36.0-54500a67",
                "leanprover/lean4:v4.36.0",
                new_at - Duration::hours(5),
            )
            .await?;
        // A few theorems are new in the later run.
        let new_only: HashSet<usize> = (0..items.len()).filter(|i| i % 17 == 5).collect();
        let k_old = json!([
            {"name": "Lean default", "version": "4.33.1", "verdict": "accepted", "seconds": 3321.0},
            {"name": "Lean paranoid", "version": "4.33.1", "verdict": "accepted", "seconds": 6420.5},
            {"name": "nanoda", "version": "0.4.15", "verdict": "accepted", "seconds": 2875.2},
            {"name": "lean4lean", "version": "4.33.1", "verdict": "accepted", "seconds": 9512.8}
        ]);
        let mut steps_old = vec![
            fixture_step(
                "fetch",
                "Fetch source",
                38.2,
                old_at - Duration::hours(4),
                0,
                json!({"commit": MATHLIB_OLD}),
            ),
            fixture_step(
                "resolve",
                "Resolve dependencies",
                4.1,
                old_at - Duration::hours(4),
                0,
                json!({"manifest_sha256": fake_hash(&["manifest", MATHLIB_OLD])}),
            ),
            fixture_step(
                "build",
                "Build",
                1490.0,
                old_at - Duration::hours(4),
                0,
                json!({}),
            ),
            fixture_step(
                "export",
                "Export",
                812.4,
                old_at - Duration::hours(3),
                0,
                json!({"export_sha256": fake_hash(&["export", MATHLIB_OLD])}),
            ),
        ];
        for k in k_old.as_array().into_iter().flatten() {
            let n = k["name"].as_str().unwrap_or("");
            steps_old.push(fixture_step(
                &format!("kernel:{n}"),
                &format!("Kernel: {n}"),
                k["seconds"].as_f64().unwrap_or(0.0),
                old_at - Duration::hours(3),
                0,
                json!({}),
            ));
        }
        steps_old.push(fixture_step(
            "axioms",
            "Axiom check",
            61.0,
            old_at - Duration::minutes(2),
            0,
            json!({}),
        ));
        steps_old.push(fixture_step(
            "seal",
            "Seal attestation",
            0.2,
            old_at,
            0,
            json!({}),
        ));
        let att_old = json!({
            "schema": "qed.attestation/dev-fixture", "fixture": true, "note": FIXTURE_NOTE,
            "subject": {"kind": "build", "project": "mathlib", "repo": "https://github.com/leanprover-community/mathlib4", "commit": MATHLIB_OLD},
            "environment": {"id": "v4.33.1-0df444a3", "toolchain": "leanprover/lean4:v4.33.1", "mathlib": MATHLIB_OLD},
            "claim": {"result": "pass", "theorems": items.len() - new_only.len()},
            "hashes": {"commit": MATHLIB_OLD, "export_sha256": fake_hash(&["export", MATHLIB_OLD])},
            "steps": steps_old
        });
        let v_old = self
            .verification(
                None,
                Some(b_old),
                "v4.33.1-0df444a3",
                old_at - Duration::hours(4),
                old_at,
                "pass",
                None,
                k_old,
                json!({"declarations": items.len() - new_only.len(), "wall_seconds": 14400}),
                att_old,
            )
            .await?;
        let kn = kernels_all("4.36.0", 3400.0);
        let mut steps_new = vec![
            fixture_step(
                "fetch",
                "Fetch source",
                41.0,
                new_at - Duration::hours(5),
                0,
                // The package name the engine reads from Mathlib's lakefile.lean (`package mathlib`).
                // The older run has none, as a run made before QED recorded it.
                json!({"commit": MATHLIB_NEW, "lake_package": "mathlib"}),
            ),
            fixture_step(
                "resolve",
                "Resolve dependencies",
                3.6,
                new_at - Duration::hours(5),
                0,
                json!({"manifest_sha256": fake_hash(&["manifest", MATHLIB_NEW])}),
            ),
            fixture_step(
                "build",
                "Build",
                1562.0,
                new_at - Duration::hours(5),
                0,
                json!({}),
            ),
            fixture_step(
                "export",
                "Export",
                841.0,
                new_at - Duration::hours(4),
                0,
                json!({"export_sha256": fake_hash(&["export", MATHLIB_NEW])}),
            ),
        ];
        for k in kn.as_array().into_iter().flatten() {
            let n = k["name"].as_str().unwrap_or("");
            steps_new.push(fixture_step(
                &format!("kernel:{n}"),
                &format!("Kernel: {n}"),
                k["seconds"].as_f64().unwrap_or(0.0),
                new_at - Duration::hours(4),
                0,
                json!({}),
            ));
        }
        steps_new.push(fixture_step(
            "axioms",
            "Axiom check",
            64.0,
            new_at - Duration::minutes(2),
            0,
            json!({}),
        ));
        steps_new.push(fixture_step(
            "seal",
            "Seal attestation",
            0.2,
            new_at,
            0,
            json!({}),
        ));
        let att_new = json!({
            "schema": "qed.attestation/dev-fixture", "fixture": true, "note": FIXTURE_NOTE,
            "subject": {"kind": "build", "project": "mathlib", "repo": "https://github.com/leanprover-community/mathlib4", "commit": MATHLIB_NEW},
            "environment": {"id": "v4.36.0-54500a67", "toolchain": "leanprover/lean4:v4.36.0", "mathlib": MATHLIB_NEW},
            "claim": {"result": "pass", "theorems": items.len()},
            "hashes": {"commit": MATHLIB_NEW, "export_sha256": fake_hash(&["export", MATHLIB_NEW])},
            "steps": steps_new
        });
        let v_new = self
            .verification(
                None,
                Some(b_new),
                "v4.36.0-54500a67",
                new_at - Duration::hours(5),
                new_at,
                "pass",
                None,
                kn,
                json!({"declarations": items.len(), "wall_seconds": 18000}),
                att_new,
            )
            .await?;
        let mut n = 0;
        for (i, it) in items.iter().enumerate() {
            let name = it["name"].as_str().unwrap_or_default();
            let sig = it["signature"].as_str().unwrap_or_default();
            let type_text = match it["type"].as_str() {
                Some(ty) => engine_form(ty),
                None => engine_form(sig.strip_prefix(name).map(str::trim).unwrap_or(sig)),
            };
            let module = it["module"].as_str();
            let line = it["line"].as_i64();
            let doc = it["docstring"].as_str().map(|d| d.trim());
            let axioms: Vec<String> = it["axioms"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let uses: Vec<String> = it["uses"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let fields: Vec<String> = module
                .and_then(field_for_module)
                .map(|f| vec![f.to_string()])
                .unwrap_or_default();
            if !new_only.contains(&i) {
                self.declaration(v_old, name, module, line, &type_text, &axioms, doc, &uses)
                    .await?;
            }
            let d = self
                .declaration(v_new, name, module, line, &type_text, &axioms, doc, &uses)
                .await?;
            let first = if new_only.contains(&i) {
                new_at
            } else {
                old_at
            };
            self.theorem(
                p.mathlib,
                "mathlib",
                name,
                None,
                &fields,
                d,
                v_new,
                "verified",
                Some(first),
                Some(new_at),
                doc,
                &type_text,
            )
            .await?;
            n += 1;
        }
        Ok(n)
    }

    /// A project verified at two commits, as `qed_core::db::record` and `db::renames` would
    /// record them: at the later commit `Renames.add_zero'` (a deprecated alias) and
    /// `Renames.zero_add_old` are gone and their types continue as `Renames.add_zero` and
    /// `Renames.zero_add`; `Renames.two_eq` states something else; `Renames.mul_one'` is a
    /// deprecated alias that is still there.
    async fn renames(&mut self, p: &Projects) -> anyhow::Result<usize> {
        let old_at = t("2026-11-20T10:00:00Z");
        let new_at = t("2026-11-28T10:00:00Z");
        let env = "v4.36.0-ca45ccf8";
        let tc = "leanprover/lean4:v4.36.0";
        let commits = [
            ("6f1c2a9e4b7d3c8a0e5f1b2c3d4e5f6a7b8c9d0e", old_at),
            ("a83d1f07c2e94b6d5f0a1b2c3d4e5f6a7b8c9d0f", new_at),
        ];
        let mut runs = Vec::new();
        let mut earlier: Vec<&str> = Vec::new();
        for (commit, at) in commits {
            let b = self
                .build(p.renames, commit, env, tc, at - Duration::minutes(20))
                .await?;
            let kernels = kernels_all("4.36.0", 2.0);
            // The fetch step records which earlier commits this one descends from: the evidence a
            // rename needs.
            let fetched = if earlier.is_empty() {
                json!({"commit": commit})
            } else {
                json!({"commit": commit, "ancestry_checked": earlier, "descends_from": earlier})
            };
            earlier.push(commit);
            let mut steps = vec![
                fixture_step(
                    "fetch",
                    "Fetch source",
                    1.2,
                    at - Duration::minutes(20),
                    0,
                    fetched,
                ),
                fixture_step(
                    "build",
                    "Build",
                    14.0,
                    at - Duration::minutes(19),
                    0,
                    json!({}),
                ),
                fixture_step(
                    "export",
                    "Export",
                    3.1,
                    at - Duration::minutes(18),
                    0,
                    json!({}),
                ),
            ];
            for k in kernels.as_array().into_iter().flatten() {
                let n = k["name"].as_str().unwrap_or("");
                steps.push(fixture_step(
                    &format!("kernel:{n}"),
                    &format!("Kernel: {n}"),
                    k["seconds"].as_f64().unwrap_or(0.0),
                    at - Duration::minutes(17),
                    0,
                    json!({}),
                ));
            }
            steps.push(fixture_step(
                "seal",
                "Seal attestation",
                0.2,
                at,
                0,
                json!({}),
            ));
            let att = json!({
                "schema": "qed.attestation/dev-fixture", "fixture": true, "note": FIXTURE_NOTE,
                "subject": {"kind": "build", "project": "qed-dev-renames", "commit": commit},
                "environment": {"id": env, "toolchain": tc},
                "claim": {"result": "pass"},
                "steps": steps
            });
            let v = self
                .verification(
                    None,
                    Some(b),
                    env,
                    at - Duration::minutes(20),
                    at,
                    "pass",
                    None,
                    kernels,
                    json!({"declarations": 5}),
                    att,
                )
                .await?;
            runs.push(v);
        }
        let (v_old, v_new) = (runs[0], runs[1]);
        let dep = |to: &str, since: &str| Some((to.to_string(), since.to_string()));
        // (run, name, statement, deprecated for: the replacement and since)
        type Row<'a> = (Uuid, &'a str, &'a str, Option<(String, String)>);
        let rows: Vec<Row> = vec![
            (v_old, "Renames.add_zero", "∀ (n : Nat), n + 0 = n", None),
            (
                v_old,
                "Renames.add_zero'",
                "∀ (n : Nat), n + 0 = n",
                dep("Renames.add_zero", "2026-11-01"),
            ),
            (
                v_old,
                "Renames.zero_add_old",
                "∀ (n : Nat), 0 + n = n",
                None,
            ),
            (v_old, "Renames.two_eq", "2 = 1 + 1", None),
            (v_old, "Renames.mul_one", "∀ (n : Nat), n * 1 = n", None),
            (v_new, "Renames.add_zero", "∀ (n : Nat), n + 0 = n", None),
            (v_new, "Renames.zero_add", "∀ (n : Nat), 0 + n = n", None),
            (v_new, "Renames.two_eq", "2 = 0 + 2", None),
            (v_new, "Renames.mul_one", "∀ (n : Nat), n * 1 = n", None),
            (
                v_new,
                "Renames.mul_one'",
                "∀ (n : Nat), n * 1 = n",
                dep("Renames.mul_one", "2026-11-25"),
            ),
        ];
        let mut ids: HashMap<(Uuid, &str), Uuid> = HashMap::new();
        for (i, (v, name, ty, deprecated)) in rows.iter().enumerate() {
            let id: Uuid = sqlx::query_scalar(
                "insert into declarations (verification_id, name, kind, module, file, line, type_text, type_sha256,
                                           statement_sha256, value_sha256, axioms, docstring, uses, deprecated,
                                           deprecated_since, deprecated_replacement, listing)
                 values ($1, $2, 'theorem', 'Renames', 'Renames.lean', $3, $4, $5, $6, $7, '{}', null, '{}', $8, $9, $10,
                         'verified')
                 returning id",
            )
            .bind(v)
            .bind(name)
            .bind(i as i32 + 3)
            .bind(ty)
            .bind(sha256_hex(format!("type\n{ty}").as_bytes()))
            .bind(sha256_hex(format!("statement\n{ty}").as_bytes()))
            .bind(fake_hash(&["value", name]))
            .bind(deprecated.is_some())
            .bind(deprecated.as_ref().map(|d| d.1.clone()))
            .bind(deprecated.as_ref().map(|d| d.0.clone()))
            .fetch_one(&mut *self.tx)
            .await?;
            ids.insert((*v, name), id);
        }
        let fields = vec!["mathematics/arithmetic".to_string()];
        // Listed at the later commit.
        let mut n = 0;
        for (name, ty, first) in [
            ("Renames.add_zero", "∀ (n : Nat), n + 0 = n", old_at),
            ("Renames.zero_add", "∀ (n : Nat), 0 + n = n", new_at),
            ("Renames.two_eq", "2 = 0 + 2", old_at),
            ("Renames.mul_one", "∀ (n : Nat), n * 1 = n", old_at),
            ("Renames.mul_one'", "∀ (n : Nat), n * 1 = n", new_at),
        ] {
            let d = ids[&(v_new, name)];
            self.theorem(
                p.renames,
                "qed-dev-renames",
                name,
                None,
                &fields,
                d,
                v_new,
                "verified",
                Some(first),
                Some(new_at),
                None,
                ty,
            )
            .await?;
            n += 1;
        }
        // Renamed at the later commit: they rest on its run, with the declaration they last had.
        for (from, to, ty) in [
            (
                "Renames.add_zero'",
                "Renames.add_zero",
                "∀ (n : Nat), n + 0 = n",
            ),
            (
                "Renames.zero_add_old",
                "Renames.zero_add",
                "∀ (n : Nat), 0 + n = n",
            ),
        ] {
            let d = ids[&(v_old, from)];
            self.theorem(
                p.renames,
                "qed-dev-renames",
                from,
                None,
                &fields,
                d,
                v_new,
                "renamed",
                Some(old_at),
                Some(old_at),
                None,
                ty,
            )
            .await?;
            self.renames.push(RenameFixture {
                project: p.renames,
                from: from.to_string(),
                to: to.to_string(),
                type_sha256: sha256_hex(format!("type\n{ty}").as_bytes()),
                from_declaration: d,
                to_declaration: ids[&(v_new, to)],
                verification: v_new,
                at: new_at,
            });
        }
        sqlx::query(
            "update theorems t set statement_sha256 = d.statement_sha256
             from declarations d where d.id = t.latest_declaration_id and t.project_id = $1",
        )
        .bind(p.renames)
        .execute(&mut *self.tx)
        .await?;
        Ok(n)
    }

    /// The three runs with real logs.
    async fn genuine_runs(&mut self, p: &Projects) -> anyhow::Result<usize> {
        let mut n = 0;
        let ex: Value = serde_json::from_str(RUN_EXAMPLES)?;
        n += self
            .genuine(
                p.examples,
                "qed-dev-examples",
                &ex,
                "QedExamples.Basic",
                &[
                    (
                        "QedExamples.add_comm'",
                        "∀ (m n : Nat), m + n = n + m",
                        "Addition of natural numbers is commutative.",
                    ),
                    (
                        "QedExamples.two_mul_triangle",
                        "∀ (n : Nat), 2 * QedExamples.triangle n = n * (n + 1)",
                        "Gauss's formula: twice the `n`-th triangular number is `n * (n + 1)`.",
                    ),
                    (
                        "QedExamples.reverse_reverse'",
                        "∀ {α : Type} (l : List α), List.reverse (List.reverse l) = l",
                        "Reversing a list twice gives the list back.",
                    ),
                    (
                        "QedExamples.length_append'",
                        "∀ {α : Type} (l₁ l₂ : List α), List.length (l₁ ++ l₂) = List.length l₁ + List.length l₂",
                        "The length of an appended list is the sum of the lengths.",
                    ),
                    (
                        "QedExamples.no_largest_nat",
                        "¬∃ m, ∀ (n : Nat), n ≤ m",
                        "There is no largest natural number.",
                    ),
                    (
                        "QedExamples.even_or_odd",
                        "∀ (n : Nat), ∃ k, n = 2 * k ∨ n = 2 * k + 1",
                        "Every natural number is even or odd.",
                    ),
                    (
                        "QedExamples.two_pow_ten",
                        "2 ^ 10 = 1024",
                        "`2 ^ 10 = 1024`, checked by the kernel's evaluator.",
                    ),
                ],
                t("2026-12-02T09:30:00Z"),
                true,
            )
            .await?;
        let naf: Value = serde_json::from_str(RUN_NATIVE_FAULT)?;
        self.genuine(
            p.native,
            "qed-dev-native",
            &naf,
            "QedNative.Basic",
            &[(
                "QedNative.fib_thirty",
                "QedNative.fib 30 = 832040",
                "`fib 30 = 832040`, proved by running compiled code (`native_decide`).",
            )],
            t("2026-12-02T09:20:00Z"),
            false,
        )
        .await?;
        let na: Value = serde_json::from_str(RUN_NATIVE)?;
        n += self
            .genuine(
                p.native,
                "qed-dev-native",
                &na,
                "QedNative.Basic",
                &[(
                    "QedNative.fib_thirty",
                    "QedNative.fib 30 = 832040",
                    "`fib 30 = 832040`, proved by running compiled code (`native_decide`).",
                )],
                t("2026-12-02T09:45:00Z"),
                true,
            )
            .await?;
        let br: Value = serde_json::from_str(RUN_BROKEN)?;
        n += self
            .genuine(
                p.broken,
                "qed-dev-broken",
                &br,
                "QedBroken.Basic",
                &[(
                    "QedBroken.lt_double",
                    "∀ (n : Nat), n < 2 * n",
                    "A claimed bound that does not hold for `n = 0`.",
                )],
                t("2026-12-02T10:05:00Z"),
                true,
            )
            .await?;
        Ok(n)
    }

    /// One run from a recorded pipeline. Times are moved to `at`, durations and output kept.
    #[allow(clippy::too_many_arguments)]
    async fn genuine(
        &mut self,
        project: Uuid,
        slug: &str,
        run: &Value,
        module: &str,
        theorems: &[(&str, &str, &str)],
        at: DateTime<Utc>,
        list: bool,
    ) -> anyhow::Result<usize> {
        let commit = run["commit"].as_str().unwrap_or_default().to_string();
        let steps_in = run["steps"].as_array().cloned().unwrap_or_default();
        let mut steps = Vec::new();
        let mut clock = at;
        let mut kernels = Vec::new();
        let mut hashes = serde_json::Map::new();
        let mut axioms_by_thm: HashMap<String, Vec<String>> = HashMap::new();
        let mut failed = false;
        let mut no_verdict = false;
        let mut unsupported = false;
        for s in &steps_in {
            let key = s["key"].as_str().unwrap_or_default();
            let secs = s["seconds"].as_f64().unwrap_or(0.0);
            let exit = s["exit_code"].as_i64().unwrap_or(-1);
            let log = s["log"].as_str().unwrap_or_default();
            let mut status = if exit == 0 { "passed" } else { "failed" };
            if let Some(kname) = key.strip_prefix("kernel:") {
                let verdict = match exit {
                    0 => "accepted",
                    1 if !log.contains("incompatible header") && !log.contains("bwrap:") => {
                        "rejected"
                    }
                    2 if kname.starts_with("con-") => "unsupported",
                    _ => "cannot_run",
                };
                if verdict == "unsupported" {
                    status = "skipped";
                    unsupported = true;
                } else if verdict != "accepted" && verdict != "rejected" {
                    status = "no_verdict";
                    no_verdict = true;
                } else if verdict == "rejected" {
                    failed = true;
                }
                kernels.push(json!({"name": kname, "version": if kname == "nanoda" {"0.4.17"} else {"4.36.0"}, "verdict": verdict, "seconds": secs}));
            } else if exit != 0 {
                failed = true;
            }
            if key == "axioms" {
                for line in log.lines() {
                    if let Some(rest) = line.strip_prefix('\'')
                        && let Some((name, tail)) = rest.split_once("' ")
                    {
                        let axs: Vec<String> = tail
                            .split_once('[')
                            .map(|(_, a)| {
                                a.trim_end_matches(']')
                                    .split(',')
                                    .map(|x| x.trim().to_string())
                                    .filter(|x| !x.is_empty())
                                    .collect()
                            })
                            .unwrap_or_default();
                        axioms_by_thm.insert(name.to_string(), axs);
                    }
                }
            }
            if let Some(o) = s.get("outputs").and_then(|o| o.as_object()) {
                for (k, v) in o {
                    hashes.insert(k.clone(), v.clone());
                }
            }
            let digest = format!("sha256:{}", fake_hash(&["image", "v4.36.0-ca45ccf8", key]));
            steps.push(json!({
                "key": key, "name": s["name"], "status": status, "command": s["command"],
                "started_at": clock.to_rfc3339(), "finished_at": (clock + Duration::milliseconds((secs * 1000.0) as i64)).to_rfc3339(),
                "seconds": secs, "exit_code": exit, "image_digest": digest,
                "outputs": s.get("outputs").cloned().unwrap_or(json!({})),
                "log": {"text": log, "truncated": false, "bytes": log.len(), "sha256": sha256_hex(log.as_bytes())}
            }));
            clock += Duration::milliseconds((secs * 1000.0) as i64 + 400);
        }
        let ran_kernels = !kernels.is_empty();
        let mut conditional = false;
        for axs in axioms_by_thm.values() {
            if axs.iter().any(|a| !qed_core::read::is_standard_axiom(a)) {
                conditional = true;
            }
        }
        // A kernel that declines a non-standard axiom is allowed for a conditional theorem; a
        // kernel that could not run makes the whole run a fault.
        let result = if failed {
            "fail"
        } else if no_verdict || (unsupported && !conditional) {
            "fault"
        } else {
            "pass"
        };
        let reason = if failed {
            Some(if ran_kernels {
                "a kernel rejected a declaration".to_string()
            } else {
                "the build failed: Lean reported an error in QedBroken/Basic.lean".to_string()
            })
        } else if no_verdict {
            Some("nanoda stopped without a verdict on the axiom that native_decide adds, so the run has no verdict".to_string())
        } else {
            None
        };
        steps.push(json!({
            "key": "seal", "name": "Seal attestation", "status": "passed", "started_at": clock.to_rfc3339(), "finished_at": clock.to_rfc3339(),
            "seconds": 0.05, "exit_code": 0,
            "log": {"text": "Wrote the attestation and its SHA-256, then appended it to the log.\n", "truncated": false}
        }));
        let finished = clock;
        let env = "v4.36.0-ca45ccf8";
        let build = self
            .build(project, &commit, env, "leanprover/lean4:v4.36.0", at)
            .await?;
        let att = json!({
            "schema": "qed.attestation/dev-fixture", "fixture": true,
            "note": "Development fixture. The steps of this run were executed locally with Lean 4.36.0 and its bundled kernels; their logs are kept verbatim. Times are moved, durations are as measured.",
            "subject": {"kind": "build", "project": slug, "commit": commit, "module": module},
            "environment": {"id": env, "toolchain": "leanprover/lean4:v4.36.0"},
            "claim": {"result": result, "axioms": axioms_by_thm},
            "hashes": Value::Object(hashes),
            "steps": steps
        });
        let kernels_v = Value::Array(kernels);
        let v = self
            .verification(
                None,
                Some(build),
                env,
                at,
                finished,
                result,
                reason.as_deref(),
                kernels_v,
                json!({"declarations": theorems.len()}),
                att,
            )
            .await?;
        let mut n = 0;
        for (name, ty, doc) in theorems {
            let axs = axioms_by_thm.get(*name).cloned().unwrap_or_default();
            let fields: Vec<String> = vec![if slug == "qed-dev-native" {
                "computer-science".into()
            } else {
                "mathematics/arithmetic".into()
            }];
            if !list {
                self.declaration(v, name, Some(module), None, ty, &axs, Some(doc), &[])
                    .await?;
                continue;
            }
            if result != "pass" {
                // A failed or faulted run lists nothing; the theorem is recorded as not listed.
                let status = if result == "fail" {
                    "failed"
                } else {
                    "pending"
                };
                let d = self
                    .declaration(v, name, Some(module), None, ty, &axs, Some(doc), &[])
                    .await?;
                self.theorem(
                    project,
                    slug,
                    name,
                    None,
                    &fields,
                    d,
                    v,
                    status,
                    None,
                    None,
                    Some(doc),
                    ty,
                )
                .await?;
                continue;
            }
            let d = self
                .declaration(v, name, Some(module), None, ty, &axs, Some(doc), &[])
                .await?;
            let status = if axs.iter().any(|a| !qed_core::read::is_standard_axiom(a)) {
                "conditional"
            } else {
                "verified"
            };
            self.theorem(
                project,
                slug,
                name,
                None,
                &fields,
                d,
                v,
                status,
                Some(finished),
                Some(finished),
                Some(doc),
                ty,
            )
            .await?;
            n += 1;
        }
        Ok(n)
    }

    /// The repository's proofs: every proof as a pending pair, and the attested ones verified.
    async fn repository_pairs(
        &mut self,
        p: &Projects,
        data: &Value,
    ) -> anyhow::Result<(usize, usize)> {
        let rows = data["rows"].as_array().cloned().unwrap_or_default();
        let commit = data["commit"].as_str().unwrap_or_default().to_string();
        let mut ext = Vec::new();
        let mut payloads = Vec::new();
        let mut states = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            let key = r["key"].as_str().unwrap_or_default();
            ext.push(key.to_string());
            let state = if r["attestation"].is_object() {
                "verified"
            } else if i % 97 == 3 {
                "queued"
            } else if i % 211 == 7 {
                "running"
            } else {
                "new"
            };
            states.push(state.to_string());
            // The candidate's spec as the engine's catalogue ingest writes it
            // (qed_verify::spec::PairSpec): where the files are kept, without their text.
            let target_module = r["attestation"]["subject"]["target_module"]
                .as_str()
                .or_else(|| r["imports"].get(0).and_then(|i| i.as_str()))
                .unwrap_or_default();
            payloads.push(json!({
                "fixture": true,
                "spec": {"kind": "pair", "source": "open-math-agents", "external_id": key,
                         "origin": {"repo": PAIRS_REPO, "commit": commit},
                         "challenge": [{"module": target_module, "path": statement_path(r), "text": ""}],
                         "solution": {"module": "QedSolution", "path": format!("proofs/{}.lean", r["problem"].as_str().unwrap_or_default()), "text": ""},
                         "target": r["attestation"]["subject"]["target"], "target_module": target_module},
                "problem": r["problem"], "title": r["title"], "polarity": r["polarity"],
                "credit": {"solver": r["solver"], "agent": r["agent"], "model": r["model"]},
                "statement": r["statement"], "statement_sha256": r["statement_sha256"], "proof_sha256": r["proof_sha256"],
                "imports": r["imports"], "source": r["source"], "fields": r["fields"], "url": r["url"]
            }));
        }
        let ids: Vec<(Uuid, String)> = sqlx::query_as(
            "insert into candidates (source_id, external_id, kind, project_id, payload, state, created_at, updated_at)
             select 'open-math-agents', e, 'pair', $1, p, s, $5, $5 from unnest($2::text[], $3::jsonb[], $4::text[]) as x(e, p, s)
             returning id, external_id")
            .bind(p.oma).bind(&ext).bind(&payloads).bind(&states).bind(t("2026-11-29T12:41:00Z"))
            .fetch_all(&mut *self.tx).await?;
        let by_ext: HashMap<String, Uuid> = ids.into_iter().map(|(i, e)| (e, i)).collect();
        let mut theorems = 0;
        let mut at = t("2026-12-02T10:15:28Z");
        for r in &rows {
            let Some(a) = r["attestation"].as_object() else {
                continue;
            };
            // Steps of reductions state a hypothesis as a definition; the fixtures list only
            // proofs of a problem's main statement.
            if !a
                .get("subject")
                .and_then(|x| x["target"].as_str())
                .unwrap_or("")
                .ends_with(".main")
            {
                continue;
            }
            let key = r["key"].as_str().unwrap_or_default();
            let cand = by_ext.get(key).copied();
            let a = Value::Object(a.clone());
            let target = a["subject"]["target"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let polarity = a["claim"]["polarity"].as_str().unwrap_or("proof");
            let stmt = r["statement"].as_str().unwrap_or_default();
            let body = stmt
                .trim_start()
                .strip_prefix("theorem main")
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| stmt.to_string());
            let body = body
                .strip_prefix(':')
                .map(|s| s.trim().to_string())
                .unwrap_or(body);
            let type_text = if polarity == "disproof" {
                engine_negation(&engine_form(&body))
            } else {
                engine_form(&body)
            };
            let axioms: Vec<String> = a["claim"]["axioms"]
                .as_array()
                .map(|x| {
                    x.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let wall = a["run"]["wall_s"].as_f64().unwrap_or(70.0);
            let started = at;
            let finished = at + Duration::milliseconds((wall * 1000.0) as i64);
            at = finished + Duration::seconds(23);
            let stages = a["run"]["stages"].as_array().cloned().unwrap_or_default();
            let stage = |name: &str| {
                stages
                    .iter()
                    .find(|s| s["stage"] == name)
                    .cloned()
                    .unwrap_or(json!({}))
            };
            let mut steps = vec![
                fixture_step(
                    "fetch",
                    "Fetch source",
                    1.4,
                    started,
                    0,
                    json!({"commit": commit}),
                ),
                fixture_step(
                    "resolve",
                    "Resolve dependencies",
                    0.6,
                    started,
                    0,
                    json!({}),
                ),
            ];
            let compile = stage("compile");
            let mut build_step = fixture_step(
                "build",
                "Build",
                compile["wall_s"].as_f64().unwrap_or(15.0),
                started,
                0,
                json!({}),
            );
            build_step["log"] = json!({"text": format!("{}\n\nThis log comes from QED's prototype verifier (qed-verify 0.2.0), which ran this pair on Lean 4.33.1 on 2 Dec 2026. The other steps of this record are fixtures.\n", a["log_tail"].as_str().unwrap_or_default()), "truncated": true, "bytes": 18400});
            build_step["peak_memory_mb"] = compile["max_rss_mb"].clone();
            build_step["cpu_seconds"] = compile["cpu_s"].clone();
            steps.push(build_step);
            steps.push(fixture_step(
                "export",
                "Export",
                9.8,
                started,
                0,
                json!({"export_sha256": fake_hash(&["export", key])}),
            ));
            for k in [
                "Lean default",
                "Lean paranoid",
                "nanoda",
                "lean4lean",
                "con-leche",
                "con-ron",
            ] {
                steps.push(fixture_step(
                    &format!("kernel:{k}"),
                    &format!("Kernel: {k}"),
                    12.0,
                    started,
                    0,
                    json!({}),
                ));
            }
            steps.push(fixture_step(
                "axioms",
                "Axiom check",
                stage("audit")["wall_s"].as_f64().unwrap_or(40.0),
                started,
                0,
                json!({}),
            ));
            steps.push(fixture_step(
                "comparator",
                "Comparator",
                21.0,
                started,
                0,
                json!({"statement_match": a["claim"]["statement_match"]}),
            ));
            steps.push(fixture_step(
                "seal",
                "Seal attestation",
                0.1,
                finished,
                0,
                json!({}),
            ));
            let att = json!({
                "schema": "qed.attestation/dev-fixture", "fixture": true, "note": FIXTURE_NOTE,
                "subject": {"kind": "pair", "source": "open-math-agents", "problem": r["problem"], "target": target,
                            "statement_sha256": r["statement_sha256"], "proof_sha256": r["proof_sha256"]},
                "environment": {"id": "v4.33.1-0df444a3", "toolchain": "leanprover/lean4:v4.33.1"},
                "claim": {"result": "pass", "polarity": polarity, "axioms": axioms, "statement_match": a["claim"]["statement_match"]},
                "hashes": {"statement_sha256": r["statement_sha256"], "proof_sha256": r["proof_sha256"], "export_sha256": fake_hash(&["export", key])},
                "prototype_attestation": a,
                "steps": steps
            });
            let v = self
                .verification(
                    cand,
                    None,
                    "v4.33.1-0df444a3",
                    started,
                    finished,
                    "pass",
                    None,
                    kernels_all("4.33.1", 12.0),
                    json!({"wall_seconds": wall}),
                    att,
                )
                .await?;
            // The engine records a disproof under the solution's theorem, which states the
            // negation, and lists it as a pair with its polarity.
            let declared = if polarity == "disproof" {
                "QED.disproof"
            } else {
                target.as_str()
            };
            let d = self
                .declaration(v, declared, None, None, &type_text, &axioms, None, &[])
                .await?;
            let fields: Vec<String> = vec![
                match r["fields"][0].as_str().unwrap_or("") {
                    "Combinatorics" => "mathematics/combinatorics",
                    "Number Theory" => "mathematics/number-theory",
                    _ => "mathematics",
                }
                .to_string(),
            ];
            let title = r["title"].as_str();
            self.theorem(
                p.oma,
                "open-math-agents",
                &target,
                title,
                &fields,
                d,
                v,
                "verified",
                Some(finished),
                Some(finished),
                None,
                &type_text,
            )
            .await?;
            sqlx::query("update theorems set kind = 'pair', polarity = $2 where slug = $1")
                .bind(format!("open-math-agents/{target}"))
                .bind(polarity)
                .execute(&mut *self.tx)
                .await?;
            theorems += 1;
        }
        // One pair whose run had no verdict: con-ron ran out of memory.
        if let Some((key, cand)) = rows
            .iter()
            .filter(|r| !r["attestation"].is_object())
            .filter_map(|r| r["key"].as_str())
            .filter_map(|k| by_ext.get(k).map(|c| (k.to_string(), *c)))
            .nth(5)
        {
            let started = t("2026-12-02T11:02:10Z");
            let finished = started + Duration::seconds(212);
            let mut kernels = kernels_all("4.33.1", 14.0);
            kernels[5] = json!({"name": "con-ron", "version": "4.33.1", "verdict": "out_of_memory", "seconds": 61.0, "reason": "the worker's memory limit (16000 MiB) killed con-ron"});
            let mut steps = vec![fixture_step("build", "Build", 41.0, started, 0, json!({}))];
            let mut s = fixture_step(
                "kernel:con-ron",
                "Kernel: con-ron",
                61.0,
                started,
                137,
                json!({}),
            );
            s["status"] = json!("no_verdict");
            steps.push(s);
            let att = json!({"schema": "qed.attestation/dev-fixture", "fixture": true, "note": FIXTURE_NOTE,
                "subject": {"kind": "pair", "source": "open-math-agents", "candidate": key}, "claim": {"result": "fault"}, "steps": steps});
            self.verification(
                Some(cand),
                None,
                "v4.33.1-0df444a3",
                started,
                finished,
                "fault",
                Some("con-ron ran out of memory, so the run has no verdict"),
                kernels,
                json!({}),
                att,
            )
            .await?;
            sqlx::query("update candidates set state = 'fault', reason = 'con-ron ran out of memory' where id = $1").bind(cand).execute(&mut *self.tx).await?;
        }
        Ok((theorems, rows.len()))
    }

    /// Chain every verification into the log in the order it finished, and sign three heads.
    async fn log(&mut self) -> anyhow::Result<usize> {
        let mut runs = self.runs.clone();
        runs.sort_by_key(|r| r.0);
        let key = SigningKey::from_bytes(&DEV_LOG_KEY_SEED);
        let mut prev = "0".repeat(64);
        let n = runs.len();
        for (i, (at, id, ah)) in runs.iter().enumerate() {
            let seq = i as i64 + 1;
            let pre = qed_core::read::log::entry_preimage(seq, &prev, ah);
            let entry = sha256_hex(pre.as_bytes());
            let logged = *at + Duration::seconds(2);
            sqlx::query("insert into log_entries (seq, prev, verification_id, attestation_sha256, entry_sha256, created_at) values ($1,$2,$3,$4,$5,$6)")
                .bind(seq).bind(&prev).bind(id).bind(ah).bind(&entry).bind(logged)
                .execute(&mut *self.tx).await?;
            if seq == 1 || seq == (n as i64) / 2 || seq == n as i64 {
                let msg = format!("qed-log-head/v1\n{seq}\n{entry}");
                let sig = key.sign(msg.as_bytes());
                sqlx::query("insert into log_heads (seq, head, key_id, signature, created_at) values ($1,$2,$3,$4,$5)")
                    .bind(seq).bind(&entry).bind(DEV_LOG_KEY_ID).bind(hex::encode(sig.to_bytes())).bind(logged + Duration::minutes(10))
                    .execute(&mut *self.tx).await?;
            }
            prev = entry;
        }
        Ok(n)
    }

    /// The renames, each at the log entry of the run it comes from, and the listing rule's
    /// judgement of each declaration a theorem rests on, as `db::record` stores it.
    async fn rename_rows(&mut self) -> anyhow::Result<()> {
        for r in std::mem::take(&mut self.renames) {
            sqlx::query(
                "insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                              to_declaration_id, verification_id, log_seq, recorded_at)
                 select $1, $2, $3, $4, $5, $6, $7, seq, $8 from log_entries where verification_id = $7",
            )
            .bind(r.project)
            .bind(&r.from)
            .bind(&r.to)
            .bind(&r.type_sha256)
            .bind(r.from_declaration)
            .bind(r.to_declaration)
            .bind(r.verification)
            .bind(r.at)
            .execute(&mut *self.tx)
            .await?;
        }
        sqlx::query(
            "update declarations d set listing = t.status from theorems t
             where t.latest_declaration_id = d.id and d.listing is null
               and t.status in ('verified', 'conditional', 'incomplete', 'unchecked')",
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    async fn jobs_and_submissions(&mut self) -> anyhow::Result<()> {
        let queued: Vec<Uuid> = sqlx::query_scalar(
            "select id from candidates where state = 'queued' order by external_id limit 60",
        )
        .fetch_all(&mut *self.tx)
        .await?;
        for (i, c) in queued.iter().enumerate() {
            sqlx::query("insert into jobs (kind, payload, priority, state, run_after, created_at, updated_at) values ('verify', $1, $2, 'queued', $3, $3, $3)")
                .bind(json!({"candidate_id": c, "fixture": true})).bind(100 + (i as i32 % 3) * 10).bind(t("2026-12-02T12:00:00Z") + Duration::seconds(i as i64 * 37))
                .execute(&mut *self.tx).await?;
        }
        let running: Vec<Uuid> = sqlx::query_scalar(
            "select id from candidates where state = 'running' order by external_id limit 2",
        )
        .fetch_all(&mut *self.tx)
        .await?;
        for (i, c) in running.iter().enumerate() {
            sqlx::query("insert into jobs (kind, payload, priority, state, attempts, locked_by, locked_at, run_after, created_at, updated_at) values ('verify', $1, 100, 'running', 1, $2, now() - interval '3 minutes', now() - interval '10 minutes', now() - interval '10 minutes', now())")
                .bind(json!({"candidate_id": c, "fixture": true})).bind(format!("qed-worker-dev-{i}"))
                .execute(&mut *self.tx).await?;
        }
        sqlx::query("insert into jobs (kind, payload, priority, state, attempts, last_error, run_after, created_at, updated_at) values ('ingest', $1, 50, 'failed', 3, 'the source did not answer three times', now() - interval '5 hours', now() - interval '5 hours', now() - interval '4 hours')")
            .bind(json!({"source": "physlib", "fixture": true})).execute(&mut *self.tx).await?;
        // Submissions: the failing repository (failed), a queued repository, and a pair.
        let broken_v: Option<Uuid> = sqlx::query_scalar("select v.id from verifications v join builds b on b.id = v.build_id join projects p on p.id = b.project_id where p.slug = 'qed-dev-broken'").fetch_optional(&mut *self.tx).await?;
        let broken_project: Uuid =
            sqlx::query_scalar("select id from projects where slug = 'qed-dev-broken'")
                .fetch_one(&mut *self.tx)
                .await?;
        let c1: Uuid = sqlx::query_scalar("insert into candidates (source_id, external_id, kind, project_id, payload, state, reason) values ('submissions', 'qed-dev-broken@0ec674f', 'build', $1, $2, 'failed', 'the build failed') returning id")
            .bind(broken_project).bind(json!({"fixture": true, "repo": "file:///fixtures/qed-dev-broken", "commit": "0ec674f"}))
            .fetch_one(&mut *self.tx).await?;
        if let Some(v) = broken_v {
            sqlx::query("update verifications set candidate_id = $1 where id = $2")
                .bind(c1)
                .bind(v)
                .execute(&mut *self.tx)
                .await?;
        }
        sqlx::query("insert into submissions (id, candidate_id, via, created_at) values ('00000000-0000-4000-8000-000000000001', $1, 'web', '2026-12-02T10:04:00Z')").bind(c1).execute(&mut *self.tx).await?;
        let c2: Uuid = sqlx::query_scalar("insert into candidates (source_id, external_id, kind, payload, state) values ('submissions', 'https://github.com/example/lean-project@1111111111111111111111111111111111111111', 'build', $1, 'queued') returning id")
            .bind(json!({"fixture": true, "repo": "https://github.com/example/lean-project", "commit": "1111111111111111111111111111111111111111"}))
            .fetch_one(&mut *self.tx).await?;
        sqlx::query("insert into jobs (kind, payload, priority, state, run_after) values ('verify', $1, 90, 'queued', now())").bind(json!({"candidate_id": c2, "fixture": true})).execute(&mut *self.tx).await?;
        sqlx::query("insert into submissions (id, candidate_id, via, created_at) values ('00000000-0000-4000-8000-000000000002', $1, 'api', now() - interval '20 minutes')").bind(c2).execute(&mut *self.tx).await?;
        let examples_v: Option<Uuid> = sqlx::query_scalar("select v.id from verifications v join builds b on b.id = v.build_id join projects p on p.id = b.project_id where p.slug = 'qed-dev-examples'").fetch_optional(&mut *self.tx).await?;
        let examples_project: Uuid =
            sqlx::query_scalar("select id from projects where slug = 'qed-dev-examples'")
                .fetch_one(&mut *self.tx)
                .await?;
        let c3: Uuid = sqlx::query_scalar("insert into candidates (source_id, external_id, kind, project_id, payload, state) values ('submissions', 'qed-dev-examples@507f8da', 'build', $1, $2, 'verified') returning id")
            .bind(examples_project).bind(json!({"fixture": true, "repo": "file:///fixtures/qed-dev-examples", "commit": "507f8da"}))
            .fetch_one(&mut *self.tx).await?;
        if let Some(v) = examples_v {
            sqlx::query("update verifications set candidate_id = $1 where id = $2")
                .bind(c3)
                .bind(v)
                .execute(&mut *self.tx)
                .await?;
        }
        sqlx::query("insert into submissions (id, candidate_id, via, created_at) values ('00000000-0000-4000-8000-000000000003', $1, 'mcp', '2026-12-02T09:29:00Z')").bind(c3).execute(&mut *self.tx).await?;
        Ok(())
    }
}

/// Refuse to seed anything that is not a local development database.
pub fn check_target(database_url: &str, allow_remote: bool) -> anyhow::Result<()> {
    if std::env::var("QED_ENV")
        .map(|v| v == "production")
        .unwrap_or(false)
    {
        bail!("QED_ENV is production: the seed tool writes fixtures and never runs there");
    }
    let u = url::Url::parse(database_url).context("DATABASE_URL is not a URL")?;
    let host = u.host_str().unwrap_or("");
    let local = matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") || host.is_empty();
    if !local && !allow_remote {
        bail!(
            "DATABASE_URL points at {host}, which is not this machine. The seed tool writes development fixtures; pass --allow-remote only for a throwaway database."
        );
    }
    let _ = Utc.timestamp_opt(0, 0);
    Ok(())
}

/// A statement as QED's engine stores it: Lean's printed form, as `qed_verify::pretty` writes it.
/// Arguments before the colon become `∀` binders, an unused hypothesis an implication, `∀ x : T,`
/// becomes `∀ (x : T),`, and `ℕ`, `ℤ`, `ℚ`, `ℝ`, `ℂ` are spelled `Nat`, `Int`, `Rat`, `Real`,
/// `Complex`, which is how the engine prints them without library notation. The fixtures were
/// written as people write statements; the site must be tested against what production stores.
pub fn engine_form(statement: &str) -> String {
    let text: String = statement.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut text = text.trim().to_string();
    for (from, to) in [
        ("ℕ", "Nat"),
        ("ℤ", "Int"),
        ("ℚ", "Rat"),
        ("ℝ", "Real"),
        ("ℂ", "Complex"),
    ] {
        text = text.replace(from, to);
    }
    let chars: Vec<char> = text.chars().collect();
    // Bracket groups before the colon.
    let mut groups: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() && matches!(chars[i], '(' | '{' | '[' | '⦃') {
        let mut depth = 0;
        let start = i;
        while i < chars.len() {
            match chars[i] {
                '(' | '{' | '[' | '⦃' => depth += 1,
                ')' | '}' | ']' | '⦄' => {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        groups.push(chars[start..i].iter().collect());
        while i < chars.len() && chars[i] == ' ' {
            i += 1;
        }
    }
    let rest: String = chars[i..].iter().collect();
    let body = match rest.strip_prefix(':') {
        Some(b) => b.trim().to_string(),
        None if groups.is_empty() => rest.trim().to_string(),
        None => return text,
    };
    let body = forall_parens(&body);
    if groups.is_empty() {
        return body;
    }
    let mut out = String::new();
    let mut open: Vec<String> = Vec::new();
    for (k, g) in groups.iter().enumerate() {
        let later = format!("{} {body}", groups[k + 1..].join(" "));
        let inner: String = g.chars().skip(1).take(g.chars().count() - 2).collect();
        let (names, ty) = inner.split_once(" : ").unwrap_or(("", &inner));
        let words: Vec<&str> = later
            .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '\'' | '₀'..='₉')))
            .collect();
        let used = names.split_whitespace().any(|n| words.contains(&n));
        if g.starts_with('(') && !names.is_empty() && !used {
            if !open.is_empty() {
                out.push_str(&format!("∀ {}, ", open.join(" ")));
                open.clear();
            }
            out.push_str(&format!("{ty} → "));
        } else if g.starts_with('[') && names.is_empty() {
            open.push(format!("[inst : {ty}]"));
        } else {
            open.push(g.clone());
        }
    }
    if !open.is_empty() {
        out.push_str(&format!("∀ {}, ", open.join(" ")));
    }
    out.push_str(&body);
    out
}

/// `∀ x y : T, body` as Lean prints it, `∀ (x y : T), body`, for the leading binder.
fn forall_parens(body: &str) -> String {
    let Some(rest) = body.strip_prefix("∀ ") else {
        return body.to_string();
    };
    if rest.starts_with(['(', '{', '[', '⦃']) {
        return body.to_string();
    }
    match (rest.find(" : "), rest.find(',')) {
        (Some(c), Some(comma)) if c < comma && !rest[..c].contains(['(', ')']) => {
            format!(
                "∀ ({}), {}",
                &rest[..comma],
                forall_parens(rest[comma + 1..].trim())
            )
        }
        _ => body.to_string(),
    }
}

/// The negation of an engine-form statement as Lean prints it: `¬∀ …`, `¬a = b`, `¬(a ∧ b)`.
pub fn engine_negation(statement: &str) -> String {
    let bare = statement.starts_with(['∀', '∃'])
        || !["∧", "∨", "→", "↔"].iter().any(|c| statement.contains(c));
    if bare {
        format!("¬{statement}")
    } else {
        format!("¬({statement})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixtures_are_stored_in_the_engines_printed_form() {
        for (written, printed) in [
            ("(n : ℕ) : n + 0 = n", "∀ (n : Nat), n + 0 = n"),
            (
                "(m n : Nat) : m + n = n + m",
                "∀ (m n : Nat), m + n = n + m",
            ),
            (": 2 ^ 10 = 1024", "2 ^ 10 = 1024"),
            (
                "∀ (n : ℕ), ∃ p, n ≤ p ∧ Nat.Prime p",
                "∀ (n : Nat), ∃ p, n ≤ p ∧ Nat.Prime p",
            ),
            ("∀ n : ℕ, 5 ≤ n → a n = 0", "∀ (n : Nat), 5 ≤ n → a n = 0"),
            (
                "(a : ℕ) (ha : IsStrongGiuga a) : 1000 ≤ (Nat.digits 10 a).length",
                "∀ (a : Nat), IsStrongGiuga a → 1000 ≤ (Nat.digits 10 a).length",
            ),
            (
                "{p : ℕ} (hp : Nat.Prime p) : 2 ≤ p",
                "∀ {p : Nat}, Nat.Prime p → 2 ≤ p",
            ),
            (
                "{G : Type*} [Group G] (s : Subgroup G) : s ≤ s",
                "∀ {G : Type*} [inst : Group G] (s : Subgroup G), s ≤ s",
            ),
        ] {
            assert_eq!(engine_form(written), printed, "{written}");
        }
        assert_eq!(engine_negation("∀ (n : Nat), n = 0"), "¬∀ (n : Nat), n = 0");
        assert_eq!(engine_negation("a ∧ b"), "¬(a ∧ b)");
        assert_eq!(engine_negation("a = b"), "¬a = b");
    }
}
