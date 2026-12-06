//! Pages that explain: `/about`, `/api`, `/cli`, `/mcp` (the docs page; MCP clients get the server),
//! `/witness` and `/status`.

use askama::Template;
use axum::extract::State;
use axum::response::Response;
use qed_core::read::{log as qlog, registry, verifications};

use super::browse::result_word;
use super::{Chrome, Meta, PageResult, html};
use crate::state::Shared;
use crate::util;

// Set after the signed release and its anonymous downloads have been checked.
const PUBLISHED_CLI_VERSION: Option<&str> = None;
const FIXTURE_CLI_VERSION: &str = "0.0.0-fixture";

struct PublishedCli {
    version: &'static str,
    assets: String,
}

#[derive(Template)]
#[template(path = "cli.html")]
struct CliPage {
    meta: Meta,
    chrome: Chrome,
    release: Option<PublishedCli>,
}

pub async fn cli(State(st): State<Shared>) -> Response {
    let fixture = !st.cfg.production && st.has_fixtures();
    let version = if fixture {
        Some(FIXTURE_CLI_VERSION)
    } else {
        PUBLISHED_CLI_VERSION
    };
    let release = version.map(|version| PublishedCli {
        version,
        assets: format!("https://github.com/stubbi/qed/releases/download/cli-v{version}"),
    });
    let meta = Meta::new(
        &st,
        "/cli",
        "QED CLI",
        "Download the QED command-line client, verify the release signature and submit a Lean proof.",
    )
    .ld(serde_json::json!({
        "@context": "https://schema.org",
        "@type": "SoftwareApplication",
        "name": "QED CLI",
        "url": st.cfg.url("/cli"),
        "operatingSystem": ["Linux", "macOS", "Windows"]
    }));
    html(
        &CliPage {
            meta: if fixture { meta.noindex() } else { meta },
            chrome: Chrome::new(&st, "", vec![]),
            release,
        },
        None,
    )
}

#[derive(Template)]
#[template(path = "about.html")]
pub struct AboutPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub repo_url: String,
}

pub async fn about(State(st): State<Shared>) -> Response {
    let meta = Meta::new(
        &st,
        "/about",
        "About QED",
        "Publish verified Lean results on QED, read the source and evidence for a revision, and reproduce its verification.",
    );
    let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@type": "AboutPage", "name": "About QED", "url": st.cfg.url("/about")}));
    html(
        &AboutPage {
            meta,
            chrome: Chrome::new(&st, "about", vec![]),
            repo_url: st.cfg.repo_url.clone(),
        },
        None,
    )
}

#[derive(Template)]
#[template(path = "api.html")]
pub struct ApiPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub origin: String,
    pub example: String,
    /// Every operation of the OpenAPI document: method, path and summary.
    pub endpoints: Vec<(String, String, String)>,
}

pub async fn api(State(st): State<Shared>) -> Response {
    let example = qed_core::read::theorems::latest(&st.db, 1)
        .await
        .ok()
        .and_then(|v| v.into_iter().next())
        .map(|r| {
            util::slug_path(&r.slug)
                .trim_start_matches("/t/")
                .to_string()
        })
        .unwrap_or_else(|| "mathlib/Nat.Prime.two_le".into());
    let meta = Meta::new(
        &st,
        "/api",
        "REST API",
        "QED's REST API at /api/v1: search verified theorems, read theorem pages and verification records as JSON, follow the log, and submit work. OpenAPI 3.1 at /api/openapi.json.",
    );
    let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@type": "TechArticle", "name": "QED REST API", "url": st.cfg.url("/api")}));
    html(
        &ApiPage {
            meta,
            chrome: Chrome::new(&st, "api", vec![]),
            origin: st.cfg.origin.clone(),
            example,
            endpoints: crate::openapi::summaries(&st.cfg.origin),
        },
        None,
    )
}

#[derive(Template)]
#[template(path = "mcp.html")]
pub struct McpPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub origin: String,
    /// Every tool: its name and what it does.
    pub tools: Vec<(String, String)>,
}

/// Every MCP tool this server offers with its description, in the order `tools/list` gives them.
pub fn mcp_tools(st: &crate::state::AppState) -> Vec<(String, String)> {
    crate::mcp::offered_tools(st)
        .into_iter()
        .map(|t| {
            (
                t.name.to_string(),
                t.description.map(|d| d.to_string()).unwrap_or_default(),
            )
        })
        .collect()
}

pub async fn mcp_page(st: &Shared) -> Response {
    let meta = Meta::new(
        &st.clone(),
        "/mcp",
        "MCP server",
        if st.pisa.configured() {
            "Connect an agent to QED's MCP server at /mcp over streamable HTTP. Tools search verified theorems, answer whether a statement was proved, read projects, runs and the log, and check a Lean file."
        } else {
            "Connect an agent to QED's MCP server at /mcp over streamable HTTP. Tools search verified theorems, answer whether a statement was proved, and read projects, runs and the log."
        },
    );
    let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@type": "TechArticle", "name": "QED MCP server", "url": st.cfg.url("/mcp")}));
    html(
        &McpPage {
            meta,
            chrome: Chrome::new(st, "api", vec![]),
            origin: st.cfg.origin.clone(),
            tools: mcp_tools(st),
        },
        None,
    )
}

/// Where a witness asks QED's operators to register a key: the issue form of QED's repository.
pub fn witness_registration(cfg: &crate::config::Config) -> String {
    format!(
        "{}/issues/new?template=witness-key.yml",
        cfg.repo_url.trim_end_matches('/')
    )
}

#[derive(Template)]
#[template(path = "witness.html")]
pub struct WitnessPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub origin: String,
    /// Where to ask for a key to be registered.
    pub register: String,
}

pub async fn witness(State(st): State<Shared>) -> Response {
    let meta = Meta::new(
        &st,
        "/witness",
        "Run a witness",
        "How to repeat QED's verification runs on your own machine with qed-verify and post a signed result, so that QED's runs can be compared with runs QED does not control.",
    );
    html(
        &WitnessPage {
            meta,
            chrome: Chrome::new(
                &st,
                "",
                vec![
                    ("QED".into(), "/".into()),
                    ("Run a witness".into(), "/witness".into()),
                ],
            ),
            origin: st.cfg.origin.clone(),
            register: witness_registration(&st.cfg),
        },
        None,
    )
}

#[derive(Template)]
#[template(path = "status.html")]
pub struct StatusPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub db_ok: bool,
    pub pisa: crate::pisa::PisaHealth,
    pub jobs: Vec<(String, String, String)>,
    pub oldest: String,
    pub workers: Vec<(String, String)>,
    pub failed_day: String,
    pub candidates: Vec<(String, String)>,
    pub last_run: String,
    pub runs_day: String,
    pub last_head: String,
    pub recent: Vec<(String, &'static str, &'static str, String, String)>,
    pub fixtures: bool,
    pub log_size: String,
}

pub async fn status(State(st): State<Shared>) -> Response {
    let r: PageResult = async {
        let q = registry::queue(&st.db).await?;
        let recent = verifications::recent(&st.db, 12).await?;
        let (n, _) = qlog::size(&st.db).await?;
        let _ = st.counts().await;
        let pisa = st.pisa.health().await;
        let meta = Meta::new(&st, "/status", "Status", "The state of QED's queue, its workers, the PISA server and the log, read live from the database.").noindex();
        let page = StatusPage {
            meta,
            chrome: Chrome::new(&st, "", vec![("QED".into(), "/".into()), ("Status".into(), "/status".into())]),
            db_ok: true,
            pisa,
            jobs: q.jobs.iter().map(|(k, s, n)| (k.clone(), s.clone(), util::n(*n))).collect(),
            oldest: q.oldest_queued.as_ref().map(util::when).unwrap_or_else(|| "none queued".into()),
            workers: q.workers.iter().map(|(w, t)| (w.clone(), util::when(t))).collect(),
            failed_day: util::plural(q.failed_last_day, "job", "jobs"),
            candidates: q.candidates.iter().map(|(s, n)| (s.clone(), util::n(*n))).collect(),
            last_run: q.last_verification.as_ref().map(util::when).unwrap_or_else(|| "none yet".into()),
            runs_day: util::n(q.verifications_last_day),
            last_head: q.last_head_at.as_ref().map(util::when).unwrap_or_else(|| "none yet".into()),
            recent: recent
                .iter()
                .map(|r| {
                    let (w, c) = result_word(&r.result);
                    (
                        format!("/v/{}", r.id),
                        w,
                        c,
                        format!("{} {}", r.project_name.clone().unwrap_or_default(), r.label.as_deref().map(|l| util::short(l, 14)).unwrap_or_default()),
                        util::when(&r.finished_at),
                    )
                })
                .collect(),
            fixtures: st.has_fixtures(),
            log_size: util::n(n),
        };
        let mut resp = html(&page, Some("noindex, follow"));
        resp.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-cache"));
        Ok(resp)
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/status"))
}

#[derive(Template)]
#[template(path = "data.html")]
pub struct DataPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub origin: String,
    pub listed: String,
    pub entries: String,
}

/// `/data`: the registry export, with the one `Dataset` description on the site.
pub async fn data(State(st): State<Shared>) -> Response {
    let c = st.counts().await.unwrap_or_default();
    let listed = c.verified + c.conditional;
    let last = qed_core::read::theorems::latest(&st.db, 1)
        .await
        .ok()
        .and_then(|v| v.first().and_then(|r| r.last_verified_at));
    let first: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("select min(first_verified_at) from web_project_stats")
            .fetch_one(&st.db)
            .await
            .ok()
            .flatten();
    let description = format!(
        "Every Lean theorem QED has verified, {} today, with its exact Lean statement, module, the axioms it uses, the date of its latest verification and the SHA-256 of that run's sealed attestation; and the hash-chained attestation log with {} entries. Each theorem was built in a sandbox, exported, replayed through the kernels that count for its Lean version and checked for axioms by QED. QED checks the Lean statement and nothing about its informal meaning. Each theorem keeps the licence of the project it comes from.",
        util::n(listed),
        util::n(c.log_entries)
    );
    let meta = Meta::new(&st, "/data", "Data", &description);
    let meta = meta.ld(serde_json::json!({
        "@context": "https://schema.org",
        "@type": "Dataset",
        "@id": st.cfg.url("/data#dataset"),
        "name": "QED registry of Lean-verified theorems",
        "description": description,
        "url": st.cfg.url("/data"),
        "identifier": st.cfg.url("/data"),
        "isAccessibleForFree": true,
        "license": st.cfg.url("/about#licences"),
        "creator": {"@type": "Organization", "name": "QED", "url": st.cfg.url("/")},
        "keywords": ["Lean 4", "formal verification", "theorem prover", "Mathlib", "kernel"],
        "temporalCoverage": match (first, last) { (Some(a), Some(b)) => Some(format!("{}/{}", util::iso_day(&a), util::iso_day(&b))), _ => None },
        "dateModified": last.as_ref().map(util::rfc3339),
        "distribution": [
            {"@type": "DataDownload", "encodingFormat": "application/x-ndjson", "contentUrl": st.cfg.url("/data/theorems.jsonl"), "name": "Listed theorems"},
            {"@type": "DataDownload", "encodingFormat": "application/x-ndjson", "contentUrl": st.cfg.url("/data/log.jsonl"), "name": "Attestation log"},
            {"@type": "DataDownload", "encodingFormat": "application/json", "contentUrl": st.cfg.url("/api/v1/theorems"), "name": "REST API"}
        ]
    }));
    html(
        &DataPage {
            meta,
            chrome: Chrome::new(
                &st,
                "",
                vec![("QED".into(), "/".into()), ("Data".into(), "/data".into())],
            ),
            origin: st.cfg.origin.clone(),
            listed: util::n(listed),
            entries: util::n(c.log_entries),
        },
        None,
    )
}

/// Markdown copies of the pages `/llms.txt` links to.
pub async fn page_markdown(
    State(st): State<Shared>,
    axum::extract::Path(page): axum::extract::Path<String>,
) -> Response {
    let o = &st.cfg.origin;
    let body = match page.as_str() {
        "about.md" => format!(
            "# About QED\n\nResearch depends on the ability to access and reproduce the work of others. That principle must hold in the age of machine-made proofs. We are building QED as a public record of verified results in Lean.\n\n## Projects and releases\n\nFor projects created on QED, authors choose which checked revisions to publish. Drafts stay private. A published revision has a stable URL and retains the exact source and verification evidence. A collection release can refer to results from several projects. QED also checks public repositories and automatically lists the results that pass.\n\n## What a verification checks\n\n1. QED builds the exact source revision under its recorded toolchain, without network access during the build.\n2. lean4export writes the compiled environment.\n3. Independent kernels re-check declarations. On Lean 4.36 and later, six kernels count: Lean default, Lean paranoid, nanoda, lean4lean, con-leche and con-ron. On Lean 4.33.1, Lean's own kernel and lean4lean count; the Lean 4.36 kernels are advisory. The verification record identifies which kernels counted.\n4. QED records the axioms each theorem uses. A passing result is conditional if it depends on axioms beyond propext, Classical.choice or Quot.sound.\n5. For challenge and solution pairs, comparator checks that the statements and definitions they use stay the same.\n\n## The statement\n\nQED's verdict applies to the exact Lean statement under its listed assumptions. Readers must decide whether a formal statement expresses a claim in a paper. Author descriptions and model opinions remain separate.\n\n## Reuse\n\nA published revision provides its source and evidence. If QED later withdraws its verification, the release retains its source and original evidence and is no longer listed. Cite the exact revision or theorem URL. The log records sealed attestations. Private runs are logged by their hashes only. The log page explains how to check the records independently.\n\nMore: {o}/about\n"
        ),
        "api.md" => {
            let mut md = format!(
                "# QED REST API\n\nBase: {o}/api/v1. OpenAPI 3.1: {o}/api/openapi.json, with the schema of every answer. Reads need no key.\n\n## Endpoints\n\n"
            );
            for (method, path, summary) in crate::openapi::summaries(o) {
                if path.ends_with("/api/v1/check") && !st.pisa.configured() {
                    md.push_str(&format!("- {method} {path}: not available. This server has no Lean checker configured, so it answers 503 not_available. GET {o}/api/v1/status says so in pisa.status.\n"));
                } else {
                    md.push_str(&format!("- {method} {path}: {summary}\n"));
                }
            }
            md.push_str(&format!(
                "\nThe theorem list takes q, as_typed, project, field, status, sort, first_verified_after, verified_after, limit (1 to 100) and cursor. When nothing matches q, it corrects misspelt words and names the query it searched in corrected_query; as_typed=true turns that off. GET {o}/api/v1/suggest?q=... completes a search while someone types. Before proving a statement, ask GET {o}/api/v1/statements/find?statement=... whether QED has verified it.\n\nErrors: {{\"error\": {{\"code\", \"message\", \"next\"}}}}. Codes: bad_request 400, not_found 404, submission_retired 410, invalid 422 (with fields), not_supported 422, rate_limited 429, unavailable 503, internal 500. Per address: 600 reads and 10 checks a minute. Each account can upload 20 drafts an hour.\n"
            ));
            md
        }
        "mcp.md" => {
            let mut md = format!(
                "# QED MCP server\n\nEndpoint: {o}/mcp (streamable HTTP). Public records need no key. Draft and publish tools accept a QED access token via the HTTP Authorization header.\n\nClaude Code: `claude mcp add --transport http qed {o}/mcp`\n\n## Tools\n\n"
            );
            for (name, description) in mcp_tools(&st) {
                md.push_str(&format!("- {name}: {description}\n"));
            }
            md.push_str(&format!(
                "\nEvery tool checks its arguments against its input schema and answers with structured content that matches its output schema. A failed call sets isError and returns error with code, message and next.\n\nResources: {o}/t/{{project}}/{{name}} as markdown.\n"
            ));
            md
        }
        "submit.md" => format!(
            "# Submit a proof\n\nOpen {o}/workspace and create a QED account, or sign in with your account name and password. Paste Lean source or upload a Lean file, then follow the private run. If it passes, preview and publish the release.\n\n## Terminal\n\nDownload the CLI from {o}/cli. In your QED workspace, open Account access and save a new access token in a private file named qed-token.\n\n```sh\nqed push --project my-proof Proof.lean --token-file qed-token\nqed status <draft-id> --token-file qed-token\nqed publish <draft-id> --verification <verification-id> --token-file qed-token\nqed clone <release-id> restored-proof\n```\n\nUse the verification ID shown by status. If your file has no lean-toolchain pin, pass `--toolchain` with a supported Lean release. To import a file from a local Git checkout, first run `qed import ./checkout --file Proof.lean --output proof.json`, then push `proof.json`. For the API and its authentication, see {o}/api.md. Earlier repository submissions are still available through GET {o}/api/v1/submissions/{{id}}.\n"
        ),
        "log.md" => format!(
            "# The QED log\n\nEach verification's attestation is appended to a hash-chained log. entry_sha256 is SHA-256 of {{\"attestation_sha256\",\"prev\",\"seq\"}} as JSON with sorted keys and no whitespace. Every hour QED signs the newest entry (the head) with Ed25519 over `qed-log-head/v1\\n{{seq}}\\n{{head}}` and records it in Sigstore's Rekor.\n\n- Head: {o}/api/v1/log/head\n- Entries: {o}/api/v1/log/entries?after=0\n- Public keys: {o}/log/key.pem; the head's own key is at its public_key_url, {o}/log/keys/{{key_id}}.pem\n- Page with commands: {o}/log\n"
        ),
        "s.md" => {
            let mut md = String::from("# QED sources\n\n");
            if let Ok(ss) = registry::sources(&st.db).await {
                for s in ss {
                    md.push_str(&format!("- {} ({}): {} verified theorems, {} candidates waiting. Licence: {}. {}/s/{}\n", s.name, s.kind, s.theorems, s.candidates_pending, s.licence.unwrap_or_else(|| "not stated".into()), o, s.id));
                }
            }
            md
        }
        "witness.md" => format!(
            "# Run a witness\n\nRepeat a QED run with qed-verify on a machine QED does not control, sign the result with your own Ed25519 key and POST it to {o}/api/v1/witness-runs. QED shows it beside its own run, step by step and hash by hash, with your name and key fingerprint. QED-operated witnesses are labelled as such.\n\n1. `qed-verify witness keygen --out witness.key` prints your key_id and public_key.\n2. Ask QED's operators to register the key: {register}. Give the key_id, the public_key, a name and an optional URL. QED compares only runs signed by a registered key; any other key is refused with code unknown_witness.\n3. Download the run's spec.json and environment.json: GET {o}/api/v1/verifications/{{id}}/files/spec.json and .../environment.json, or the MCP tool get_run_file. Write env.json for your machine with the toolchain, packages, exporter and kernels environment.json names.\n4. `qed-verify witness run --env env.json --spec spec.json --key witness.key --out signed.json`, then POST signed.json unchanged.\n",
            register = witness_registration(&st.cfg)
        ),
        _ => {
            return super::PageError::not_found(
                "There is no markdown copy of this page",
                "/llms.txt lists the pages that have one.",
            )
            .render(&st, &format!("/{page}"));
        }
    };
    super::markdown(
        body,
        &st.cfg.url(&format!("/{}", page.trim_end_matches(".md"))),
        None,
    )
}
