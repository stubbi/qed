//! Pages that explain: `/about` and `/connect`, with their markdown copies for agents.

use askama::Template;
use axum::extract::State;
use axum::response::Response;

use super::{Chrome, Meta, html};
use crate::state::Shared;
use crate::util;

// Set after the signed release and its anonymous downloads have been checked.
const PUBLISHED_CLI_VERSION: Option<&str> = None;
const FIXTURE_CLI_VERSION: &str = "0.0.0-fixture";
/// When `/connect` was first published and last changed, for its `TechArticle`. Update
/// `DOCS_MODIFIED` with a change to `connect.html` that changes what it says.
const DOCS_PUBLISHED: &str = "2026-12-06";
const DOCS_MODIFIED: &str = "2026-12-19";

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
        "How QED verifies Lean proofs",
        "What a QED verification checks and what it does not: the sandboxed build, the export, the replay through Lean kernels, the axiom check and the signed log.",
    );
    let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@type": "AboutPage", "name": "How QED verifies Lean proofs", "url": st.cfg.url("/about")}));
    html(
        &AboutPage {
            meta,
            chrome: Chrome::new(&st, "about"),
            repo_url: st.cfg.repo_url.clone(),
        },
        None,
    )
}

/// A signed CLI release and where its files are.
pub struct CliRelease {
    pub version: &'static str,
    pub assets: String,
}

#[derive(Template)]
#[template(path = "connect.html")]
pub struct ConnectPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub origin: String,
    /// Every MCP tool listed now: its name and title.
    pub tools: Vec<(String, String)>,
    /// Whether QED takes checks of exports in any environment (`QED_EXPORT_CHECKS`).
    pub checks_on: bool,
    /// What every account may send for one.
    pub checks_accept: String,
    /// Every operation of the OpenAPI document: method, path and summary.
    pub endpoints: Vec<(String, String, String)>,
    pub example: String,
    pub release: Option<CliRelease>,
    pub listed: String,
    pub entries: String,
    /// Where to ask for a witness key to be registered.
    pub register: String,
    /// When the page last changed, as shown and as ISO 8601: the JSON-LD's `dateModified`.
    pub modified: (String, &'static str),
}

/// The connect markdown's section on checks of submitted exports, while QED takes them.
fn checks_on_md(o: &str, accepts: &str) -> String {
    // An account mode takes less than the check kind does, and no batch items.
    let (batch, limits) = if accepts.is_empty() {
        (
            "; many checks go as batch items of kind export",
            "16 MiB and 1 MiB a line, 20,000 declarations and 256 imports, the same with the registry closure, 256 KiB of source",
        )
    } else {
        ("", "the sizes above and 1 MiB a line")
    };
    format!(
        "## Check what you compiled\n\nQED verifies; it does not have to compile. Search first: a theorem QED lists needs no new check. When you compiled a proof yourself, send its delta export (`lake env qed-export --delta Module`) and QED's counted kernels check the exact declarations in it; the source is supplied for display. {accepts} Use the source path for other proofs. Call `check_export` and poll `get_check`. For a private check with its own seal, call `get_check_verification` with the check id or read `GET {o}/api/v1/checks/{{id}}/verification` with the same credential. Over REST: `PUT {o}/api/v1/exports/{{sha256}}` with the export as the body, then `POST {o}/api/v1/checks` (send an `Idempotency-Key` to retry safely){batch}. The namespace's first part is your account's name. Limits, checked before any work: {limits}; per account by default, one upload at a time, 1 GiB of uploads a day and 600 check requests a minute (GET {o}/api/v1/account/limits shows yours); 4 checks in flight per account, one more waits as queued for 60 s and then ends with in_flight_cap, unless QED's cluster has no room, when it keeps its place.\n\n```sh\nqed push --check Proof.lean --environment <environment> --namespace <you>/proof-1 --token-file qed-token\n```\n\n"
    )
}

/// The same section while QED takes checks in no environment: the tools are not listed yet.
const CHECKS_OFF_MD: &str = "## Check what you compiled\n\nNot on yet. QED will take the delta export of a module you compiled yourself, and its counted kernels will check it; until then `check_export`, `get_check` and `get_check_verification` are not listed, the check routes answer `export_checks_off`, and the way to QED is the source, with `push_native_draft` or `qed push --project` above.\n\n";

/// `DOCS_MODIFIED` as the site writes dates, `6 Dec 2026`.
fn modified_text() -> String {
    chrono::NaiveDate::parse_from_str(DOCS_MODIFIED, "%Y-%m-%d").map_or_else(
        |_| DOCS_MODIFIED.to_owned(),
        |d| d.format("%-d %b %Y").to_string(),
    )
}

/// Where a witness asks QED's operators to register a key: the issue form of QED's repository.
pub fn witness_registration(cfg: &crate::config::Config) -> String {
    format!(
        "{}/issues/new?template=witness-key.yml",
        cfg.repo_url.trim_end_matches('/')
    )
}

/// Every MCP tool with its title, in the order `tools/list` gives them.
fn mcp_tools(st: &crate::state::AppState) -> Vec<(String, String)> {
    crate::mcp::tools_for(st)
        .into_iter()
        .map(|t| (t.name.to_string(), t.title.unwrap_or_default()))
        .collect()
}

/// The theorem the examples read, as the API names it (`{project}/{name}`): the newest listed
/// one, or a well-known name.
async fn example(st: &Shared) -> String {
    qed_core::read::theorems::latest(&st.db, 1)
        .await
        .ok()
        .and_then(|v| v.into_iter().next())
        .map(|r| format!("{}/{}", util::seg(&r.project_slug), util::seg(&r.name)))
        .unwrap_or_else(|| "mathlib/Nat.Prime.two_le".into())
}

/// `/connect`: the MCP server, the REST API, the CLI, the bulk files and witnesses on one page.
pub async fn connect(State(st): State<Shared>) -> Response {
    let fixture = !st.cfg.production && st.has_fixtures();
    let version = if fixture {
        Some(FIXTURE_CLI_VERSION)
    } else {
        PUBLISHED_CLI_VERSION
    };
    let release = version.map(|version| CliRelease {
        version,
        assets: format!("https://github.com/stubbi/qed/releases/download/cli-v{version}"),
    });
    let c = st.counts().await.unwrap_or_default();
    let listed = c.verified + c.conditional;
    let description = "Connect an agent to QED over MCP or the REST API, download the CLI and the registry's files, or repeat a run as a witness. Reading needs no key.";
    let meta = Meta::new(&st, "/connect", "Connect your agent over MCP and the API", description).ld(serde_json::json!({
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "TechArticle",
                "name": "Connect your agent to QED",
                "headline": "Connect your agent to QED over MCP and the API",
                "description": description,
                "url": st.cfg.url("/connect"),
                "image": st.cfg.url("/og/site.png"),
                "author": {"@id": st.cfg.url("/#org")},
                "publisher": {"@id": st.cfg.url("/#org")},
                "datePublished": DOCS_PUBLISHED,
                "dateModified": DOCS_MODIFIED,
            },
            {
                "@type": "Dataset",
                "@id": st.cfg.url("/connect#data"),
                "name": "QED registry of Lean-verified theorems",
                "description": format!("Every Lean theorem QED has verified, {} today, with its exact Lean statement, module, axioms and the date of its latest verification. QED checks the Lean statement and nothing about its informal meaning.", util::n(listed)),
                "url": st.cfg.url("/connect#data"),
                "isAccessibleForFree": true,
                "license": st.cfg.url("/about#licences"),
                "creator": {"@id": st.cfg.url("/#org")},
                "keywords": ["Lean 4", "formal verification", "theorem prover", "kernel"],
                "distribution": [
                    {"@type": "DataDownload", "encodingFormat": "application/x-ndjson", "contentUrl": st.cfg.url("/data/theorems.jsonl"), "name": "Listed theorems"},
                    {"@type": "DataDownload", "encodingFormat": "application/x-ndjson", "contentUrl": st.cfg.url("/data/log.jsonl"), "name": "Attestation chain"}
                ]
            }
        ]
    }));
    let mut meta = meta;
    meta.markdown = Some("/connect.md".into());
    html(
        &ConnectPage {
            meta,
            chrome: Chrome::new(&st, "connect"),
            origin: st.cfg.origin.clone(),
            tools: mcp_tools(&st),
            checks_on: st.checks.advertised(),
            checks_accept: st.checks.accepts().unwrap_or_default(),
            endpoints: crate::openapi::summaries(&st.cfg.origin),
            example: example(&st).await,
            release,
            listed: util::n(listed),
            entries: util::n(c.log_entries),
            register: witness_registration(&st.cfg),
            modified: (modified_text(), DOCS_MODIFIED),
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
            "# About QED\n\nResearch depends on the ability to access and reproduce the work of others. That principle must hold in the age of machine-made proofs. We are building QED as a public record of verified results in Lean.\n\n## Publishing\n\nAuthors choose which checked revisions to publish. Drafts stay private. A published revision has a stable URL and keeps the exact source and verification evidence. QED also checks public repositories and lists the results that pass.\n\n## What a verification checks\n\n1. QED builds the exact source revision under its recorded toolchain, without network access during the build.\n2. lean4export writes the compiled environment.\n3. Independent kernels re-check declarations. Each Lean release has its own kernels. {o}/toolchains lists every release QED checks, the kernels that count for it and the advisory ones. The verification record identifies which kernels counted.\n4. QED records the axioms each theorem uses. A passing result is conditional if it depends on axioms beyond propext, Classical.choice or Quot.sound.\n5. For challenge and solution pairs, comparator checks that the statements and definitions they use stay the same.\n\n## The statement\n\nQED's verdict applies to the exact Lean statement under its listed assumptions. Readers must decide whether a formal statement expresses a claim in a paper. Author descriptions and model opinions remain separate.\n\n## Reuse\n\nA published revision provides its source and evidence. If a later verification fails, the release keeps its source and original evidence and is no longer listed. Cite the exact revision or theorem URL. Each run is sealed in an attestation chained to the ones before it, under a signed head. Witnesses repeat runs on their own machines: {o}/connect#witness\n\nMore: {o}/about\n"
        ),
        "connect.md" => {
            let mut md = format!(
                "# Connect your agent\n\nReading needs no key. Draft and publish tools take a QED access token from {o}/settings in the `Authorization: Bearer` header.\n\n## MCP server\n\nEndpoint: {o}/mcp (streamable HTTP).\n\nClaude Code: `claude mcp add --transport http qed {o}/mcp`\n\nTools:\n\n"
            );
            for t in crate::mcp::tools_for(&st) {
                md.push_str(&format!(
                    "- {}: {}\n",
                    t.name,
                    t.description.as_deref().unwrap_or_default()
                ));
            }
            md.push_str(&format!(
                "\nEvery tool checks its arguments against its input schema and answers with structured content that matches its output schema. A failed call sets isError and returns error with code, message and next. Theorem pages are resources at their addresses, {o}/{{project address}}/{{name}}, such as {o}/leanprover-community/mathlib4/Nat.Prime.two_le, as markdown.\n\n## REST API\n\nBase: {o}/api/v1. OpenAPI 3.1: {o}/api/openapi.json, with the schema of every answer.\n\n"
            ));
            for (method, path, summary) in crate::openapi::summaries(o) {
                md.push_str(&format!("- {method} {path}: {summary}\n"));
            }
            md.push_str(&format!(
                "\nThe theorem list takes q, as_typed, field, status, sort, first_verified_after, verified_after, limit (1 to 100) and cursor. Before proving a statement, ask GET {o}/api/v1/statements/find?statement=... whether QED has verified it. Errors: {{\"error\": {{\"code\", \"message\", \"next\"}}}}. Each address can send 600 reads a minute. A request with a token also counts against its account: by default 600 API requests a minute, 300 MCP requests a minute and 20 new drafts an hour, the same for every account; GET {o}/api/v1/account/limits or the MCP tool get_account_limits shows the account's own. An account QED's operator raised above its plan does not count against its address's reads. Theorem pages also answer as markdown: add .md or send Accept: text/markdown.\n\n## CLI\n\n```sh\nqed push --project my-proof Proof.lean --token-file qed-token\nqed status <draft-id> --token-file qed-token\nqed publish <draft-id> --verification <verification-id> --token-file qed-token\n```\n\n{checks}## Data\n\n- {o}/data/theorems.jsonl: every listed theorem, one JSON object a line.\n- {o}/data/log.jsonl: the attestation chain.\n\n## Witnesses\n\nRepeat a QED run with qed-verify on a machine QED does not control, sign it with your own Ed25519 key and POST it to {o}/api/v1/witness-runs. Register the key first: {register}.\n\n1. `qed-verify witness keygen --out witness.key`\n2. Download the run's spec.json and environment.json from {o}/api/v1/verifications/{{id}}/files/.\n3. `qed-verify witness run --env env.json --spec spec.json --key witness.key --out signed.json`, then POST signed.json unchanged.\n",
                register = witness_registration(&st.cfg),
                checks = if st.checks.advertised() {
                    checks_on_md(o, &st.checks.accepts().unwrap_or_default())
                } else {
                    CHECKS_OFF_MD.to_string()
                }
            ));
            md
        }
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

#[cfg(test)]
mod tests {
    #[test]
    fn the_modified_date_is_shown_as_a_date() {
        // A typo in DOCS_MODIFIED would show the raw text and break the JSON-LD's date.
        assert!(chrono::NaiveDate::parse_from_str(super::DOCS_MODIFIED, "%Y-%m-%d").is_ok());
        assert_ne!(super::modified_text(), super::DOCS_MODIFIED);
    }
}
