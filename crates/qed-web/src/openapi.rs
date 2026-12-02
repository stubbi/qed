//! The OpenAPI 3.1 document for `/api/v1`, written by hand. A test checks that every route of
//! the API router appears here.

use serde_json::{Value, json};

fn err(desc: &str) -> Value {
    json!({"description": desc, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Error"}}}})
}

fn ok(desc: &str, schema: &str) -> Value {
    json!({"description": desc, "headers": {"RateLimit-Limit": {"$ref": "#/components/headers/RateLimitLimit"}, "RateLimit-Remaining": {"$ref": "#/components/headers/RateLimitRemaining"}, "RateLimit-Reset": {"$ref": "#/components/headers/RateLimitReset"}},
           "content": {"application/json": {"schema": {"$ref": format!("#/components/schemas/{schema}")}}}})
}

fn path_param(name: &str, desc: &str) -> Value {
    json!({"name": name, "in": "path", "required": true, "description": desc, "schema": {"type": "string"}})
}

fn query(name: &str, desc: &str, schema: Value) -> Value {
    json!({"name": name, "in": "query", "required": false, "description": desc, "schema": schema})
}

/// The paths the document describes, as `(method, path)`, for the route test.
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
    ("post", "/api/v1/submissions"),
    ("get", "/api/v1/submissions/{id}"),
    ("post", "/api/v1/check"),
    ("get", "/api/v1/statements/find"),
    ("post", "/api/v1/statements/find"),
    ("post", "/api/v1/witness-runs"),
    ("get", "/api/v1/status"),
];

pub fn document(origin: &str) -> Value {
    let common = json!({"400": err("The request is malformed; the message says how."), "429": err("Rate limited. Retry-After says when to send again."), "503": err("The database or PISA did not answer. Retry later.")});
    let with = |mut extra: Value| {
        if let (Some(e), Some(c)) = (extra.as_object_mut(), common.as_object()) {
            for (k, v) in c {
                e.entry(k.clone()).or_insert(v.clone());
            }
        }
        extra
    };
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "QED REST API",
            "version": "1.0.0",
            "summary": "Lean theorems verified by QED: statements, kernel verdicts, runs and the signed log.",
            "description": "Every theorem listed by QED was verified by QED: a sandboxed build, an export of the compiled environment, a replay through six kernels and an axiom check. QED checks the Lean statement and nothing about its informal meaning. Reads need no key. Errors are {\"error\": {\"code\", \"message\", \"next\"}}. Lists page with next_cursor. Limits per client address: 600 reads a minute, 20 submissions an hour, 10 Lean checks a minute.",
            "license": {"name": "Apache-2.0", "identifier": "Apache-2.0"}
        },
        "servers": [{"url": origin}],
        "tags": [
            {"name": "theorems"}, {"name": "verifications"}, {"name": "log"}, {"name": "registry"}, {"name": "submissions"}, {"name": "checks"}
        ],
        "paths": {
            "/api/v1/theorems": {"get": {
                "tags": ["theorems"], "operationId": "listTheorems", "summary": "Search or list verified theorems",
                "description": "Only verified and conditional theorems are returned. With q, results are ranked: q matches the start of a Lean name and the words of names, statements and docstrings, and QED ranks at most 2,000 matches. Without q, theorems come newest first. Both page by keyset cursor.",
                "parameters": [
                    query("q", "Words, a Lean name or part of one", json!({"type": "string", "maxLength": 300})),
                    query("project", "A project slug, such as mathlib", json!({"type": "string"})),
                    query("field", "A field id from /api/v1/fields, such as mathematics/number-theory", json!({"type": "string"})),
                    query("status", "verified or conditional", json!({"type": "string", "enum": ["verified", "conditional"]})),
                    query("limit", "At most 100", json!({"type": "integer", "minimum": 1, "maximum": 100, "default": 20})),
                    query("sort", "Without q only: first_verified (new results first, the default) or last_verified (latest runs first)", json!({"type": "string", "enum": ["first_verified", "last_verified"]})),
                    query("first_verified_after", "First verified at or after this day (2026-12-01) or time (RFC 3339)", json!({"type": "string"})),
                    query("verified_after", "Last run at or after this day or time", json!({"type": "string"})),
                    query("cursor", "next_cursor from the previous page", json!({"type": "string"}))
                ],
                "responses": with(json!({"200": ok("A page of theorems", "TheoremPage")}))
            }},
            "/api/v1/theorems/{project}/{name}": {"get": {
                "tags": ["theorems"], "operationId": "getTheorem", "summary": "One theorem with its statement, kernels, axioms, environment and runs",
                "parameters": [path_param("project", "Project slug"), path_param("name", "Full Lean name, percent-encoded")],
                "responses": with(json!({"200": ok("The theorem", "Theorem"), "404": err("QED has no theorem by that name in that project")}))
            }},
            "/api/v1/verifications/{id}": {"get": {
                "tags": ["verifications"], "operationId": "getVerification", "summary": "One verification run with its steps and attestation",
                "parameters": [path_param("id", "Verification id (UUID)")],
                "responses": with(json!({"200": ok("The run", "Verification"), "404": err("No such verification")}))
            }},
            "/api/v1/verifications/{id}/steps/{n}/log": {"get": {
                "tags": ["verifications"], "operationId": "getStepLog", "summary": "One step's log as plain text",
                "parameters": [path_param("id", "Verification id"), path_param("n", "Step number, from 1")],
                "responses": with(json!({"200": {"description": "The log. X-QED-Log-Truncated says whether QED kept all of it.", "content": {"text/plain": {"schema": {"type": "string"}}}}, "404": err("No such step, or the step kept no log")}))
            }},
            "/api/v1/verifications/{id}/files/{name}": {"get": {
                "tags": ["verifications"], "operationId": "getPairFile", "summary": "A submitted pair's challenge or solution file",
                "parameters": [path_param("id", "Verification id"), path_param("name", "Challenge.lean or Solution.lean")],
                "responses": with(json!({"200": {"description": "The file", "content": {"text/plain": {"schema": {"type": "string"}}}}, "404": err("No such file")}))
            }},
            "/api/v1/log/head": {"get": {
                "tags": ["log"], "operationId": "getLogHead", "summary": "The newest signed head of the log",
                "responses": with(json!({"200": ok("The head", "LogHead"), "404": err("No head is signed yet")}))
            }},
            "/api/v1/log/entries": {"get": {
                "tags": ["log"], "operationId": "listLogEntries", "summary": "Log entries after a position, oldest first",
                "parameters": [query("after", "Return entries with seq greater than this", json!({"type": "integer", "minimum": 0, "default": 0})), query("limit", "At most 1000", json!({"type": "integer", "minimum": 1, "maximum": 1000, "default": 100}))],
                "responses": with(json!({"200": ok("Entries", "LogEntryPage")}))
            }},
            "/api/v1/log/entries/{seq}": {"get": {
                "tags": ["log"], "operationId": "getLogEntry", "summary": "One log entry",
                "parameters": [{"name": "seq", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}],
                "responses": with(json!({"200": ok("The entry", "LogEntry"), "404": err("No such entry")}))
            }},
            "/api/v1/sources": {"get": {"tags": ["registry"], "operationId": "listSources", "summary": "Every source", "responses": with(json!({"200": ok("Sources", "SourceList")}))}},
            "/api/v1/sources/{id}": {"get": {"tags": ["registry"], "operationId": "getSource", "summary": "One source", "parameters": [path_param("id", "Source id, such as mathlib")], "responses": with(json!({"200": ok("The source", "Source"), "404": err("No such source")}))}},
            "/api/v1/projects": {"get": {"tags": ["registry"], "operationId": "listProjects", "summary": "Projects with verified theorems", "responses": with(json!({"200": ok("Projects", "ProjectList")}))}},
            "/api/v1/projects/{slug}": {"get": {"tags": ["registry"], "operationId": "getProject", "summary": "One project", "parameters": [path_param("slug", "Project slug")], "responses": with(json!({"200": ok("The project", "Project"), "404": err("No such project")}))}},
            "/api/v1/fields": {"get": {"tags": ["registry"], "operationId": "listFields", "summary": "Fields and areas with counts", "responses": with(json!({"200": ok("Fields", "FieldList")}))}},
            "/api/v1/submissions": {"post": {
                "tags": ["submissions"], "operationId": "createSubmission", "summary": "Queue a repository at a commit, or a challenge and a solution",
                "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/SubmissionRequest"}}}},
                "responses": with(json!({"202": ok("Queued, or already submitted", "SubmissionCreated"), "422": err("A field is invalid; error.fields says which and how to fix it")}))
            }},
            "/api/v1/submissions/{id}": {"get": {
                "tags": ["submissions"], "operationId": "getSubmission", "summary": "Where a submission stands",
                "parameters": [path_param("id", "submission_id")],
                "responses": with(json!({"200": ok("The submission", "Submission"), "404": err("No such submission")}))
            }},
            "/api/v1/statements/find": {
                "get": {
                    "tags": ["theorems"], "operationId": "findStatementGet", "summary": "Has this been proved already? (query form)",
                    "parameters": [query("statement", "A Lean statement, with or without `theorem name`", json!({"type": "string", "maxLength": 20000})), query("type_sha256", "SHA-256 of the exported type", json!({"type": "string", "pattern": "^[0-9a-fA-F]{64}$"})), query("statement_sha256", "SHA-256 of the statement: its type and every definition it uses", json!({"type": "string", "pattern": "^[0-9a-fA-F]{64}$"})), query("limit", "Similar statements to return, at most 50", json!({"type": "integer", "minimum": 1, "maximum": 50, "default": 10}))],
                    "responses": with(json!({"200": ok("Exact matches and the closest verified statements", "StatementMatches")}))
                },
                "post": {
                    "tags": ["theorems"], "operationId": "findStatement", "summary": "Has this been proved already?",
                    "description": "Exact matches by the exported type's SHA-256, then by statement text, then the closest verified statements. Check here before spending compute on a statement.",
                    "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/FindStatement"}}}},
                    "responses": with(json!({"200": ok("Exact matches and the closest verified statements", "StatementMatches")}))
                }
            },
            "/api/v1/check": {"post": {
                "tags": ["checks"], "operationId": "checkLean", "summary": "Check one Lean file through PISA",
                "description": "A quick check by PISA. QED does not list or log the result. The result is PISA's check result with a note added.",
                "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/CheckRequest"}}}},
                "responses": with(json!({"200": {"description": "PISA's check result", "content": {"application/json": {"schema": {"type": "object"}}}}}))
            }},
            "/api/v1/witness-runs": {"post": {
                "tags": ["verifications"], "operationId": "postWitnessRun", "summary": "Post a signed witness run",
                "description": "The qed.witness-run/v1 file qed-verify writes, unchanged. QED verifies its signature against a registered key and compares it with its latest run of the same subject.",
                "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object"}}}},
                "responses": with(json!({"201": {"description": "Stored, with the agreement: agree, partial, disagree, different_subject or no_qed_run", "content": {"application/json": {"schema": {"type": "object"}}}}, "409": err("This run was received before (code duplicate)."), "422": err("The key is not registered (unknown_witness) or the signature or seal does not hold (refused).")}))
            }},
            "/api/v1/status": {"get": {"tags": ["registry"], "operationId": "getStatus", "summary": "Queue, workers, PISA and the log", "responses": with(json!({"200": ok("Status", "Status")}))}}
        },
        "components": {
            "headers": {
                "RateLimitLimit": {"description": "Requests allowed in the window", "schema": {"type": "integer"}},
                "RateLimitRemaining": {"description": "Requests left in the window", "schema": {"type": "integer"}},
                "RateLimitReset": {"description": "Seconds until the window resets", "schema": {"type": "integer"}}
            },
            "schemas": {
                "Error": {"type": "object", "required": ["error"], "properties": {"error": {"type": "object", "required": ["code", "message", "next"], "properties": {
                    "code": {"type": "string", "enum": ["bad_request", "not_found", "invalid", "rate_limited", "unavailable", "internal"]},
                    "message": {"type": "string", "description": "What went wrong"},
                    "next": {"type": "string", "description": "What to do next"},
                    "fields": {"type": "array", "items": {"type": "object", "properties": {"field": {"type": "string"}, "code": {"type": "string"}, "message": {"type": "string"}, "next": {"type": "string"}}}}
                }}}},
                "Kernel": {"type": "object", "properties": {"name": {"type": "string", "enum": ["Lean default", "Lean paranoid", "nanoda", "lean4lean", "con-leche", "con-ron"]}, "verdict": {"type": "string", "enum": ["accepted", "rejected", "no_verdict", "not_run"]}, "recorded": {"type": "string"}, "version": {"type": ["string", "null"]}, "seconds": {"type": ["number", "null"]}}},
                "TheoremItem": {"type": "object", "description": "A theorem as every list, search and lookup returns it; get_theorem adds fields.", "properties": {"project": {"type": "string"}, "name": {"type": "string"}, "slug": {"type": "string", "description": "{project}/{name}, the stable id"}, "url": {"type": "string"}, "api_url": {"type": "string"}, "status": {"type": "string", "enum": ["verified", "conditional", "failed", "pending", "incomplete", "unchecked"]}, "statement": {"type": "string", "description": "The declaration as Lean checked it"}, "module": {"type": ["string", "null"]}, "first_verified_at": {"type": ["string", "null"], "format": "date-time"}, "last_verified_at": {"type": ["string", "null"], "format": "date-time"}, "kernels_accepted": {"type": "integer"}, "kernels": {"type": "integer"}, "nonstandard_axioms": {"type": "array", "items": {"type": "string"}}, "verification": {"type": ["object", "null"], "properties": {"id": {"type": "string", "format": "uuid"}, "url": {"type": "string"}, "api_url": {"type": "string"}}}}},
                "TheoremPage": {"type": "object", "properties": {"items": {"type": "array", "items": {"$ref": "#/components/schemas/TheoremItem"}}, "total": {"type": ["integer", "null"], "description": "Matches ranked (at most 2,000) for a search; the project's or field's count for a list; null when QED cannot count cheaply."}, "total_is_lower_bound": {"type": "boolean", "description": "True when more theorems match than were ranked. Add a word or a filter."}, "order": {"type": "string", "enum": ["relevance", "first_verified", "last_verified"]}, "matched": {"type": ["string", "null"], "enum": ["every word", "some words", null], "description": "some words when no theorem matched every word of q; null without q."}, "similar_in_meaning": {"type": "array", "items": {"$ref": "#/components/schemas/TheoremItem"}, "description": "With q, on the first page: theorems PISA's search by meaning finds, with the same filters."}, "next_cursor": {"type": ["string", "null"], "description": "Pass back as cursor, with the same q and filters, for the next page. Cursors are keyset positions and stay valid as theorems are added."}}},
                "Theorem": {"type": "object", "properties": {
                    "name": {"type": "string"}, "project": {"type": "string"}, "url": {"type": "string"}, "listed": {"type": "boolean"},
                    "status": {"type": "string", "enum": ["verified", "conditional", "failed", "pending", "incomplete", "unchecked"]}, "note": {"type": "string"},
                    "statement": {"type": "string", "description": "The Lean statement as QED shows it"}, "type": {"type": ["string", "null"]}, "type_sha256": {"type": ["string", "null"]}, "statement_sha256": {"type": ["string", "null"]},
                    "docstring": {"type": ["string", "null"], "description": "The author's docstring"}, "module": {"type": ["string", "null"]}, "file": {"type": ["string", "null"]}, "line": {"type": ["integer", "null"]}, "source_url": {"type": ["string", "null"]},
                    "axioms": {"type": "array", "items": {"type": "string"}}, "nonstandard_axioms": {"type": "array", "items": {"type": "string"}},
                    "kernels": {"type": "array", "items": {"$ref": "#/components/schemas/Kernel"}},
                    "verified_at": {"type": ["string", "null"], "format": "date-time"}, "verification": {"type": ["object", "null"]}, "environment": {"type": "object"}, "commit": {"type": ["string", "null"]},
                    "project_info": {"type": "object"}, "source": {"type": "object"}, "uses_listed": {"type": "array"}, "uses": {"type": "array", "items": {"type": "string"}}, "used_by": {"type": "object"}, "runs": {"type": "array"}, "badge": {"type": "string"}
                }},
                "Step": {"type": "object", "properties": {"index": {"type": "integer"}, "key": {"type": "string"}, "name": {"type": "string"}, "status": {"type": "string", "enum": ["passed", "failed", "fault", "running", "queued", "skipped"]}, "exit_code": {"type": ["integer", "null"]}, "seconds": {"type": ["number", "null"]}, "image_digest": {"type": ["string", "null"]}, "outputs": {"type": "object"}, "log_truncated": {"type": "boolean"}, "log_url": {"type": "string"}}},
                "Verification": {"type": "object", "properties": {"id": {"type": "string", "format": "uuid"}, "url": {"type": "string"}, "result": {"type": "string", "enum": ["pass", "fail", "fault"]}, "reason": {"type": ["string", "null"]}, "fixture": {"type": "boolean"}, "started_at": {"type": "string"}, "finished_at": {"type": "string"}, "subject": {"type": "object"}, "environment": {"type": "object"}, "kernels": {"type": "array", "items": {"$ref": "#/components/schemas/Kernel"}}, "steps": {"type": "array", "items": {"$ref": "#/components/schemas/Step"}}, "attestation_sha256": {"type": "string"}, "attestation": {"type": "object"}, "log": {"type": "object"}, "head": {"oneOf": [{"$ref": "#/components/schemas/LogHead"}, {"type": "null"}]}, "witnesses": {"type": "array"}}},
                "LogHead": {"type": "object", "properties": {"seq": {"type": "integer"}, "head": {"type": "string"}, "key_id": {"type": "string"}, "signature": {"type": "string", "description": "Ed25519 over signed_message, hex"}, "signature_base64": {"type": "string"}, "signed_message": {"type": "string"}, "signature_valid": {"type": ["boolean", "null"]}, "rekor": {"type": ["object", "null"]}, "public_key_url": {"type": "string"}}},
                "LogEntry": {"type": "object", "properties": {"seq": {"type": "integer"}, "prev": {"type": "string"}, "attestation_sha256": {"type": "string"}, "entry_sha256": {"type": "string"}, "verification_id": {"type": "string"}, "result": {"type": "string"}, "logged_at": {"type": "string"}, "fixture": {"type": "boolean"}}},
                "LogEntryPage": {"type": "object", "properties": {"entries": {"type": "array", "items": {"$ref": "#/components/schemas/LogEntry"}}, "next_after": {"type": ["integer", "null"]}, "hash": {"type": "string"}}},
                "Source": {"type": "object", "properties": {"id": {"type": "string"}, "name": {"type": "string"}, "kind": {"type": "string"}, "url": {"type": ["string", "null"]}, "licence": {"type": ["string", "null"]}, "verified_theorems": {"type": "integer"}, "candidates": {"type": "object"}}},
                "SourceList": {"type": "object", "properties": {"items": {"type": "array", "items": {"$ref": "#/components/schemas/Source"}}}},
                "Project": {"type": "object", "properties": {"slug": {"type": "string"}, "name": {"type": "string"}, "source": {"type": "string"}, "repository": {"type": ["string", "null"]}, "licence": {"type": ["string", "null"]}, "verified_theorems": {"type": "integer"}, "latest_commit": {"type": ["string", "null"]}}},
                "ProjectList": {"type": "object", "properties": {"items": {"type": "array", "items": {"$ref": "#/components/schemas/Project"}}}},
                "FieldList": {"type": "object", "properties": {"items": {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}, "name": {"type": "string"}, "parent": {"type": ["string", "null"]}, "verified_theorems": {"type": "integer"}}}}}},
                "SubmissionRequest": {"oneOf": [
                    {"type": "object", "required": ["kind", "repository", "commit"], "properties": {"kind": {"const": "repository"}, "repository": {"type": "string", "format": "uri", "description": "https URL on github.com, gitlab.com, codeberg.org, git.sr.ht or bitbucket.org"}, "commit": {"type": "string", "pattern": "^[0-9a-fA-F]{40}([0-9a-fA-F]{24})?$"}}},
                    {"type": "object", "required": ["kind", "challenge", "solution"], "properties": {"kind": {"const": "pair"}, "challenge": {"type": "string", "maxLength": 262144}, "solution": {"type": "string", "maxLength": 262144}}}
                ]},
                "SubmissionCreated": {"type": "object", "properties": {"submission_id": {"type": "string", "format": "uuid"}, "candidate_id": {"type": "string", "format": "uuid"}, "state": {"type": "string"}, "already_submitted": {"type": "boolean"}, "status_url": {"type": "string"}, "api_url": {"type": "string"}, "next": {"type": "string"}}},
                "Submission": {"type": "object", "properties": {"id": {"type": "string"}, "via": {"type": "string"}, "created_at": {"type": "string"}, "kind": {"type": ["string", "null"]}, "state": {"type": ["string", "null"]}, "reason": {"type": ["string", "null"]}, "queue_position": {"type": ["integer", "null"]}, "runs": {"type": "array"}, "listed": {"type": "array"}, "status_url": {"type": "string"}}},
                "FindStatement": {"type": "object", "properties": {"statement": {"type": "string", "maxLength": 20000}, "type_sha256": {"type": "string", "pattern": "^[0-9a-fA-F]{64}$"}, "statement_sha256": {"type": "string", "pattern": "^[0-9a-fA-F]{64}$"}, "limit": {"type": "integer", "minimum": 1, "maximum": 50}}},
                "StatementMatches": {"type": "object", "properties": {"answer": {"type": "string"}, "exact": {"type": "array", "items": {"$ref": "#/components/schemas/TheoremItem"}}, "similar": {"type": "array", "items": {"$ref": "#/components/schemas/TheoremItem"}}, "note": {"type": "string"}}},
                "CheckRequest": {"type": "object", "required": ["code"], "properties": {"code": {"type": "string", "maxLength": 262144}, "version": {"type": "string", "description": "A PISA version label, such as v4.36.0-54500a67"}, "timeout": {"type": "integer", "minimum": 1, "maximum": 300}}},
                "Status": {"type": "object"}
            }
        }
    })
}
