//! The OpenAPI 3.1 document for `/api/v1`. Every schema is generated from the types the handlers
//! serialize (`crate::responses`) or deserialize (the request bodies), so the document cannot
//! describe a field the API does not send. `tests/site.rs` checks that every route is here, and
//! `tests/openapi.rs` checks real answers of a seeded server against these schemas.

use schemars::generate::{Contract, SchemaSettings};
use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Value, json};

use crate::api::{FindBody, StatementBatchBody, SubmissionBody, TheoremBatchBody};
use crate::pisa::CheckRequest;
use crate::responses as r;
use crate::select::{self, Required, Selectable};

/// The paths the document describes, as `(method, path)`, for the route test and the docs.
pub const PATHS: &[(&str, &str)] = &[
    ("get", "/api/v1/theorems"),
    ("post", "/api/v1/theorems/batch"),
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
    ("post", "/api/v1/submissions"),
    ("get", "/api/v1/submissions/{id}"),
    ("post", "/api/v1/check"),
    ("get", "/api/v1/statements/find"),
    ("post", "/api/v1/statements/find"),
    ("post", "/api/v1/statements/find/batch"),
    ("post", "/api/v1/witness-runs"),
    ("get", "/api/v1/status"),
    ("get", "/api/v1/version"),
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

/// The schema of a type as a standalone JSON Schema, with its definitions inlined and the marks
/// of `crate::select` still in it.
pub fn marked<T: JsonSchema>(contract: Contract) -> Value {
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

/// The schema of a type as a standalone JSON Schema, with its definitions inlined: what MCP's
/// `outputSchema` and `inputSchema` hold. `rule` says what a record's fields require.
pub fn standalone<T: JsonSchema>(contract: Contract, rule: Required) -> Value {
    let mut v = marked::<T>(contract);
    select::publish(&mut v, rule);
    v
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

/// The `fields` parameter of a read of `T` records: the names come from `T`'s schema.
fn fields_param<T: Selectable>() -> Value {
    let shape = T::shape();
    let always = if shape.always.is_empty() {
        String::new()
    } else {
        format!(" {} come in every answer.", select::words(&shape.always))
    };
    json!({
        "name": "fields", "in": "query", "required": false, "style": "form", "explode": false,
        "description": format!("Comma-separated fields of each {} to send; every field when left out. An unknown field is refused with 400 bad_request, and next lists the fields.{always}", shape.record),
        "schema": {"type": "array", "items": {"type": "string", "enum": shape.fields}}
    })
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
    let retry = json!({"Retry-After": {"description": "Seconds to wait before sending the request again", "schema": {"type": "integer", "minimum": 0}}});
    let mut busy = err(
        "The database or PISA did not answer, was busy, or stopped a request that cannot be narrowed (code unavailable). Send it again after Retry-After seconds.",
    );
    busy["headers"] = retry.clone();
    let mut limited = err("Rate limited (code rate_limited). Retry-After says when to send again.");
    limited["headers"] = retry;
    let common = json!({
        "400": err("The request is malformed; the message says how."),
        "429": limited,
        "503": busy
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
    let created = s.out::<r::SubmissionCreated>();
    let submission = s.out::<r::Submission>();
    let matches = s.out::<r::StatementMatches>();
    let checked = s.out::<r::CheckAnswer>();
    let witness = s.out::<r::WitnessPosted>();
    let status = s.out::<r::Status>();
    let version = s.out::<r::Version>();
    let theorem_batch = s.out::<r::TheoremBatch>();
    let statement_batch = s.out::<r::StatementBatch>();
    let submission_body = s.inp::<SubmissionBody>();
    let find_body = s.inp::<FindBody>();
    let check_body = s.inp::<CheckRequest>();
    let theorem_batch_body = s.inp::<TheoremBatchBody>();
    let statement_batch_body = s.inp::<StatementBatchBody>();
    let hash = json!({"type": "string", "pattern": "^[0-9a-fA-F]{64}$"});
    let paths = json!({
        "/api/v1/theorems": {"get": {
            "tags": ["theorems"], "operationId": "listTheorems", "summary": "Search or list verified theorems",
            "description": "Only verified and conditional theorems are returned. With words in q, results are ranked: the words match the start of a Lean name and the words of names, statements and docstrings, and QED ranks at most 2,000 matches. Without words, theorems come newest first, also when q holds only qualifiers. mentions keeps theorems whose statement, as Lean checked it, mentions every constant listed; the proof's constants never count. axiom keeps theorems that rest on every axiom listed. q also takes these, and project, status and field, as qualifiers: mentions:Real.sin project:mathlib. Each item's matched_by says what it matched; with mentions, mentions_unsearched counts listed theorems whose statement constants are not recorded. Both orders page by keyset cursor.",
            "parameters": [
                query("q", "Words, a Lean name or part of one, and qualifiers: mentions:, project:, status:, axiom:, field:", json!({"type": "string", "maxLength": 300})),
                query("project", "A project slug, such as mathlib", json!({"type": "string"})),
                query("field", "A field id from /api/v1/fields, such as mathematics/number-theory", json!({"type": "string"})),
                query("status", "verified or conditional", json!({"type": "string", "enum": ["verified", "conditional"]})),
                query("mentions", "Constants the statement must mention, every one: full Lean names separated by commas, at most 20, such as Real.sin,Real.pi. Write a part with a comma or a space as «…»", json!({"type": "string"})),
                query("axiom", "Axioms the theorem must rest on, every one: full Lean names separated by commas, at most 20", json!({"type": "string"})),
                query("limit", "At most 100", json!({"type": "integer", "minimum": 1, "maximum": 100, "default": 20})),
                query("sort", "Without words in q only: first_verified (new results first, the default) or last_verified (latest runs first)", json!({"type": "string", "enum": ["first_verified", "last_verified"]})),
                query("first_verified_after", "First verified at or after this day (2026-12-01) or time (RFC 3339)", json!({"type": "string"})),
                query("verified_after", "Last run at or after this day or time", json!({"type": "string"})),
                query("cursor", "next_cursor from the previous page", json!({"type": "string"})),
                fields_param::<r::TheoremItem>()
            ],
            "responses": with(json!({
                "200": ok("A page of theorems", page),
                "404": err("No such project, or no field, axiom or constant by that name (code not_found); next and did_you_mean say what exists"),
                "422": err("A search QED stopped at the statement timeout (code timeout); next says how to narrow it. There is no Retry-After: sent again unchanged, it will likely take as long")
            }))
        }},
        "/api/v1/theorems/batch": {"post": {
            "tags": ["theorems"], "operationId": "getTheorems", "summary": "Up to 100 theorems by project and name, one answer each",
            "description": "One answer per reference, in the order sent: the theorem's record with the fields that fields names, or {\"error\": {\"code\", \"message\", \"next\"}} for a reference QED has no theorem for. The batch counts one read per reference against the read limit; a batch that does not fit in what is left of the minute is refused whole with 429, and its message says how many reads are left.",
            "requestBody": request(theorem_batch_body),
            "responses": with(json!({"200": ok("One answer per reference", theorem_batch)}))
        }},
        "/api/v1/theorems/{project}/{name}": {"get": {
            "tags": ["theorems"], "operationId": "getTheorem", "summary": "One theorem with its statement, kernels, axioms, environment, runs, and how to use it in a Lake project",
            "parameters": [path_param("project", "Project slug"), path_param("name", "Full Lean name, percent-encoded"), fields_param::<r::TheoremRecord>()],
            "responses": with(json!({"200": ok("The theorem", record), "404": err("QED has no theorem by that name in that project")}))
        }},
        "/api/v1/verifications/{id}": {"get": {
            "tags": ["verifications"], "operationId": "getVerification", "summary": "One verification run with its steps, attestation and files",
            "parameters": [path_param("id", "Verification id (UUID)"), fields_param::<r::VerificationRecord>()],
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
            "parameters": [query("after", "Return entries with seq greater than this", json!({"type": "integer", "minimum": 0, "default": 0})), query("limit", "At most 1000", json!({"type": "integer", "minimum": 1, "maximum": 1000, "default": 100})), fields_param::<r::LogEntry>()],
            "responses": with(json!({"200": ok("Entries", entries)}))
        }},
        "/api/v1/log/entries/{seq}": {"get": {
            "tags": ["log"], "operationId": "getLogEntry", "summary": "One log entry",
            "parameters": [{"name": "seq", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}, fields_param::<r::LogEntry>()],
            "responses": with(json!({"200": ok("The entry", entry), "404": err("No such entry")}))
        }},
        "/api/v1/sources": {"get": {"tags": ["registry"], "operationId": "listSources", "summary": "Every source", "parameters": [fields_param::<r::Source>()], "responses": with(json!({"200": ok("Sources", sources)}))}},
        "/api/v1/sources/{id}": {"get": {"tags": ["registry"], "operationId": "getSource", "summary": "One source", "parameters": [path_param("id", "Source id, such as mathlib"), fields_param::<r::Source>()], "responses": with(json!({"200": ok("The source", source), "404": err("No such source")}))}},
        "/api/v1/projects": {"get": {"tags": ["registry"], "operationId": "listProjects", "summary": "Projects with verified theorems", "parameters": [fields_param::<r::Project>()], "responses": with(json!({"200": ok("Projects", projects)}))}},
        "/api/v1/projects/{slug}": {"get": {"tags": ["registry"], "operationId": "getProject", "summary": "One project", "parameters": [path_param("slug", "Project slug"), fields_param::<r::Project>()], "responses": with(json!({"200": ok("The project", project), "404": err("No such project")}))}},
        "/api/v1/fields": {"get": {"tags": ["registry"], "operationId": "listFields", "summary": "Fields and areas with counts", "parameters": [fields_param::<r::Field>()], "responses": with(json!({"200": ok("Fields", fields)}))}},
        "/api/v1/submissions": {"post": {
            "tags": ["submissions"], "operationId": "createSubmission", "summary": "Queue a public repository at a commit",
            "description": "QED builds the repository at the commit in a sandbox, replays it through the kernels of its toolchain and checks its axioms. A challenge and a solution sent as text are refused with code not_supported.",
            "requestBody": request(submission_body),
            "responses": with(json!({"202": ok("Queued, or already submitted", created), "422": err("A field is invalid (code invalid; error.fields says which and how to fix it), or the kind is not supported (code not_supported)")}))
        }},
        "/api/v1/submissions/{id}": {"get": {
            "tags": ["submissions"], "operationId": "getSubmission", "summary": "Where a submission stands",
            "parameters": [path_param("id", "submission_id"), fields_param::<r::Submission>()],
            "responses": with(json!({"200": ok("The submission", submission), "404": err("No such submission")}))
        }},
        "/api/v1/statements/find": {
            "get": {
                "tags": ["theorems"], "operationId": "findStatementGet", "summary": "Has this been proved already? (query form)",
                "parameters": [query("statement", "A Lean statement, with or without `theorem name`", json!({"type": "string", "maxLength": 20000})), query("type_sha256", "SHA-256 of the exported type", hash.clone()), query("statement_sha256", "SHA-256 of the statement: its type and every definition it uses", hash), query("limit", "Similar statements to return, at most 50", json!({"type": "integer", "minimum": 1, "maximum": 50, "default": 10})), fields_param::<r::MatchedItem>()],
                "responses": with(json!({"200": ok("Exact matches and the closest verified statements", matches.clone())}))
            },
            "post": {
                "tags": ["theorems"], "operationId": "findStatement", "summary": "Has this been proved already?",
                "description": "Exact matches by the statement's SHA-256, then the exported type's, then by statement text, then the closest verified statements. Check here before spending compute on a statement. It counts one read against the read limit, as GET does.",
                "requestBody": request(find_body),
                "responses": with(json!({"200": ok("Exact matches and the closest verified statements", matches)}))
            }
        },
        "/api/v1/statements/find/batch": {"post": {
            "tags": ["theorems"], "operationId": "findStatements", "summary": "Have these been proved already? Up to 50 statements, one answer each",
            "description": "One answer per statement, in the order sent: what POST /api/v1/statements/find answers for it, with at most limit similar statements (3 by default), or {\"error\": {\"code\", \"message\", \"next\"}} for a statement QED cannot look up. The batch counts one read per statement against the read limit; a batch that does not fit in what is left of the minute is refused whole with 429.",
            "requestBody": request(statement_batch_body),
            "responses": with(json!({"200": ok("One answer per statement", statement_batch)}))
        }},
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
        "/api/v1/status": {"get": {"tags": ["registry"], "operationId": "getStatus", "summary": "Queue, workers, PISA and the log", "responses": with(json!({"200": ok("Status", status)}))}},
        "/api/v1/version": {"get": {"tags": ["registry"], "operationId": "getVersion", "summary": "What this server was built from", "responses": {"200": json_body("The version", version)}}}
    });
    let mut doc = json!({
        "openapi": "3.1.0",
        "info": {
            "title": "QED REST API",
            "version": "1.0.0",
            "summary": "Lean theorems verified by QED: statements, kernel verdicts, runs and the signed log.",
            "description": "Every theorem listed by QED was verified by QED: a sandboxed build, an export of the compiled environment, a replay through the kernels of its Lean version, and an axiom check. The kernels that count differ by Lean version: each theorem's kernel_verdicts says which counted and which were advisory. QED checks the Lean statement and nothing about its informal meaning. Reads need no key. Errors are {\"error\": {\"code\", \"message\", \"next\"}}. Lists page with next_cursor. Every read of records takes fields, a comma-separated list of the fields to send; status and the date of the run behind it come in every answer. Limits per client address: 600 reads a minute, where a batch counts one read per reference or statement, 20 submissions an hour, 10 Lean checks a minute.",
            "license": {"name": "Apache-2.0", "identifier": "Apache-2.0"}
        },
        "servers": [{"url": origin}],
        "tags": [
            {"name": "theorems"}, {"name": "verifications"}, {"name": "log"}, {"name": "registry"}, {"name": "submissions"}, {"name": "checks"}
        ],
        "paths": paths,
        "components": {
            "headers": {
                "RateLimitLimit": {"description": "Requests allowed in the window", "schema": {"type": "integer"}},
                "RateLimitRemaining": {"description": "Requests left in the window", "schema": {"type": "integer"}},
                "RateLimitReset": {"description": "Seconds until the window resets", "schema": {"type": "integer"}}
            },
            "schemas": s.components()
        }
    });
    // A record that `fields` selects from requires only the fields it always sends.
    select::publish(&mut doc, Required::Fields);
    doc
}

/// The methods a path takes, with the path template that matches it, as `(method, template)`:
/// `/api/v1/theorems/batch` gives `("post", "/api/v1/theorems/batch")`. A theorem name takes the
/// rest of its path, slashes included.
pub fn methods_for(path: &str) -> Vec<(&'static str, &'static str)> {
    let got: Vec<&str> = path.split('/').collect();
    let fits = |template: &str| {
        let want: Vec<&str> = template.split('/').collect();
        let same = |w: &&str, g: &&str| w.starts_with('{') || w == g;
        if want.len() == got.len() && want.iter().zip(&got).all(|(w, g)| same(w, g)) {
            return true;
        }
        template.ends_with("/{name}")
            && got.len() > want.len()
            && want[..want.len() - 1]
                .iter()
                .zip(&got)
                .all(|(w, g)| same(w, g))
    };
    // A literal path (`/theorems/batch`) wins over a template (`/theorems/{project}/{name}`).
    let mut out: Vec<(&'static str, &'static str)> =
        PATHS.iter().filter(|(_, t)| fits(t)).copied().collect();
    if let Some(min) = out.iter().map(|(_, t)| t.matches('{').count()).min() {
        out.retain(|(_, t)| t.matches('{').count() == min);
    }
    out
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    /// The query parameters each operation declares are exactly those its route accepts
    /// (`api::PARAMS`, which refuses any other): a client generated from the document can pass
    /// every one, and none that is refused.
    #[test]
    fn every_route_declares_the_query_parameters_it_accepts() {
        let doc = super::document("https://qed.so");
        for (method, path) in super::PATHS {
            let declared: BTreeSet<&str> = doc["paths"][path][method]["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["in"] == "query")
                .filter_map(|p| p["name"].as_str())
                .collect();
            let route = path.trim_start_matches("/api/v1");
            let accepted: BTreeSet<&str> = crate::api::PARAMS
                .iter()
                // The router's `{*name}` is the document's `{name}`.
                .find(|(r, _)| r.replace("{*", "{") == route)
                .map(|(_, ps)| ps.iter().copied().collect())
                .unwrap_or_default();
            // A body carries a POST's input; its query may hold nothing the route refuses.
            if *method == "get" {
                assert_eq!(declared, accepted, "{method} {path}");
            } else {
                assert!(declared.is_subset(&accepted), "{method} {path}");
            }
        }
    }
}
