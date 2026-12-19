//! `/runs/{id}`: one verification run, shown like a CI run: a header with the result, an ordered
//! list of steps with their logs, the artifacts, independent witness runs, and how to reproduce.
//! A run's address is the first 8 hex digits of its id, or more when other runs share them
//! (`qed_core::address::run_path_among`). The old address `/v/{id}` moves here.

use std::convert::Infallible;
use std::time::Duration;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::stream::{self, Stream};
use qed_core::address::{RUN_DIGITS, run_path, run_path_among, run_prefix};
use qed_core::read::log::Head;
use qed_core::read::runs::{self, Step, StepStatus};
use qed_core::read::verifications::{self, RunMatch, Verification};
use uuid::Uuid;

use super::{Chrome, Mark, Meta, PageError, PageResult, html, marks, strip_html};
use crate::render;
use crate::state::{AppState, Shared};
use crate::util;

/// Logs longer than this are cut on the page; the download has the whole of what QED kept.
const PAGE_LOG_LINES: usize = 4000;

#[derive(Default)]
pub struct StepView {
    pub index: usize,
    pub anchor: String,
    pub name: String,
    /// The step in plain words, and its group.
    pub label: String,
    pub group: Group,
    /// A short note beside the label: what the step read, or why it ended as it did.
    pub detail: String,
    /// "counts" or "advisory", for a kernel step.
    pub tag: Option<&'static str>,
    pub seconds: Option<f64>,
    pub class: &'static str,
    pub status: &'static str,
    pub duration: String,
    pub exit_code: Option<i64>,
    pub image_digest: Option<String>,
    pub command: Option<String>,
    pub started: Option<String>,
    pub log_html: Option<String>,
    pub log_lines: usize,
    pub page_cut: bool,
    pub truncated: bool,
    pub full_bytes: Option<String>,
    pub log_sha256: Option<String>,
    pub outputs: Vec<(String, String)>,
    pub resources: String,
    pub open: bool,
    pub download: String,
    /// A build step that used a module an earlier run compiled: that run's attestation SHA-256
    /// and page (ADR 0023).
    pub reused: Option<(String, Option<String>)>,
}

/// One group of steps: Build, Kernels or Evidence, with its status and time.
pub struct GroupView {
    pub name: &'static str,
    pub id: &'static str,
    pub class: &'static str,
    pub status: &'static str,
    /// The group's total time, or for the kernels, what they said.
    pub summary: String,
    pub kernels: bool,
    pub steps: Vec<StepView>,
}

/// One step's raw record, for "Container images and digests".
pub struct DigestView {
    pub anchor: String,
    pub label: String,
    pub rows: Vec<(String, String)>,
}

pub struct WitnessView {
    pub name: String,
    pub fingerprint: String,
    pub signature: &'static str,
    pub signature_class: &'static str,
    pub qed_operated: bool,
    pub result: String,
    pub runner: String,
    pub when: String,
    pub steps: Vec<(String, String, String, bool)>,
    pub hashes: Vec<(String, String, String, bool)>,
    pub agrees: bool,
}

#[derive(Template)]
#[template(path = "run.html")]
pub struct RunPage {
    pub meta: Meta,
    pub chrome: Chrome,
    /// "First verification", "Re-check on Lean 4.36.0", or the reason a run failed.
    pub title: String,
    /// The project, and the theorem when the run verified exactly one listed theorem.
    pub crumbs: Vec<(String, String)>,
    /// The project's runs, which the "Runs" crumb links to.
    pub runs_href: Option<String>,
    pub groups: Vec<GroupView>,
    pub digests: Vec<DigestView>,
    /// The package revisions the run's environment records.
    pub packages: Vec<super::theorem::Pkg>,
    pub commit_short: String,
    pub lean: String,
    /// "2 of 2 accepted · 5 advisory".
    pub kernels_line: String,
    /// Kernel verdicts recorded without kernel steps, as rows of the Kernels group.
    pub kernel_marks: Vec<Mark>,
    pub id: String,
    /// The page's own path, which its live updates, logs and record are under.
    pub path: String,
    pub short_id: String,
    pub result: &'static str,
    pub result_class: &'static str,
    pub reason: Option<String>,
    pub subject: String,
    pub subject_href: Option<String>,
    pub subject_detail: String,
    pub environment: String,
    /// What the compiled library under the run's own modules rests on, when the run took one as
    /// given (ADR 0021, ADR 0048, ADR 0058).
    pub library: Option<String>,
    pub toolchain: String,
    pub started: String,
    pub started_iso: String,
    pub duration: String,
    pub verifier: String,
    pub fixture: bool,
    pub live: bool,
    /// Whether the run is sealed. Before that it has no kernel verdicts, only kernel steps.
    pub sealed: bool,
    pub strip: String,
    pub marks: Vec<Mark>,
    pub step_count: usize,
    pub steps_passed: usize,
    pub artifacts: Vec<(String, String, Option<String>)>,
    pub attestation_sha256: String,
    pub attestation_json: String,
    pub reproduce: String,
    pub witnesses: Vec<WitnessView>,
    pub theorems: Vec<(String, Option<String>, String)>,
    pub theorems_more: i64,
    pub declarations: i64,
    /// Files a witness needs to repeat the run, and a submitted pair's sources: name, address and
    /// what it is.
    pub files: Vec<(String, String, &'static str)>,
}

/// What a run address names.
enum Named {
    /// One run, with the path of its page: the shortest address that names it alone.
    Run { id: Uuid, path: String },
    /// A run of the engine that has been sealed since its address was handed out: its
    /// verification.
    Sealed(Uuid),
}

/// The run that the address `/runs/{prefix}{rest}` names. Several runs with ids that start with
/// `prefix` give a 300 that links `rest` under each one's own address.
async fn named(st: &AppState, prefix: &str, rest: &str) -> Result<Named, PageError> {
    let not_found = || {
        PageError::not_found(
            format!("QED has no run {prefix}"),
            "A run's address is /runs/ and the first 8 or more hex digits of its id. Theorem and project pages link to their runs.",
        )
    };
    let Some(hex) = run_prefix(prefix) else {
        return Err(not_found());
    };
    let alike = verifications::with_prefix(&st.db, &hex[..RUN_DIGITS]).await?;
    let ids: Vec<Uuid> = alike.iter().map(|m| m.id).collect();
    let matching: Vec<&RunMatch> = alike
        .iter()
        .filter(|m| m.id.simple().to_string().starts_with(&hex))
        .collect();
    match matching.as_slice() {
        [] => Err(not_found()),
        [one] => Ok(match one.sealed_as {
            Some(v) if v != one.id => Named::Sealed(v),
            _ => Named::Run {
                id: one.id,
                path: run_path_among(one.id, &ids),
            },
        }),
        many => Err(PageError::Ambiguous {
            what: format!("{} runs have an id that starts with {hex}", many.len()),
            hint: "Each address below names one of them, with its result, its project and when it started.".into(),
            links: many
                .iter()
                .map(|m| {
                    let (result, _) = result_word(&m.result);
                    let mut label = format!("Run {}: {result}", m.id);
                    if let Some(p) = &m.project_name {
                        label.push_str(&format!(", {p}"));
                    }
                    label.push_str(&format!(", started {}", util::when(&m.started_at)));
                    (label, format!("{}{rest}", run_path_among(m.id, &ids)))
                })
                .collect(),
        }),
    }
}

/// A redirect to the page of the verification a run was sealed as, with `rest` after its address.
fn to_sealed(verification: Uuid, rest: &str) -> Response {
    let mut r = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("{}{rest}", run_path(verification))) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

/// `/v/{id}` and what follows it: the old address of a run moves to `/runs/{id}` and the same.
/// The move is permanent and clients keep it, so it goes to the shortest address no other run
/// shares, and to every digit when the runs cannot be read.
pub async fn moved(State(st): State<Shared>, uri: axum::http::Uri) -> Response {
    let mut parts = uri.path().splitn(4, '/').skip(2);
    let id = parts.next().unwrap_or("");
    let rest = parts.next().map(|r| format!("/{r}")).unwrap_or_default();
    let to = match Uuid::parse_str(id) {
        Ok(id) => {
            let hex = id.simple().to_string();
            match verifications::with_prefix(&st.db, &hex[..RUN_DIGITS]).await {
                Ok(alike) => {
                    let ids: Vec<Uuid> = alike.iter().map(|m| m.id).collect();
                    run_path_among(id, &ids)
                }
                Err(e) => {
                    tracing::error!(error = %e, "reading the runs that share an address");
                    format!("/runs/{hex}")
                }
            }
        }
        Err(_) => format!("/runs/{id}"),
    };
    crate::moved(&format!("{to}{rest}"))
}

/// `/runs/{id}`: the run's page.
pub async fn get(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    let asked = format!("/runs/{}", util::seg(&id));
    let r: PageResult = async {
        let (uuid, path) = match named(&st, &id, "").await? {
            Named::Sealed(v) => return Ok(to_sealed(v, "")),
            Named::Run { id, path } => (id, path),
        };
        let v = load(&st, uuid).await?;
        let page = build(&st, &v, &path).await?;
        Ok(html(&page, Some("noindex, follow")))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &asked))
}

/// A verification, or a run that is not sealed yet, by id.
async fn load(st: &AppState, id: Uuid) -> Result<Verification, PageError> {
    if let Some(v) = verifications::get(&st.db, id).await? {
        return Ok(v);
    }
    verifications::unsealed_run(&st.db, id)
        .await?
        .ok_or_else(|| {
            PageError::not_found(
                "QED has no run with this id",
                "The id may be mistyped. Theorem and project pages link to their runs.",
            )
        })
}

/// The 64 bytes of a stored head signature. The worker writes base64
/// (`qed_core::log::SignedHead`); development fixtures wrote hex.
pub fn signature_bytes(stored: &str) -> Option<[u8; 64]> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(stored)
        .ok()
        .filter(|b| b.len() == 64)
        .or_else(|| hex::decode(stored).ok())?;
    raw.try_into().ok()
}

/// Verify a head's signature against the configured public keys.
pub fn head_valid(st: &AppState, h: &Head) -> Option<bool> {
    let keys = st.log_keys();
    let (_, key) = keys.iter().find(|(id, _)| id == &h.key_id)?;
    let vk = ed25519_dalek::VerifyingKey::from_bytes(key).ok()?;
    let sig = ed25519_dalek::Signature::from_bytes(&signature_bytes(&h.signature)?);
    Some(vk.verify_strict(h.message().as_bytes(), &sig).is_ok())
}

/// What a run's page knows that its steps' rows say.
struct RunFacts<'a> {
    commit: Option<&'a str>,
    /// The repository without its scheme, for the fetch step.
    repo: Option<String>,
    passed: bool,
}

fn step_view(s: &Step, log: Option<runs::StepLog>, path: &str, run: &RunFacts) -> StepView {
    let (group, label) = step_label(&s.key, run.commit);
    let advisory = s
        .outputs
        .iter()
        .any(|(k, v)| k == "counts" && v.starts_with("no"));
    let tag = (group == Group::Kernels && s.key.starts_with("kernel")).then_some(if advisory {
        "advisory"
    } else {
        "counts"
    });
    let detail = match s.status {
        StepStatus::Fault if run.passed => "No result. It does not affect the verdict.".to_string(),
        StepStatus::Failed | StepStatus::Fault => s
            .reason
            .as_deref()
            .map(|r| util::clip(r.lines().next().unwrap_or(r), 120))
            .unwrap_or_default(),
        _ if s.key.starts_with("fetch") && s.key != "fetch:dependencies" => {
            run.repo.clone().unwrap_or_default()
        }
        _ => String::new(),
    };
    let (log_html, lines, cut) = match &log {
        Some(l) => {
            let all: Vec<&str> = l.text.lines().collect();
            let cut = all.len() > PAGE_LOG_LINES;
            let shown = if cut {
                all[..PAGE_LOG_LINES].join("\n")
            } else {
                l.text.clone()
            };
            (Some(render::log_lines(s.index, &shown)), all.len(), cut)
        }
        None => (None, 0, false),
    };
    let mut resources = Vec::new();
    // A skipped step ran nothing, so it used nothing worth showing.
    if s.status != StepStatus::Skipped {
        if let Some(c) = s.cpu_seconds {
            resources.push(format!("CPU {}", util::duration(c)));
        }
        if let Some(m) = s.peak_memory_mb {
            resources.push(format!("peak memory {:.0} MB", m));
        }
    }
    StepView {
        index: s.index,
        anchor: format!("step-{}", s.index),
        name: s.name.clone(),
        label,
        group,
        detail,
        tag,
        seconds: s.seconds,
        class: s.status.class(),
        status: s.status.label(),
        duration: s.seconds.map(util::duration).unwrap_or_default(),
        exit_code: s.exit_code,
        image_digest: s.image_digest.clone(),
        command: s.command.clone(),
        started: s.started_at.clone(),
        log_html,
        log_lines: lines,
        page_cut: cut,
        truncated: log.as_ref().map(|l| l.truncated).unwrap_or(s.log_truncated),
        full_bytes: log
            .as_ref()
            .and_then(|l| l.full_bytes)
            .or(s.log_bytes)
            .map(util::bytes),
        log_sha256: s.log_sha256.clone(),
        outputs: s.outputs.clone(),
        resources: resources.join(", "),
        open: matches!(
            s.status,
            StepStatus::Failed | StepStatus::Fault | StepStatus::Running
        ),
        download: format!("{path}/steps/{}/log.txt", s.index),
        reused: s.reused_from().map(|(sha, v)| (sha, v.map(run_path))),
    }
}

/// The page of run `v` at `path`.
pub async fn build(st: &AppState, v: &Verification, path: &str) -> Result<RunPage, PageError> {
    let steps = runs::steps(&st.db, v.id, &v.attestation).await?;
    let facts = RunFacts {
        commit: v.commit.as_deref(),
        repo: v.project_repo_url.as_deref().map(|r| {
            r.trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches(".git")
                .to_string()
        }),
        passed: v.result == "pass",
    };
    let mut views = Vec::new();
    for s in &steps {
        let log = runs::step_log(&st.db, st.blobs.as_deref(), s, &v.attestation).await?;
        views.push(step_view(s, log, path, &facts));
    }
    let digests: Vec<DigestView> = steps
        .iter()
        .zip(&views)
        .map(|(s, view)| {
            let mut rows = Vec::new();
            if let Some(c) = &s.command {
                rows.push(("Command".to_string(), c.clone()));
            }
            if let Some(d) = &s.image_digest {
                rows.push(("Image".to_string(), d.clone()));
            }
            if let Some(t) = &s.started_at {
                rows.push(("Started".to_string(), t.clone()));
            }
            if let Some(c) = s.exit_code {
                rows.push(("Exit code".to_string(), c.to_string()));
            }
            if !view.resources.is_empty() {
                rows.push(("Resources".to_string(), view.resources.clone()));
            }
            rows.extend(s.outputs.iter().cloned());
            if let Some(h) = &s.log_sha256 {
                rows.push(("Output sha256".to_string(), h.clone()));
            }
            DigestView {
                anchor: view.anchor.clone(),
                label: format!("{}. {}", s.index, view.label),
                rows,
            }
        })
        .filter(|d| !d.rows.is_empty())
        .collect();
    let (result, result_class) = result_word(&v.result);
    let mk = marks(&v.kernels);
    let hashes = runs::run_hashes(&v.attestation, &steps);
    let witness_rows = runs::witnesses(&st.db, v.id).await?;
    let witnesses = witness_rows
        .iter()
        .map(|w| {
            let steps_cmp: Vec<(String, String, String, bool)> = steps
                .iter()
                .map(|s| {
                    let theirs = w
                        .steps
                        .iter()
                        .find(|x| x.key == s.key)
                        .map(|x| x.status.label())
                        .unwrap_or("not reported");
                    (
                        s.name.clone(),
                        s.status.label().to_string(),
                        theirs.to_string(),
                        theirs == s.status.label(),
                    )
                })
                .collect();
            let hashes_cmp: Vec<(String, String, String, bool)> = hashes
                .iter()
                .map(|(k, ours)| {
                    let theirs = w
                        .hashes
                        .iter()
                        .find(|(wk, _)| wk == k)
                        .map(|(_, h)| h.clone())
                        .unwrap_or_default();
                    (k.clone(), ours.clone(), theirs.clone(), &theirs == ours)
                })
                .collect();
            let mut agrees = steps_cmp.iter().all(|s| s.3)
                && hashes_cmp.iter().all(|h| h.3)
                && !hashes_cmp.is_empty();
            // The server compared the witness's run when it arrived; show that comparison.
            let (steps_cmp, hashes_cmp) = match &w.agreement {
                Some(a) => {
                    agrees = a == "agree";
                    (w.step_agreement.clone(), w.hash_agreement.clone())
                }
                None => (steps_cmp, hashes_cmp),
            };
            WitnessView {
                name: w.witness_name.clone(),
                fingerprint: w
                    .key_fingerprint
                    .clone()
                    .unwrap_or_else(|| "not given".into()),
                signature: match w.signature_valid {
                    Some(true) => "signature checks out",
                    Some(false) => "signature does not check out",
                    None => "signature not checked",
                },
                signature_class: match w.signature_valid {
                    Some(true) => "ok",
                    Some(false) => "bad",
                    None => "",
                },
                qed_operated: w.qed_operated,
                result: w.result.clone().unwrap_or_default(),
                runner: w.runner.clone().unwrap_or_default(),
                when: w.submitted_at.clone().unwrap_or_default(),
                steps: steps_cmp,
                hashes: hashes_cmp,
                agrees,
            }
        })
        .collect();
    let mut artifacts: Vec<(String, String, Option<String>)> = hashes
        .iter()
        .map(|(k, h)| (k.replace('_', " "), h.clone(), None))
        .collect();
    artifacts.push((
        "attestation sha256".into(),
        v.attestation_sha256.clone(),
        Some(format!("{path}/attestation.json")),
    ));
    let produced = verifications::theorems(&st.db, v.id, 40).await?;
    let theorems: Vec<(String, Option<String>, String)> = produced
        .iter()
        .map(|p| {
            let listed = matches!(p.status.as_deref(), Some("verified") | Some("conditional"))
                && p.is_latest;
            (
                p.name.clone(),
                if listed {
                    p.project_address
                        .as_deref()
                        .map(|a| qed_core::address::theorem_path(a, &p.name))
                } else {
                    None
                },
                match (p.status.as_deref(), p.is_latest) {
                    (Some("conditional"), true) => "listed, conditional".into(),
                    (Some("verified"), true) => "listed".into(),
                    (Some(_), false) => "a later run is current".into(),
                    (Some(s), true) => format!("not listed ({s})"),
                    (None, _) => "no page".into(),
                },
            )
        })
        .collect();
    let subject = match (&v.project_name, &v.commit) {
        (Some(p), Some(c)) => format!("{p} at {}", util::short(c, 12)),
        (Some(p), None) => p.clone(),
        (None, _) => v
            .candidate_external_id
            .clone()
            .unwrap_or_else(|| "a candidate".into()),
    };
    let subject_href = match (&v.project_repo_url, &v.commit) {
        (Some(r), Some(c)) => util::commit_url(r, c),
        (Some(r), None) => Some(r.clone()),
        _ => None,
    };
    let duration = (v.finished_at - v.started_at).num_milliseconds() as f64 / 1000.0;
    let short_id = util::short(&v.id.to_string(), 8);
    let context = verifications::context(&st.db, v.id).await?;
    let title = run_title(
        &History::of(&context),
        v.toolchain.as_deref().unwrap_or(""),
        v.commit.is_some(),
        &v.result,
        v.reason.as_deref(),
    );
    let mut crumbs = Vec::new();
    if let (Some(a), Some(name)) = (&context.project_address, &v.project_name) {
        crumbs.push((name.clone(), qed_core::address::project_path(a)));
    }
    let listed: Vec<&(String, Option<String>, String)> =
        theorems.iter().filter(|t| t.1.is_some()).collect();
    if let [(name, Some(href), _)] = listed.as_slice() {
        crumbs.push((name.clone(), href.clone()));
    }
    let tally = qed_core::read::kernels::tally(&qed_core::read::kernels::from_json(&v.kernels));
    let mut kernels_line = format!("{} of {} accepted", tally.accepted, tally.counted);
    if tally.advisory > 0 {
        kernels_line.push_str(&format!(" · {} advisory", tally.advisory));
    }
    let step_count = views.len();
    let steps_passed = views.iter().filter(|s| s.class == "acc").count();
    let live = v.result == "running";
    let groups: Vec<GroupView> = {
        let mut views = views;
        Group::ALL
            .iter()
            .map(|g| {
                let (mine, rest): (Vec<StepView>, Vec<StepView>) =
                    views.drain(..).partition(|s| s.group == *g);
                views = rest;
                let worst = group_class(&mine);
                let seconds: f64 = mine.iter().filter_map(|s| s.seconds).sum();
                let kernels = *g == Group::Kernels;
                GroupView {
                    name: g.name(),
                    id: g.id(),
                    class: worst,
                    status: match worst {
                        "acc" => "passed",
                        "rej" => "failed",
                        "nov" => "no verdict",
                        "run" => "running",
                        _ => "not run",
                    },
                    summary: if kernels && !v.attestation_sha256.is_empty() {
                        kernels_line.clone()
                    } else if seconds > 0.0 {
                        util::duration(seconds)
                    } else {
                        String::new()
                    },
                    kernels,
                    steps: mine,
                }
            })
            // A run in progress shows every group, so that steps that start later have a place.
            .filter(|g| {
                live || !g.steps.is_empty() || (g.kernels && !v.attestation_sha256.is_empty())
            })
            .collect()
    };
    let attestation_json = serde_json::to_string_pretty(&v.attestation).unwrap_or_default();
    let library = match v.attestation_sha256.is_empty() {
        true => None,
        false => crate::library::rail(
            v.environment_id.as_deref().unwrap_or_default(),
            &crate::library::of_run(&st.db, v.packages.as_ref(), Some(v.id), false).await?,
        ),
    };
    let reproduce = reproduce(st, v);
    let mut meta = Meta::new(
        st,
        path,
        &format!("Run {short_id}: {result}, {subject}"),
        &format!(
            "QED verification run {}: {} on {}. {} steps, finished {}.",
            v.id,
            result.to_lowercase(),
            subject,
            step_count,
            util::when(&v.finished_at)
        ),
    )
    .noindex();
    meta.og_type = "article";
    Ok(RunPage {
        meta,
        chrome: Chrome::new(st, "explore"),
        title,
        runs_href: context
            .project_address
            .as_deref()
            .map(qed_core::address::project_runs_path),
        crumbs,
        groups,
        digests,
        packages: super::theorem::packages_of(v.packages.as_ref()),
        commit_short: v
            .commit
            .as_deref()
            .map(|c| util::short(c, 7))
            .unwrap_or_default(),
        lean: v
            .toolchain
            .as_deref()
            .map(util::lean_version)
            .unwrap_or_default(),
        kernels_line,
        // A verdict whose kernel has no step of its own is listed with the steps, so that no
        // verdict of the record is left off the page.
        kernel_marks: qed_core::read::kernels::from_json(&v.kernels)
            .iter()
            .zip(&mk)
            .filter(|(k, m)| {
                use qed_core::read::kernels::normalise;
                m.class != "nr"
                    && !steps.iter().any(|s| {
                        s.key == k.step
                            || (s.key.starts_with("kernel")
                                && normalise(s.key.trim_start_matches("kernel:"))
                                    == normalise(&k.name))
                    })
            })
            .map(|(_, m)| m.clone())
            .collect(),
        id: v.id.to_string(),
        path: path.to_string(),
        short_id,
        result,
        result_class,
        reason: v.reason.clone(),
        subject,
        subject_href,
        subject_detail: v.commit.clone().unwrap_or_default(),
        environment: v.environment_id.clone().unwrap_or_default(),
        library,
        toolchain: v.toolchain.clone().unwrap_or_default(),
        started: util::when(&v.started_at),
        started_iso: util::rfc3339(&v.started_at),
        duration: util::duration(duration),
        verifier: v.verifier_version.clone(),
        fixture: v.fixture,
        live,
        sealed: !v.attestation_sha256.is_empty(),
        strip: if v.attestation_sha256.is_empty() {
            String::new()
        } else {
            strip_html(&mk, false)
        },
        marks: mk,
        steps_passed,
        step_count,
        artifacts,
        attestation_sha256: v.attestation_sha256.clone(),
        attestation_json,
        reproduce,
        witnesses,
        theorems_more: (v.declarations - theorems.len() as i64).max(0),
        theorems,
        declarations: v.declarations,
        // Only a sealed run has files: a run in progress has no record to serve them from yet.
        files: if v.attestation_sha256.is_empty() {
            vec![]
        } else {
            crate::api::run_files(st, v)
                .into_iter()
                .map(|f| {
                    let path = f.url.trim_start_matches(&st.cfg.origin).to_string();
                    (f.name, path, f.about)
                })
                .collect()
        },
    })
}

fn reproduce(st: &AppState, v: &Verification) -> String {
    use crate::shell::{comment, quote};
    let id = v.id;
    let tc = comment(&v.toolchain.clone().unwrap_or_else(|| "<toolchain>".into()));
    match (&v.project_repo_url, &v.commit) {
        (Some(repo), Some(commit)) => {
            let dir = repo
                .trim_end_matches('/')
                .trim_end_matches(".git")
                .rsplit('/')
                .next()
                .unwrap_or("project")
                .to_string();
            format!(
                "git clone {} && cd {} && git checkout {} && lake build && lake env leanchecker --fresh\n\
                 # The run used {tc}. The record of QED's run, to compare against:\n\
                 curl -s {origin}/api/v1/verifications/{id} | jq '.steps[] | {{name, status, exit_code}}'",
                quote(repo),
                quote(&dir),
                quote(commit),
                origin = st.cfg.origin
            )
        }
        _ => format!(
            "curl -s {origin}/api/v1/verifications/{id} | jq '.subject, .steps[] | {{name, status, exit_code}}'\n\
             # The run used {tc}. Witnesses run the same steps with qed-verify; see {origin}/connect#witness",
            origin = st.cfg.origin
        ),
    }
}

/// `/runs/{id}/steps/{n}/log.txt`: one step's log as plain text.
pub async fn step_log_txt(
    State(st): State<Shared>,
    Path((id, n)): Path<(String, usize)>,
) -> Response {
    let rest = format!("/steps/{n}/log.txt");
    let r: Result<Response, PageError> = async {
        let uuid = match named(&st, &id, &rest).await? {
            Named::Sealed(v) => return Ok(to_sealed(v, &rest)),
            Named::Run { id, .. } => id,
        };
        let v = load(&st, uuid).await?;
        let steps = runs::steps(&st.db, v.id, &v.attestation).await?;
        let Some(s) = steps.iter().find(|s| s.index == n) else {
            return Err(PageError::not_found(
                format!("Run {id} has no step {n}"),
                "Steps are numbered from 1 on the run's page.",
            ));
        };
        let Some(log) = runs::step_log(&st.db, st.blobs.as_deref(), s, &v.attestation).await?
        else {
            return Err(PageError::not_found(
                format!("Step {n} of run {id} kept no log"),
                "Some steps write nothing; the run's page says which.",
            ));
        };
        let mut body = render::strip_ansi(&log.text);
        if log.truncated {
            body.push_str("\n[QED kept only part of this log.]\n");
        }
        let fname = format!("qed-{}-step-{n}.log", util::short(&v.id.to_string(), 8));
        Ok((
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&format!("inline; filename=\"{fname}\""))
                        .unwrap_or(HeaderValue::from_static("inline")),
                ),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=3600"),
                ),
                (
                    header::HeaderName::from_static("x-robots-tag"),
                    HeaderValue::from_static("noindex"),
                ),
            ],
            body,
        )
            .into_response())
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &format!("/runs/{}{rest}", util::seg(&id))))
}

/// `/runs/{id}/attestation.json`: the sealed record, exactly as stored.
pub async fn attestation_json(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    let rest = "/attestation.json";
    let found = match named(&st, &id, rest).await {
        Ok(Named::Sealed(v)) => return to_sealed(v, rest),
        Ok(Named::Run { id, .. }) => load(&st, id).await,
        Err(e) => Err(e),
    };
    match found {
        Ok(v) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "public, max-age=86400"),
                (header::HeaderName::from_static("x-robots-tag"), "noindex"),
            ],
            serde_json::to_string_pretty(&v.attestation).unwrap_or_default(),
        )
            .into_response(),
        Err(e) => e.render(&st, &format!("/runs/{}{rest}", util::seg(&id))),
    }
}

/// `/runs/{id}/events`: server-sent events while a run is in progress. Each `steps` event carries
/// every step that has started so far. The stream ends with `done` once the run is no longer
/// running: recorded (its verification's address in `url`) or abandoned. All steps can be done
/// while the run is not: between steps, and between sealing and recording. Without JavaScript
/// the page offers a link to reload it.
pub async fn events(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    let uuid = match named(&st, &id, "/events").await {
        Ok(Named::Run { id, .. }) => id,
        // The stream of a sealed run ends at once with its verification's address.
        Ok(Named::Sealed(v)) => v,
        Err(PageError::NotFound { .. }) => {
            return (StatusCode::NOT_FOUND, "no such run").into_response();
        }
        Err(e) => return e.render(&st, &format!("/runs/{}/events", util::seg(&id))),
    };
    let stream = event_stream(st, uuid);
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

/// One update of a run that a page follows: the event's name and its data.
pub struct LiveUpdate {
    pub event: &'static str,
    pub data: serde_json::Value,
}

/// Where a run stands now. `done` only once the run's state is neither `running` nor
/// `suspended`: a suspended run goes on once the next worker takes it up (ADR 0053).
pub async fn live_update(db: &sqlx::PgPool, id: Uuid) -> Result<LiveUpdate, sqlx::Error> {
    let done = |data: serde_json::Value| LiveUpdate {
        event: "done",
        data,
    };
    let Some(run) = runs::run(db, id).await? else {
        // A verification's own id, or a run that is private or unknown.
        return Ok(match verifications::get(db, id).await? {
            Some(v) => done(serde_json::json!({"result": v.result, "url": run_path(v.id)})),
            None => done(serde_json::json!({})),
        });
    };
    if run.state != "running" && run.state != "suspended" {
        let url = run_path(run.verification_id.unwrap_or(run.id));
        let result = run.result.unwrap_or_else(|| "fault".into());
        return Ok(done(serde_json::json!({"result": result, "url": url})));
    }
    let steps = runs::run_steps(db, run.id).await?;
    Ok(LiveUpdate {
        event: "steps",
        data: serde_json::json!({
            "result": "running",
            "passed": steps.iter().filter(|s| s.status == StepStatus::Passed).count(),
            "total": steps.len(),
            "steps": steps.iter().map(|s| {
                let (group, label) = step_label(&s.key, None);
                serde_json::json!({
                "index": s.index,
                "name": s.name,
                "label": label,
                "group": group.id(),
                "status": s.status.label(),
                "class": s.status.class(),
                "seconds": s.seconds,
                "duration": s.seconds.map(util::duration).unwrap_or_default(),
            })}).collect::<Vec<_>>()
        }),
    })
}

fn event_stream(st: Shared, id: Uuid) -> impl Stream<Item = Result<Event, Infallible>> {
    stream::unfold((st, id, 0u32, false), |(st, id, n, done)| async move {
        if done || n > 720 {
            return None;
        }
        if n > 0 {
            tokio::time::sleep(st.live_poll).await;
        }
        match live_update(&st.db, id).await {
            Ok(u) => {
                let ev = Event::default().event(u.event).data(u.data.to_string());
                Some((Ok(ev), (st, id, n + 1, u.event == "done")))
            }
            // The database did not answer: keep the stream open and ask again.
            Err(e) => {
                tracing::warn!(error = %e, %id, "a live run update failed");
                Some((
                    Ok(Event::default().comment("retry")),
                    (st, id, n + 1, false),
                ))
            }
        }
    })
}

/// A run's result in words, with the class its mark takes.
pub fn result_word(r: &str) -> (&'static str, &'static str) {
    match r {
        "pass" => ("Passed", "pass"),
        "fail" => ("Failed", "fail"),
        "running" => ("Running", "run"),
        "queued" => ("Queued", "run"),
        "private" => ("Private run", ""),
        _ => ("No verdict", "fault"),
    }
}

/// The class a group of steps shows: a rejection first, then a counted step with no verdict, a
/// step still running, and a passed step before one that did not run. An advisory step's lack of
/// verdict never marks its group, since it does not affect the verdict.
fn group_class(steps: &[StepView]) -> &'static str {
    let counted = |s: &&StepView| s.tag != Some("advisory");
    ["rej", "nov", "run", "acc", "nr"]
        .into_iter()
        .find(|c| steps.iter().filter(counted).any(|s| s.class == *c))
        .unwrap_or("nr")
}

/// What came before a run in its project, as far as a bounded look-up can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum History {
    /// No earlier public run of the project: provably its first.
    First,
    /// An earlier run of the same source, on the toolchain given.
    SameSource(Option<String>),
    /// An earlier run of the project, of another source.
    NewSource,
    /// The look-up read too few sources to tell.
    Unknown,
}

impl History {
    pub fn of(c: &verifications::RunContext) -> History {
        if c.has_same {
            History::SameSource(c.same_toolchain.clone())
        } else if c.has_earlier {
            History::NewSource
        } else if c.window_full {
            History::Unknown
        } else {
            History::First
        }
    }
}

/// A run's title, the same on its page and on every theorem's Runs tab: for a run that did not
/// pass, the reason it recorded; otherwise what came before it in its project.
pub fn run_title(
    history: &History,
    this_toolchain: &str,
    has_commit: bool,
    result: &str,
    reason: Option<&str>,
) -> String {
    if !matches!(result, "pass" | "running" | "queued") {
        return match reason.map(str::trim).filter(|r| !r.is_empty()) {
            Some(r) => util::clip(r.lines().next().unwrap_or(r), 90),
            None => "Did not pass".into(),
        };
    }
    match history {
        History::First => "First verification".into(),
        History::SameSource(Some(p))
            if !this_toolchain.is_empty() && !p.is_empty() && p != this_toolchain =>
        {
            format!("Re-check on {}", util::lean_version(this_toolchain))
        }
        History::SameSource(_) => "Re-check".into(),
        History::NewSource if has_commit => "New commit".into(),
        History::NewSource | History::Unknown => "Verification".into(),
    }
}

/// The three groups a run's steps are shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Group {
    #[default]
    Build,
    Kernels,
    Evidence,
}

impl Group {
    pub const ALL: [Group; 3] = [Group::Build, Group::Kernels, Group::Evidence];
    pub fn name(self) -> &'static str {
        match self {
            Group::Build => "Build",
            Group::Kernels => "Kernels",
            Group::Evidence => "Evidence",
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Group::Build => "build",
            Group::Kernels => "kernels",
            Group::Evidence => "evidence",
        }
    }
}

/// A recorded step in plain words, and its group. Takes the step's recorded name
/// (`kernel:lean-default-4.36`) or its display form (`Kernel: lean-default-4.36`). A kind QED does
/// not know keeps its recorded name.
pub fn step_label(kind_and_name: &str, commit: Option<&str>) -> (Group, String) {
    let (kind, rest) = match kind_and_name.split_once(':') {
        Some((k, r)) => (k.trim().to_ascii_lowercase(), r.trim()),
        None => (kind_and_name.trim().to_ascii_lowercase(), ""),
    };
    let build = |s: &str| (Group::Build, s.to_string());
    let evidence = |s: &str| (Group::Evidence, s.to_string());
    match kind.as_str() {
        "fetch" if rest == "dependencies" => build("Fetched the dependencies"),
        "fetch" => match commit {
            Some(c) if !c.is_empty() => (
                Group::Build,
                format!("Fetched the source at {}", util::short(c, 7)),
            ),
            _ => build("Fetched the source"),
        },
        "prepare" => build("Prepared the source"),
        "resolve" => build("Resolved the dependencies"),
        "build" if rest.starts_with("challenge") => build("Built the challenge with Lake"),
        "build" if rest == "solution" => build("Built the solution with Lake"),
        "build" | "compile" => build("Built the project with Lake"),
        "check" => build("Checked the compiled modules"),
        "export" => build("Exported the compiled environment"),
        "analyze" | "axioms" => build("Read the statements and their axioms"),
        "kernel" => {
            let name = qed_core::read::kernels::KERNELS
                .iter()
                .find(|(k, _)| {
                    qed_core::read::kernels::normalise(k)
                        == qed_core::read::kernels::normalise(rest)
                })
                .map(|(k, _)| match qed_core::read::kernels::toolchain_of(rest) {
                    Some(v) => format!("{k} {v}"),
                    None => k.to_string(),
                })
                .unwrap_or_else(|| format!("Kernel {rest}"));
            (Group::Kernels, name)
        }
        "compare" | "comparator" => (
            Group::Kernels,
            "Compared the solution with the challenge".into(),
        ),
        "observe" => evidence("Recorded the packages used"),
        "measure" => evidence("Hashed the Lake files"),
        "capture" => evidence("Captured a package snapshot"),
        "seal" => evidence("Sealed the attestation"),
        _ => evidence(kind_and_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_titles_say_what_the_run_was() {
        let a = "leanprover/lean4:v4.33.1";
        let b = "leanprover/lean4:v4.36.0";
        let same = |t: &str| History::SameSource(Some(t.to_string()));
        assert_eq!(
            run_title(&History::First, a, true, "pass", None),
            "First verification"
        );
        assert_eq!(run_title(&same(a), a, true, "pass", None), "Re-check");
        assert_eq!(
            run_title(&same(a), b, true, "pass", None),
            "Re-check on Lean 4.36.0"
        );
        assert_eq!(
            run_title(&History::NewSource, a, true, "pass", None),
            "New commit"
        );
        assert_eq!(
            run_title(&History::NewSource, a, false, "pass", None),
            "Verification"
        );
        assert_eq!(
            run_title(&same(a), a, true, "fail", Some("lake build failed\nmore")),
            "lake build failed"
        );
        assert_eq!(run_title(&same(a), a, true, "fail", None), "Did not pass");
    }

    #[test]
    fn a_group_passes_over_steps_not_run_and_advisory_gaps() {
        let step = |class: &'static str, tag: Option<&'static str>| StepView {
            class,
            tag,
            ..StepView::default()
        };
        assert_eq!(group_class(&[step("nr", None), step("acc", None)]), "acc");
        assert_eq!(
            group_class(&[step("acc", Some("counts")), step("nov", Some("advisory"))]),
            "acc"
        );
        assert_eq!(group_class(&[step("acc", None), step("nov", None)]), "nov");
        assert_eq!(group_class(&[step("acc", None), step("rej", None)]), "rej");
        assert_eq!(group_class(&[]), "nr");
    }

    /// A look-up that read too few sources never calls a run the first.
    #[test]
    fn only_a_provable_first_run_is_called_first() {
        let c = |same: bool, earlier: bool, full: bool| verifications::RunContext {
            has_same: same,
            has_earlier: earlier,
            window_full: full,
            ..Default::default()
        };
        assert_eq!(History::of(&c(false, false, false)), History::First);
        assert_eq!(History::of(&c(false, false, true)), History::Unknown);
        assert_eq!(History::of(&c(false, true, true)), History::NewSource);
        assert_eq!(
            History::of(&c(true, true, false)),
            History::SameSource(None)
        );
        assert_eq!(
            run_title(&History::Unknown, "", false, "pass", None),
            "Verification"
        );
        assert_eq!(
            run_title(&History::First, "", false, "fail", None),
            "Did not pass"
        );
    }

    #[test]
    fn steps_are_named_in_plain_words() {
        let c = Some("64bd08b14dd7c7eb");
        let cases = [
            (
                "fetch:source",
                Group::Build,
                "Fetched the source at 64bd08b",
            ),
            (
                "Fetch: inputs",
                Group::Build,
                "Fetched the source at 64bd08b",
            ),
            (
                "build:registry-project",
                Group::Build,
                "Built the project with Lake",
            ),
            (
                "check:modules",
                Group::Build,
                "Checked the compiled modules",
            ),
            (
                "export:project",
                Group::Build,
                "Exported the compiled environment",
            ),
            (
                "analyze",
                Group::Build,
                "Read the statements and their axioms",
            ),
            (
                "kernel:lean-default-4.36",
                Group::Kernels,
                "Lean default 4.36",
            ),
            ("Kernel: nanoda", Group::Kernels, "nanoda"),
            (
                "kernel:lean4lean-4.33.1",
                Group::Kernels,
                "lean4lean 4.33.1",
            ),
            (
                "observe:registry-package:mathlib",
                Group::Evidence,
                "Recorded the packages used",
            ),
            (
                "measure:registry-lake-file-hashes",
                Group::Evidence,
                "Hashed the Lake files",
            ),
            (
                "capture:registry-package",
                Group::Evidence,
                "Captured a package snapshot",
            ),
            ("seal", Group::Evidence, "Sealed the attestation"),
            ("Seal", Group::Evidence, "Sealed the attestation"),
            ("lint", Group::Evidence, "lint"),
        ];
        for (name, group, label) in cases {
            assert_eq!(step_label(name, c), (group, label.to_string()), "{name}");
        }
        assert_eq!(step_label("fetch:source", None).1, "Fetched the source");
    }
}
