//! The OpenAPI 3.1 document for `/api/v1`. Every schema is generated from the types the handlers
//! serialize (`crate::responses`) or deserialize (the request bodies), so the document cannot
//! describe a field the API does not send. `tests/site.rs` checks that every route is here, and
//! `tests/openapi.rs` checks real answers of a seeded server against these schemas.

use schemars::generate::{Contract, SchemaSettings};
use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Value, json};

use crate::api::FindBody;
use crate::pisa::CheckRequest;
use crate::responses as r;

/// The paths the document describes, as `(method, path)`, for the route test and the docs.
pub const PATHS: &[(&str, &str)] = &[
    ("get", "/api/v1/theorems"),
    ("get", "/api/v1/theorems/{project}/{name}"),
    ("get", "/api/v1/verifications/{id}"),
    ("get", "/api/v1/verifications/{id}/steps/{n}/log"),
    ("get", "/api/v1/verifications/{id}/files/{name}"),
    ("get", "/api/v1/log/head"),
    ("get", "/api/v1/log/entries"),
    ("get", "/api/v1/log/entries/{seq}"),
    ("get", "/api/v1/sources"),
    ("get", "/api/v1/sources/{id}"),
    ("get", "/api/v1/projects"),
    ("get", "/api/v1/projects/{slug}"),
    ("get", "/api/v1/fields"),
    ("get", "/api/v1/suggest"),
    ("post", "/api/v1/submissions"),
    ("get", "/api/v1/submissions/{id}"),
    ("post", "/api/v1/check"),
    ("get", "/api/v1/statements/find"),
    ("post", "/api/v1/statements/find"),
    ("post", "/api/v1/witness-runs"),
    ("get", "/api/v1/status"),
    ("get", "/api/v1/version"),
    ("post", "/api/v1/native/projects/{project}/drafts"),
    ("get", "/api/v1/native/drafts/{id}"),
    ("get", "/api/v1/native/drafts/{id}/runs/{run}"),
    ("post", "/api/v1/native/drafts/{id}/publish"),
    ("get", "/api/v1/native/search"),
    ("get", "/api/v1/native/releases/{id}"),
    ("get", "/api/v1/native/releases/{id}/theorems/{name}"),
    ("post", "/api/v1/native/collections"),
    (
        "get",
        "/api/v1/native/collections/{account}/{slug}/{version}",
    ),
];

fn generator(contract: Contract) -> SchemaGenerator {
    SchemaSettings::draft2020_12()
        .with(|s| {
            s.definitions_path = "/components/schemas".into();
            s.meta_schema = None;
            s.contract = contract;
        })
        .into_generator()
}

/// The schemas of the responses and of the request bodies, collected as the document refers to
/// them.
struct Schemas {
    out: SchemaGenerator,
    inp: SchemaGenerator,
}

impl Schemas {
    fn new() -> Schemas {
        Schemas {
            out: generator(Contract::Serialize),
            inp: generator(Contract::Deserialize),
        }
    }
    /// A response body.
    fn out<T: JsonSchema>(&mut self) -> Value {
        self.out.subschema_for::<T>().to_value()
    }
    /// A request body.
    fn inp<T: JsonSchema>(&mut self) -> Value {
        self.inp.subschema_for::<T>().to_value()
    }
    fn components(mut self) -> Value {
        let mut all = self.out.take_definitions(true);
        all.extend(self.inp.take_definitions(true));
        Value::Object(all)
    }
}

/// The schema of a type as a standalone JSON Schema, with its definitions inlined: what MCP's
/// `outputSchema` and `inputSchema` hold.
pub fn standalone<T: JsonSchema>(contract: Contract) -> Value {
    SchemaSettings::draft2020_12()
        .with(|s| {
            s.inline_subschemas = true;
            s.meta_schema = None;
            s.contract = contract;
        })
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value()
}

fn json_body(desc: &str, schema: Value) -> Value {
    json!({"description": desc, "content": {"application/json": {"schema": schema}}})
}

fn text_body(desc: &str) -> Value {
    json!({"description": desc, "content": {"text/plain": {"schema": {"type": "string"}}}})
}

fn path_param(name: &str, desc: &str) -> Value {
    json!({"name": name, "in": "path", "required": true, "description": desc, "schema": {"type": "string"}})
}

fn query(name: &str, desc: &str, schema: Value) -> Value {
    json!({"name": name, "in": "query", "required": false, "description": desc, "schema": schema})
}

fn request(schema: Value) -> Value {
    json!({"required": true, "content": {"application/json": {"schema": schema}}})
}

pub fn document(origin: &str) -> Value {
    let mut s = Schemas::new();
    let error = s.out::<r::ErrorBody>();
    let err = |desc: &str| json_body(desc, error.clone());
    let rate = json!({"RateLimit-Limit": {"$ref": "#/components/headers/RateLimitLimit"}, "RateLimit-Remaining": {"$ref": "#/components/headers/RateLimitRemaining"}, "RateLimit-Reset": {"$ref": "#/components/headers/RateLimitReset"}});
    let ok = |desc: &str, schema: Value| {
        let mut b = json_body(desc, schema);
        b["headers"] = rate.clone();
        b
    };
    let common = json!({
        "400": err("The request is malformed; the message says how."),
        "429": err("Rate limited. Retry-After says when to send again."),
        "503": err("The database or PISA did not answer. Retry later.")
    });
    let with = |mut extra: Value| {
        if let (Some(e), Some(c)) = (extra.as_object_mut(), common.as_object()) {
            for (k, v) in c {
                e.entry(k.clone()).or_insert(v.clone());
            }
        }
        extra
    };
    let page = s.out::<r::TheoremList>();
    let record = s.out::<r::TheoremRecord>();
    let verification = s.out::<r::VerificationRecord>();
    let head = s.out::<r::LogHead>();
    let entries = s.out::<r::LogEntryPage>();
    let entry = s.out::<r::LogEntry>();
    let sources = s.out::<r::SourceList>();
    let source = s.out::<r::Source>();
    let projects = s.out::<r::ProjectList>();
    let project = s.out::<r::Project>();
    let fields = s.out::<r::FieldList>();
    let suggestions = s.out::<r::Suggestions>();
    let submission = s.out::<r::Submission>();
    let matches = s.out::<r::StatementMatches>();
    let checked = s.out::<r::CheckAnswer>();
    let witness = s.out::<r::WitnessPosted>();
    let status = s.out::<r::Status>();
    let version = s.out::<r::Version>();
    let find_body = s.inp::<FindBody>();
    let check_body = s.inp::<CheckRequest>();
    let hash = json!({"type": "string", "pattern": "^[0-9a-fA-F]{64}$"});
    let native_revision = s.inp::<qed_source::Revision>();
    let native_draft = s.out::<crate::native::DraftReply>();
    let native_run = s.out::<crate::native::DraftRunReply>();
    let publish_request = s.inp::<crate::native::PublishRequest>();
    let native_publication = s.out::<crate::native::PublishReply>();
    let native_release = s.out::<qed_core::db::native::Release>();
    let native_search = s.out::<crate::native_discovery::Page>();
    let native_proof_graph = s.out::<qed_core::db::native_graph::Graph>();
    let collection_manifest = s.inp::<qed_core::db::collections::Manifest>();
    let collection_publication = s.out::<crate::collections::Publication>();
    let collection_record = s.out::<crate::collections::Record>();
    let paths = json!({
        "/api/v1/theorems": {"get": {
            "tags": ["theorems"], "operationId": "listTheorems", "summary": "Search or list verified theorems",
            "description": "Only verified and conditional theorems are returned. With q, results are ranked: q matches the start of a Lean name and the words of names, statements and docstrings, and QED ranks at most 2,000 matches. Symbols and common words also match the tokens Lean names use for them, such as ≤ and le or divides and dvd. Quoted words must stand together and -word leaves a word out. When nothing matches, QED corrects misspelt words and says so in corrected_query. Without q, theorems come newest first. Both page by keyset cursor.",
            "parameters": [
                query("q", "Words, a Lean name or part of one", json!({"type": "string", "maxLength": 300})),
                query("as_typed", "true searches q only as written, without correcting a misspelt word", json!({"type": "boolean", "default": false})),
                query("project", "A project slug, such as mathlib", json!({"type": "string"})),
                query("field", "A field id from /api/v1/fields, such as mathematics/number-theory", json!({"type": "string"})),
                query("status", "verified or conditional", json!({"type": "string", "enum": ["verified", "conditional"]})),
                query("limit", "At most 100", json!({"type": "integer", "minimum": 1, "maximum": 100, "default": 20})),
                query("sort", "Without q only: first_verified (new results first, the default) or last_verified (latest runs first)", json!({"type": "string", "enum": ["first_verified", "last_verified"]})),
                query("first_verified_after", "First verified at or after this day (2026-12-01) or time (RFC 3339)", json!({"type": "string"})),
                query("verified_after", "Last run at or after this day or time", json!({"type": "string"})),
                query("cursor", "next_cursor from the previous page", json!({"type": "string"}))
            ],
            "responses": with(json!({"200": ok("A page of theorems", page)}))
        }},
        "/api/v1/theorems/{project}/{name}": {"get": {
            "tags": ["theorems"], "operationId": "getTheorem", "summary": "One theorem with its statement, kernels, axioms, environment and runs",
            "parameters": [path_param("project", "Project slug"), path_param("name", "Full Lean name, percent-encoded")],
            "responses": with(json!({"200": ok("The theorem", record), "404": err("QED has no theorem by that name in that project")}))
        }},
        "/api/v1/verifications/{id}": {"get": {
            "tags": ["verifications"], "operationId": "getVerification", "summary": "One verification run with its steps, attestation and files",
            "parameters": [path_param("id", "Verification id (UUID)")],
            "responses": with(json!({"200": ok("The run", verification), "404": err("No such verification")}))
        }},
        "/api/v1/verifications/{id}/steps/{n}/log": {"get": {
            "tags": ["verifications"], "operationId": "getStepLog", "summary": "One step's log as plain text",
            "parameters": [path_param("id", "Verification id"), path_param("n", "Step number, from 1")],
            "responses": with(json!({"200": text_body("The log. X-QED-Log-Truncated says whether QED kept all of it."), "404": err("No such step, or the step kept no log")}))
        }},
        "/api/v1/verifications/{id}/files/{name}": {"get": {
            "tags": ["verifications"], "operationId": "getRunFile", "summary": "A file of a run: spec.json and environment.json for a witness, or a submitted pair's sources",
            "parameters": [path_param("id", "Verification id"), path_param("name", "A name from the run's files: spec.json, environment.json, Challenge.lean or Solution.lean")],
            "responses": with(json!({"200": {"description": "The file: JSON for spec.json and environment.json, else text", "content": {"application/json": {"schema": {"type": "object"}}, "text/plain": {"schema": {"type": "string"}}}}, "404": err("No such file; the message lists the run's files")}))
        }},
        "/api/v1/log/head": {"get": {
            "tags": ["log"], "operationId": "getLogHead", "summary": "The newest signed head of the log",
            "responses": with(json!({"200": ok("The head", head), "404": err("No head is signed yet")}))
        }},
        "/api/v1/log/entries": {"get": {
            "tags": ["log"], "operationId": "listLogEntries", "summary": "Log entries after a position, oldest first",
            "parameters": [query("after", "Return entries with seq greater than this", json!({"type": "integer", "minimum": 0, "default": 0})), query("limit", "At most 1000", json!({"type": "integer", "minimum": 1, "maximum": 1000, "default": 100}))],
            "responses": with(json!({"200": ok("Entries", entries)}))
        }},
        "/api/v1/log/entries/{seq}": {"get": {
            "tags": ["log"], "operationId": "getLogEntry", "summary": "One log entry",
            "parameters": [{"name": "seq", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}],
            "responses": with(json!({"200": ok("The entry", entry), "404": err("No such entry")}))
        }},
        "/api/v1/sources": {"get": {"tags": ["registry"], "operationId": "listSources", "summary": "Every source", "responses": with(json!({"200": ok("Sources", sources)}))}},
        "/api/v1/sources/{id}": {"get": {"tags": ["registry"], "operationId": "getSource", "summary": "One source", "parameters": [path_param("id", "Source id, such as mathlib")], "responses": with(json!({"200": ok("The source", source), "404": err("No such source")}))}},
        "/api/v1/projects": {"get": {"tags": ["registry"], "operationId": "listProjects", "summary": "Projects with verified theorems", "responses": with(json!({"200": ok("Projects", projects)}))}},
        "/api/v1/projects/{slug}": {"get": {"tags": ["registry"], "operationId": "getProject", "summary": "One project", "parameters": [path_param("slug", "Project slug")], "responses": with(json!({"200": ok("The project", project), "404": err("No such project")}))}},
        "/api/v1/fields": {"get": {"tags": ["registry"], "operationId": "listFields", "summary": "Fields and areas with counts", "responses": with(json!({"200": ok("Fields", fields)}))}},
        "/api/v1/suggest": {"get": {
            "tags": ["theorems"], "operationId": "suggest", "summary": "Suggestions while someone types a search",
            "description": "Searches that complete q, theorems whose Lean name matches it, fields whose names match it, and statement search when q reads as a Lean statement. Each part reads a bounded number of rows, so it is fast enough for every key press.",
            "parameters": [query("q", "What has been typed so far", json!({"type": "string", "maxLength": 120}))],
            "responses": with(json!({"200": ok("Suggestions", suggestions)}))
        }},
        "/api/v1/submissions": {"post": {
            "tags": ["submissions"], "operationId": "createSubmission", "summary": "Retired repository submission",
            "description": "Upload Lean source with the native draft endpoint or use the browser workspace.",
            "deprecated": true,
            "responses": with(json!({"410": err("Repository submissions have ended (code submission_retired)")}))
        }},
        "/api/v1/submissions/{id}": {"get": {
            "tags": ["submissions"], "operationId": "getSubmission", "summary": "Where a submission stands",
            "parameters": [path_param("id", "submission_id")],
            "responses": with(json!({"200": ok("The submission", submission), "404": err("No such submission")}))
        }},
        "/api/v1/statements/find": {
            "get": {
                "tags": ["theorems"], "operationId": "findStatementGet", "summary": "Has this been proved already? (query form)",
                "parameters": [query("statement", "A Lean statement, with or without `theorem name`", json!({"type": "string", "maxLength": 20000})), query("type_sha256", "SHA-256 of the exported type", hash.clone()), query("statement_sha256", "SHA-256 of the statement: its type and every definition it uses", hash), query("limit", "Similar statements to return, at most 50", json!({"type": "integer", "minimum": 1, "maximum": 50, "default": 10}))],
                "responses": with(json!({"200": ok("Exact matches and the closest verified statements", matches.clone())}))
            },
            "post": {
                "tags": ["theorems"], "operationId": "findStatement", "summary": "Has this been proved already?",
                "description": "Exact matches by the statement's SHA-256, then the exported type's, then by statement text, then the closest verified statements. Check here before spending compute on a statement.",
                "requestBody": request(find_body),
                "responses": with(json!({"200": ok("Exact matches and the closest verified statements", matches)}))
            }
        },
        "/api/v1/check": {"post": {
            "tags": ["checks"], "operationId": "checkLean", "summary": "Check one Lean file through PISA",
            "description": "A quick check by PISA. QED does not list or log the result. The result is PISA's check result with a note added. A server with no Lean checker configured answers 503 not_available; GET /api/v1/status says so in pisa.status.",
            "requestBody": request(check_body),
            "responses": with(json!({"200": json_body("PISA's check result", checked)}))
        }},
        "/api/v1/witness-runs": {"post": {
            "tags": ["verifications"], "operationId": "postWitnessRun", "summary": "Post a signed witness run",
            "description": "The qed.witness-run/v1 file qed-verify writes, unchanged. QED verifies its signature against a registered key and compares it with its latest run of the same subject.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object"}}}},
            "responses": with(json!({"201": json_body("Stored, with the agreement", witness), "409": err("This run was received before (code duplicate)."), "422": err("The key is not registered (unknown_witness; next says how to register it) or the signature or seal does not hold (refused).")}))
        }},
        "/api/v1/native/projects/{project}/drafts": {"post": {
            "tags": ["native projects"], "operationId": "pushNativeDraft",
            "summary": "Queue verification of a private QED revision",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("project", "slug")],
            "requestBody": request(native_revision),
            "responses": with(json!({"200": json_body("Existing draft", native_draft.clone()),
                                      "202": json_body("Queued draft", native_draft.clone()),
                                      "401": err("A current QED access token is required"),
                                      "422": err("Unsupported toolchain or invalid revision")}))
        }},
        "/api/v1/native/drafts/{id}": {"get": {
            "tags": ["native projects"], "operationId": "getNativeDraft",
            "summary": "Read the status of a QED draft you own",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("id", "submission_id")],
            "responses": with(json!({"200": json_body("Private draft status", native_draft),
                                      "401": err("A current QED access token is required"),
                                      "404": err("Draft not found")}))
        }},
        "/api/v1/native/drafts/{id}/runs/{run}": {"get": {
            "tags": ["native projects"], "operationId": "getNativeRun",
            "summary": "Read a private run and its steps",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("id", "submission_id"), path_param("run", "verification_id")],
            "responses": with(json!({"200": json_body("Private run", native_run),
                                      "401": err("A current QED access token is required"),
                                      "404": err("Run not found")}))
        }},
        "/api/v1/native/drafts/{id}/publish": {"post": {
            "tags": ["native projects"], "operationId": "publishNativeDraft",
            "summary": "Publish an exact passing verification",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("id", "submission_id")],
            "requestBody": request(publish_request),
            "responses": with(json!({"200": json_body("Published revision and link", native_publication),
                                      "401": err("A current QED access token is required"),
                                      "404": err("Draft not found"),
                                      "409": err("The passing verification changed or this revision was already published"),
                                      "422": err("This verification had no theorem QED can list")}))
        }},
        "/api/v1/native/search": {"get": {
            "tags": ["native projects"], "operationId": "searchNativeProofs",
            "summary": "Search theorems in published QED releases",
            "parameters": [
                {"name": "q", "in": "query", "required": true, "schema": {"type": "string", "minLength": 1, "maxLength": 300}},
                query("status", "Verification status", json!({"type": "string", "enum": ["verified", "conditional"]})),
                query("limit", "Results per page", json!({"type": "integer", "minimum": 1, "maximum": 100, "default": 10})),
                query("cursor", "Cursor returned by the previous page", json!({"type": "string"}))
            ],
            "responses": with(json!({"200": ok("Theorems and their exact releases", native_search),
                                      "400": err("Invalid search parameters")}))
        }},
        "/api/v1/native/releases/{id}": {"get": {
            "tags": ["native projects"], "operationId": "getNativeRelease",
            "summary": "Download a published native revision and its attestation",
            "parameters": [path_param("id", "submission_id")],
            "responses": with(json!({"200": ok("Published revision", native_release),
                                      "404": err("Release not found")}))
        }},
        "/api/v1/native/releases/{id}/theorems/{name}": {"get": {
            "tags": ["native projects"], "operationId": "getNativeProofGraph",
            "summary": "Read a theorem and its connections in an exact release",
            "parameters": [path_param("id", "Release UUID"), path_param("name", "Exact Lean name")],
            "responses": with(json!({"200": ok("Published theorem and its connections", native_proof_graph),
                                      "404": err("Theorem not found in the release")}))
        }},
        "/api/v1/native/collections": {"post": {
            "tags": ["native projects"], "operationId": "publishCollection",
            "summary": "Publish an ordered collection of public QED revisions",
            "security": [{"qedAccessToken": []}],
            "requestBody": request(collection_manifest),
            "responses": with(json!({"200": json_body("Identical collection release", collection_publication.clone()),
                                      "201": json_body("New collection release", collection_publication),
                                      "401": err("A current QED access token is required"),
                                      "409": err("The version already exists with different contents"),
                                      "422": err("One or more revisions are unavailable")}))
        }},
        "/api/v1/native/collections/{account}/{slug}/{version}": {"get": {
            "tags": ["native projects"], "operationId": "getCollectionRelease",
            "summary": "Read a collection release and the status of its exact revisions",
            "parameters": [path_param("account", "QED account"), path_param("slug", "Collection name"), path_param("version", "Collection version")],
            "responses": with(json!({"200": ok("The collection release", collection_record),
                                      "404": err("Collection release not found")}))
        }},
        "/api/v1/status": {"get": {"tags": ["registry"], "operationId": "getStatus", "summary": "Queue, workers, PISA and the log", "responses": with(json!({"200": ok("Status", status)}))}},
        "/api/v1/version": {"get": {"tags": ["registry"], "operationId": "getVersion", "summary": "What this server was built from", "responses": {"200": json_body("The version", version)}}}
    });
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "QED REST API",
            "version": "1.0.0",
            "summary": "Lean theorems verified by QED: statements, kernel verdicts, runs and the signed log.",
            "description": "Every theorem listed by QED was verified by QED: a sandboxed build, an export of the compiled environment, a replay through the kernels of its Lean version, and an axiom check. The kernels that count differ by Lean version: each theorem's kernel_verdicts says which counted and which were advisory. QED checks the Lean statement and nothing about its informal meaning. Reads need no key. Errors are {\"error\": {\"code\", \"message\", \"next\"}}. Lists page with next_cursor. Each client address can send 600 reads and 10 Lean checks a minute. Each account can upload 20 drafts an hour.",
            "license": {"name": "Apache-2.0", "identifier": "Apache-2.0"}
        },
        "servers": [{"url": origin}],
        "tags": [
            {"name": "theorems"}, {"name": "verifications"}, {"name": "log"}, {"name": "registry"}, {"name": "submissions"}, {"name": "checks"}
        ],
        "paths": paths,
        "components": {
            "securitySchemes": {"qedAccessToken": {"type": "http", "scheme": "bearer"}},
            "headers": {
                "RateLimitLimit": {"description": "Requests allowed in the window", "schema": {"type": "integer"}},
                "RateLimitRemaining": {"description": "Requests left in the window", "schema": {"type": "integer"}},
                "RateLimitReset": {"description": "Seconds until the window resets", "schema": {"type": "integer"}}
            },
            "schemas": s.components()
        }
    })
}

/// The summary of each operation, as `(method, path, summary)`, for the markdown docs.
pub fn summaries(origin: &str) -> Vec<(String, String, String)> {
    let doc = document(origin);
    let mut out = Vec::new();
    for (method, path) in PATHS {
        let summary = doc["paths"][path][method]["summary"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        out.push((method.to_uppercase(), path.to_string(), summary));
    }
    out
}
