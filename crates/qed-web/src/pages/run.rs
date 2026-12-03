//! `/v/{id}`: one verification run, shown like a CI run: a header with the result, an ordered
//! list of steps with their logs, the artifacts, independent witness runs, and how to reproduce.

use std::convert::Infallible;
use std::time::Duration;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::stream::{self, Stream};
use qed_core::read::log::{self as qlog, Head};
use qed_core::read::runs::{self, Step, StepStatus};
use qed_core::read::verifications::{self, Verification};
use uuid::Uuid;

use super::browse::result_word;
use super::{Chrome, Mark, Meta, PageError, PageResult, html, marks, strip_html};
use crate::render;
use crate::state::{AppState, Shared};
use crate::util;

/// Logs longer than this are cut on the page; the download has the whole of what QED kept.
const PAGE_LOG_LINES: usize = 4000;

pub struct StepView {
    pub index: usize,
    pub anchor: String,
    pub name: String,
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

pub struct HeadView {
    pub seq: i64,
    pub head: String,
    pub key_id: String,
    pub signature: String,
    pub valid: Option<bool>,
    pub message_cmd: String,
    pub rekor_index: Option<i64>,
    pub rekor_uuid: Option<String>,
    pub rekor_url: Option<String>,
    pub rekor_cmd: Option<String>,
}

#[derive(Template)]
#[template(path = "run.html")]
pub struct RunPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub id: String,
    pub short_id: String,
    pub result: &'static str,
    pub result_class: &'static str,
    pub reason: Option<String>,
    pub subject: String,
    pub subject_href: Option<String>,
    pub subject_detail: String,
    pub trigger: String,
    pub environment: String,
    pub toolchain: String,
    pub started: String,
    pub started_iso: String,
    pub duration: String,
    pub verifier: String,
    pub fixture: bool,
    pub live: bool,
    pub strip: String,
    pub marks: Vec<Mark>,
    pub steps: Vec<StepView>,
    pub steps_passed: usize,
    pub artifacts: Vec<(String, String, Option<String>)>,
    pub attestation_sha256: String,
    pub attestation_json: String,
    pub log_seq: Option<i64>,
    pub entry_sha256: Option<String>,
    pub prev: Option<String>,
    pub head: Option<HeadView>,
    pub reproduce: String,
    pub witnesses: Vec<WitnessView>,
    pub theorems: Vec<(String, Option<String>, String)>,
    pub theorems_more: i64,
    pub declarations: i64,
    /// Files a witness needs to repeat the run, and a submitted pair's sources: name, address and
    /// what it is.
    pub files: Vec<(String, String, &'static str)>,
}

pub async fn get(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    let path = format!("/v/{}", util::seg(&id));
    let r: PageResult = async {
        // A run that has been sealed since its address was handed out moves to its verification.
        if let Ok(uuid) = Uuid::parse_str(&id)
            && verifications::get(&st.db, uuid).await?.is_none()
            && let Some(sealed) = verifications::of_run(&st.db, uuid).await?
        {
            let mut r = StatusCode::SEE_OTHER.into_response();
            if let Ok(v) = axum::http::HeaderValue::from_str(&format!("/v/{sealed}")) {
                r.headers_mut().insert(header::LOCATION, v);
            }
            return Ok(r);
        }
        let v = load(&st, &id).await?;
        let page = build(&st, &v).await?;
        Ok(html(&page, Some("noindex, follow")))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}

/// A verification, or a run that is not sealed yet, by id.
async fn load(st: &AppState, id: &str) -> Result<Verification, PageError> {
    let uuid = Uuid::parse_str(id).map_err(|_| {
        PageError::not_found(format!("{id} is not a verification id"), "Verification ids look like 6f1c2a9e-4b7d-4c1e-9a55-0d2f3b8e7a11. Theorem pages link to theirs.")
    })?;
    if let Some(v) = verifications::get(&st.db, uuid).await? {
        return Ok(v);
    }
    verifications::unsealed_run(&st.db, uuid)
        .await?
        .ok_or_else(|| {
            PageError::not_found(
                "QED has no verification with this id",
                "The id may be mistyped. The log lists every verification QED has sealed.",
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

pub fn head_view(st: &AppState, h: &Head) -> HeadView {
    let rekor = h.rekor.clone();
    HeadView {
        seq: h.seq,
        head: h.head.clone(),
        key_id: h.key_id.clone(),
        signature: h.signature.clone(),
        valid: head_valid(st, h),
        message_cmd: format!(
            "printf 'qed-log-head/v1\\n%s\\n%s' {} {} > head.txt",
            h.seq,
            crate::shell::quote(&h.head)
        ),
        rekor_index: rekor.as_ref().map(|r| r.log_index),
        rekor_uuid: rekor.as_ref().and_then(|r| r.uuid.clone()),
        rekor_url: rekor.as_ref().map(|r| r.url.clone().unwrap_or_else(|| format!("https://search.sigstore.dev/?logIndex={}", r.log_index))),
        rekor_cmd: rekor.as_ref().map(|r| {
            format!(
                "# The entry's data hash must equal the SHA-256 of the signed head\nsha256sum head.txt\nrekor-cli get --log-index {} --format json | jq '.Body'\n# Check the entry's inclusion proof against Rekor's signed tree head\nrekor-cli verify --log-index {} --artifact head.txt --signature head.sig --public-key qed-log-key.pem --pki-format=x509",
                r.log_index, r.log_index
            )
        }),
    }
}

fn step_view(s: &Step, log: Option<runs::StepLog>, vid: &Uuid) -> StepView {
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
        download: format!("/v/{vid}/steps/{}/log.txt", s.index),
    }
}

fn trigger(v: &Verification) -> String {
    match (v.source_id.as_deref(), v.candidate_kind.as_deref()) {
        (Some("submissions"), _) => "Direct submission".into(),
        (Some(src), Some("pair")) => format!(
            "Pair from {}",
            v.source_name.clone().unwrap_or_else(|| src.into())
        ),
        (Some(_), _) if v.build_id.is_some() => format!(
            "Scheduled run of a {} release",
            v.source_name.clone().unwrap_or_default()
        ),
        _ => "Scheduled run".into(),
    }
}

pub async fn build(st: &AppState, v: &Verification) -> Result<RunPage, PageError> {
    let steps = runs::steps(&st.db, v.id, &v.attestation).await?;
    let mut views = Vec::new();
    for s in &steps {
        let log = runs::step_log(&st.db, st.blobs.as_deref(), s, &v.attestation).await?;
        views.push(step_view(s, log, &v.id));
    }
    let (result, result_class) = result_word(&v.result);
    let mk = marks(&v.kernels);
    let head = match v.log_seq {
        Some(seq) => qlog::head_covering(&st.db, seq).await?,
        None => None,
    };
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
        Some(format!("/v/{}/attestation.json", v.id)),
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
                    p.slug.as_deref().map(util::slug_path)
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
        (Some(p), None) => format!(
            "{p}, {}",
            v.candidate_external_id.clone().unwrap_or_default()
        ),
        (None, _) => v
            .candidate_external_id
            .clone()
            .unwrap_or_else(|| "a candidate".into()),
    };
    // The run's own build: its toolchain, or for a run not sealed yet the environment's, under
    // which the run will record its build.
    let build_toolchain = v.build_toolchain.as_ref().or(v.toolchain.as_ref());
    let subject_href = v
        .project_slug
        .as_ref()
        .map(|p| match (&v.commit, build_toolchain) {
            (Some(c), Some(t)) => util::build_path(p, c, t),
            (Some(c), None) => format!("/p/{}/b/{c}", util::seg(p)),
            (None, _) => format!("/p/{}", util::seg(p)),
        });
    let duration = (v.finished_at - v.started_at).num_milliseconds() as f64 / 1000.0;
    let short_id = util::short(&v.id.to_string(), 8);
    let attestation_json = serde_json::to_string_pretty(&v.attestation).unwrap_or_default();
    let reproduce = reproduce(st, v);
    let path = format!("/v/{}", v.id);
    let mut meta = Meta::new(
        st,
        &path,
        &format!("Run {short_id}: {result}, {subject}"),
        &format!(
            "QED verification run {}: {} on {}. {} steps, finished {}.",
            v.id,
            result.to_lowercase(),
            subject,
            views.len(),
            util::when(&v.finished_at)
        ),
    )
    .noindex();
    meta.og_type = "article";
    let crumbs = vec![
        ("QED".to_string(), "/".to_string()),
        ("Log".to_string(), "/log".to_string()),
        (format!("Run {short_id}"), path.clone()),
    ];
    Ok(RunPage {
        meta,
        chrome: Chrome::new(st, "log", crumbs),
        id: v.id.to_string(),
        short_id,
        result,
        result_class,
        reason: v.reason.clone(),
        subject,
        subject_href,
        subject_detail: v.commit.clone().unwrap_or_default(),
        trigger: trigger(v),
        environment: v.environment_id.clone().unwrap_or_default(),
        toolchain: v.toolchain.clone().unwrap_or_default(),
        started: util::when(&v.started_at),
        started_iso: util::rfc3339(&v.started_at),
        duration: util::duration(duration),
        verifier: v.verifier_version.clone(),
        fixture: v.fixture,
        live: v.result == "running",
        strip: strip_html(&mk, true),
        marks: mk,
        steps_passed: views.iter().filter(|s| s.class == "acc").count(),
        steps: views,
        artifacts,
        attestation_sha256: v.attestation_sha256.clone(),
        attestation_json,
        log_seq: v.log_seq,
        entry_sha256: v.entry_sha256.clone(),
        prev: v.prev.clone(),
        head: head.as_ref().map(|h| head_view(st, h)),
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
             # The run used {tc}. Witnesses run the same steps with qed-verify; see {origin}/witness",
            origin = st.cfg.origin
        ),
    }
}

/// `/v/{id}/steps/{n}/log.txt`: one step's log as plain text.
pub async fn step_log_txt(
    State(st): State<Shared>,
    Path((id, n)): Path<(String, usize)>,
) -> Response {
    let r: Result<Response, PageError> = async {
        let v = load(&st, &id).await?;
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
            body.push_str(
                "\n[QED kept only part of this log. The rest was cut when the run was sealed.]\n",
            );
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
    r.unwrap_or_else(|e| e.render(&st, &format!("/v/{id}")))
}

/// `/v/{id}/attestation.json`: the sealed record, exactly as stored.
pub async fn attestation_json(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    match load(&st, &id).await {
        Ok(v) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "public, max-age=86400"),
                (header::HeaderName::from_static("x-robots-tag"), "noindex"),
            ],
            serde_json::to_string_pretty(&v.attestation).unwrap_or_default(),
        )
            .into_response(),
        Err(e) => e.render(&st, &format!("/v/{id}")),
    }
}

/// `/v/{id}/events`: server-sent events while a run is in progress. Each `steps` event carries
/// every step that has started so far. The stream ends with `done` once the run is no longer
/// running: recorded (its verification's address in `url`) or abandoned. All steps can be done
/// while the run is not: between steps, and between sealing and recording. Without JavaScript
/// the page offers a link to reload it.
pub async fn events(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    let Ok(uuid) = Uuid::parse_str(&id) else {
        return (StatusCode::NOT_FOUND, "no such run").into_response();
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

/// Where a run stands now. `done` only once the run's state is no longer `running`.
pub async fn live_update(db: &sqlx::PgPool, id: Uuid) -> Result<LiveUpdate, sqlx::Error> {
    let done = |data: serde_json::Value| LiveUpdate {
        event: "done",
        data,
    };
    let Some(run) = runs::run(db, id).await? else {
        // A verification's own id, or a run that is private or unknown.
        return Ok(match verifications::get(db, id).await? {
            Some(v) => done(serde_json::json!({"result": v.result, "url": format!("/v/{}", v.id)})),
            None => done(serde_json::json!({})),
        });
    };
    if run.state != "running" {
        let url = format!("/v/{}", run.verification_id.unwrap_or(run.id));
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
            "steps": steps.iter().map(|s| serde_json::json!({
                "index": s.index,
                "name": s.name,
                "status": s.status.label(),
                "class": s.status.class(),
                "seconds": s.seconds,
                "duration": s.seconds.map(util::duration).unwrap_or_default(),
            })).collect::<Vec<_>>()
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
