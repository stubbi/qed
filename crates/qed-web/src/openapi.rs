//! The OpenAPI 3.1 document for `/api/v1`. Every schema is generated from the types the handlers
//! serialize (`crate::responses`) or deserialize (the request bodies), so the document cannot
//! describe a field the API does not send. `tests/site.rs` checks that every route is here, and
//! `tests/openapi.rs` checks real answers of a seeded server against these schemas.

use schemars::generate::{Contract, SchemaSettings};
use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Value, json};

use crate::api::FindBody;
use crate::modules::FindModuleBody;
use crate::responses as r;

/// The paths the document describes, as `(method, path)`, for the route test and the docs.
pub const PATHS: &[(&str, &str)] = &[
    ("get", "/api/v1/theorems"),
    ("get", "/api/v1/theorems/{project}/{name}"),
    ("get", "/api/v1/theorems/by-path/{path}"),
    ("get", "/api/v1/verifications/{id}"),
    ("get", "/api/v1/verifications/{id}/steps/{n}/log"),
    ("get", "/api/v1/verifications/{id}/files/{name}"),
    ("get", "/api/v1/log/head"),
    ("get", "/api/v1/log/entries"),
    ("get", "/api/v1/log/entries/{seq}"),
    ("get", "/api/v1/fields"),
    ("get", "/api/v1/toolchains"),
    ("get", "/api/v1/suggest"),
    ("get", "/api/v1/accounts/{handle}"),
    ("put", "/api/v1/account/profile"),
    ("get", "/api/v1/account/limits"),
    ("get", "/api/v1/feed"),
    ("get", "/api/v1/statements/find"),
    ("post", "/api/v1/statements/find"),
    ("get", "/api/v1/modules/{key}"),
    ("get", "/api/v1/modules/{key}/compiled"),
    ("post", "/api/v1/modules/find"),
    ("get", "/api/v1/packages/resolve"),
    (
        "get",
        "/api/v1/packages/{manifest}/{transport}/objects/{kind}",
    ),
    (
        "get",
        "/api/v1/packages/{manifest}/{transport}/lake/revisions/{scope}/{file}",
    ),
    (
        "get",
        "/api/v1/packages/{manifest}/{transport}/lake/artifacts/{scope}/{file}",
    ),
    ("post", "/api/v1/witness-runs"),
    ("get", "/api/v1/status"),
    ("post", "/api/v1/verification-batches"),
    ("get", "/api/v1/verification-batches/{id}"),
    ("post", "/api/v1/verification-batches/{id}/publish"),
    ("post", "/api/v1/verification-batches/{id}/withdraw"),
    (
        "get",
        "/api/v1/verification-batches/{id}/items/{item}/verification",
    ),
    ("get", "/api/v1/version"),
    ("put", "/api/v1/exports/{sha256}"),
    ("get", "/api/v1/exports/{sha256}"),
    ("post", "/api/v1/checks"),
    ("get", "/api/v1/checks"),
    ("get", "/api/v1/checks/{id}"),
    ("get", "/api/v1/checks/{id}/verification"),
    ("get", "/api/v1/checks/{id}/events"),
    ("post", "/api/v1/native/projects/{project}/drafts"),
    ("get", "/api/v1/native/drafts/{id}"),
    ("get", "/api/v1/native/drafts/{id}/events"),
    ("get", "/api/v1/native/drafts/{id}/runs/{run}"),
    ("post", "/api/v1/native/drafts/{id}/publish"),
    ("get", "/api/v1/native/search"),
    ("get", "/api/v1/native/releases/{id}"),
    ("get", "/api/v1/native/releases/{id}/theorems/{name}"),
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

/// Query schemas are inferred from the same types as the handler and MCP.
fn query_params<T: JsonSchema>() -> Vec<Value> {
    let schema = standalone::<T>(Contract::Deserialize);
    let required = schema["required"].as_array();
    schema["properties"].as_object().into_iter().flatten().map(|(name, field)| {
        json!({"name": name, "in": "query", "required": required.is_some_and(|r| r.iter().any(|v| v == name)),
               "description": field["description"].as_str().unwrap_or(""), "schema": field})
    }).collect()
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
        "503": err("The database did not answer. Retry later.")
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
    let fields = s.out::<r::FieldList>();
    let toolchains = s.out::<r::ToolchainList>();
    let suggestions = s.out::<r::Suggestions>();
    let profile = s.out::<r::Profile>();
    let profile_input = s.inp::<qed_core::db::profiles::ProfileInput>();
    let account_limits = s.out::<r::AccountLimits>();
    let feed = s.out::<r::Feed>();
    let matches = s.out::<r::StatementMatches>();
    let witness = s.out::<r::WitnessPosted>();
    let status = s.out::<r::Status>();
    let version = s.out::<r::Version>();
    let find_body = s.inp::<FindBody>();
    let module_record = s.out::<r::ModuleRecord>();
    let module_match = s.out::<r::ModuleMatch>();
    let find_module_body = s.inp::<FindModuleBody>();
    let hash = json!({"type": "string", "pattern": "^[0-9a-fA-F]{64}$"});
    let batch_request = s.inp::<qed_source::verification::Batch>();
    let batch_evidence = s.out::<qed_core::db::verification_batches::Evidence>();
    let batch_reply = s.out::<qed_core::db::verification_batches::BatchStatus>();
    let publish_items = s.inp::<qed_source::verification::PublicationRequest>();
    let withdraw_items = s.inp::<qed_source::verification::WithdrawalRequest>();
    let native_revision = s.inp::<qed_source::Revision>();
    let check_request = s.inp::<qed_source::check::CheckRequest>();
    let check_reply = s.out::<crate::checks::CheckReply>();
    let check_verification = s.out::<qed_core::db::checks::evidence::Evidence>();
    let check_list = s.out::<crate::checks::CheckList>();
    let export_reply = s.out::<crate::checks::ExportReply>();
    let native_draft = s.out::<crate::native::DraftReply>();
    let native_run = s.out::<crate::native::DraftRunReply>();
    let publish_request = s.inp::<crate::native::PublishRequest>();
    let native_publication = s.out::<crate::native::PublishReply>();
    let native_release = s.out::<qed_core::db::native::Release>();
    let native_search = s.out::<crate::native_discovery::Page>();
    let native_proof_graph = s.out::<qed_core::db::native_graph::Graph>();
    let package_result = s.out::<crate::packages::ResolvePackageResponse>();
    let package_hash = |name, desc| {
        let mut param = path_param(name, desc);
        param["schema"] = json!({"type":"string","pattern":"^[0-9a-f]{64}$"});
        param
    };
    let package_params = |extra: Vec<Value>| {
        [
            package_hash("manifest", "Exact package manifest SHA-256"),
            package_hash("transport", "Exact Lake transport SHA-256"),
        ]
        .into_iter()
        .chain(extra)
        .collect::<Vec<_>>()
    };
    let package_bytes = || {
        with(json!({
            "200": {"description": "Exact currently authorized artifact bytes, fully checked before sending",
                "headers": {"X-QED-SHA256": {"schema": {"type":"string","pattern":"^[0-9a-f]{64}$"}},
                            "ETag": {"schema":{"type":"string"}},
                            "Content-Length": {"schema":{"type":"integer"}}},
                "content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}},
            "404": err("No current public admission covers these exact coordinates."),
            "503": err("Delivery is disabled, the provider did not return the exact bytes, or the bounded download slots are busy. Build from source or retry.")
        }))
    };
    let paths = json!({
        "/api/v1/theorems": {"get": {
            "tags": ["theorems"], "operationId": "listTheorems", "summary": "Search or list verified theorems",
            "description": "Only verified and conditional theorems are returned. With q, results are ranked: q matches the start of a Lean name and the words of names, statements and docstrings, and QED ranks at most 2,000 matches by words. Symbols and common words also match the tokens Lean names use for them, such as ≤ and le or divides and dvd. Quoted words must stand together and -word leaves a word out. A Lean statement or part of one also finds theorems whose statements name the same constants, ranked higher the more of its rarer constants they name; up to 1,000 such matches are added. When nothing matches, QED corrects misspelt words and says so in corrected_query. Without q, theorems come newest first. Both page by keyset cursor.",
            "parameters": [
                query("q", "Words, a Lean name or part of one, in at most 300 characters; a longer q gets 400", json!({"type": "string", "maxLength": 300})),
                query("as_typed", "true searches q only as written, without correcting a misspelt word", json!({"type": "boolean", "default": false})),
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
            "responses": with(json!({"200": ok("The theorem", record.clone()), "404": err("QED has no theorem by that name in that project")}))
        }},
        "/api/v1/theorems/by-path/{path}": {"get": {
            "tags": ["theorems"], "operationId": "getTheoremByPath", "summary": "One theorem by the address of its page",
            "description": "The same record as getTheorem, for the theorem whose page is at path: a theorem's path field without its leading slash, such as leanprover-community/mathlib4/Nat.Prime.two_le. The path resolves as the site does: the longest prefix that is a project's address names the project, and the rest is the Lean name.",
            "parameters": [path_param("path", "A theorem page's path without the leading slash, each segment percent-encoded; slashes separate the segments")],
            "responses": with(json!({"200": ok("The theorem", record), "404": err("No theorem has its page at that path")}))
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
            "tags": ["verifications"], "operationId": "getRunFile", "summary": "A file of a run: spec.json and environment.json for a witness, or a pair's sources",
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
        "/api/v1/toolchains": {"get": {"tags": ["registry"], "operationId": "listToolchains", "summary": "Lean versions, their kernels and what people asked for", "description": "The Lean releases QED checks, the kernels that decide each verdict, and the releases people asked for, with how many more accounts each one needs. A release is wanted, state onboarding, at wanted_at_accounts distinct accounts that asked within window_days; an account counts when its identity is at least min_account_age_days old. A requested release is listed once one such account asked.", "responses": with(json!({"200": ok("Lean versions", toolchains)}))}},
        "/api/v1/fields": {"get": {"tags": ["registry"], "operationId": "listFields", "summary": "Fields and areas with counts", "responses": with(json!({"200": ok("Fields", fields)}))}},
        "/api/v1/suggest": {"get": {
            "tags": ["theorems"], "operationId": "suggest", "summary": "Suggestions while someone types a search",
            "description": "Searches that complete q, theorems whose Lean name matches it, fields whose names match it, and statement search when q reads as a Lean statement. Each part reads a bounded number of rows, so it is fast enough for every key press.",
            "parameters": [
                query("q", "What has been typed so far", json!({"type": "string", "maxLength": 120})),
                query("project", "A project's address, such as leanprover-community/mathlib4: suggest only from its results", json!({"type": "string"}))
            ],
            "responses": with(json!({"200": ok("Suggestions", suggestions), "404": err("No public project has that address")}))
        }},
        "/api/v1/accounts/{handle}": {"get": {
            "tags": ["accounts"], "operationId": "getAccount", "summary": "A profile: a QED account or a GitHub owner with verified results",
            "description": "The profile fields (the owner's own words), the counts of verified and conditional results and of uses by other results, the date of the last run, up to six pinned results and the canonical address. kind is account for a QED account and github_owner for a GitHub owner. A github_owner is claimed when someone signed in as that owner: claimed is true and claimed_by is that account's handle. The handle may be written in any letter case and with a leading @.",
            "parameters": [path_param("handle", "The account handle or the GitHub login")],
            "responses": with(json!({"200": ok("The profile", profile.clone()),
                                      "404": err("No account and no GitHub owner with a verified result has this name")}))
        }},
        "/api/v1/account/profile": {"put": {
            "tags": ["accounts"], "operationId": "updateProfile", "summary": "Edit your own profile",
            "description": "Replaces the biography, affiliation, location, website and ORCID iD of the account the token belongs to. Send all five; an empty string clears a field. The pinned results are not changed. Biography is at most 160 characters, affiliation 100, location 60. Website is one https address of at most 200 characters. The ORCID iD needs a correct check digit.",
            "security": [{"qedAccessToken": []}],
            "requestBody": request(profile_input),
            "responses": with(json!({"200": json_body("The saved profile", profile),
                                      "401": err("A current QED access token is required"),
                                      "415": err("The body is not application/json (invalid_body)"),
                                      "422": err("A field is not valid; fields names it and nothing was saved")}))
        }},
        "/api/v1/account/limits": {"get": {
            "tags": ["accounts"], "operationId": "getAccountLimits", "summary": "Your account's limits and what it used",
            "description": "The limits in force for the account the credential belongs to: a QED access token's account, or a verification client's. Every account is on the plan default and gets the same limits unless QED's operator raised one for it; from says which. used is what the account used where QED counts it, and null where it does not yet. A request with a current credential counts against its account's api_requests_per_minute, whatever its method; a read also counts against its address, as without a credential, unless QED's operator raised the account's limit above its plan. The batch limits apply only to an account with batch_access, which QED's operator grants; without it their used is null.",
            "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
            "responses": with(json!({"200": ok("The account's limits", account_limits),
                                      "401": err("A current QED access token or verification credential is required")}))
        }},
        "/api/v1/feed": {"get": {
            "tags": ["accounts"], "operationId": "getFeed", "summary": "What changed: new results, runs and follows",
            "description": "tab=all lists results verified anywhere in the registry and needs no token. tab=following lists what the owners and accounts you follow did. tab=you lists what happened to your own projects and who followed you. following and you need a QED access token. Events are newest first, 20 to a page; pass next_cursor as after for the next page. A count is exact up to 10,000; above that more_than is true.",
            "security": [{}, {"qedAccessToken": []}],
            "parameters": query_params::<crate::api::FeedQuery>(),
            "responses": with(json!({"200": ok("A page of events", feed),
                                      "401": err("tab=following and tab=you need a QED access token")}))
        }},
        "/api/v1/statements/find": {
            "get": {
                "tags": ["theorems"], "operationId": "findStatementGet", "summary": "Has this been proved already? (query form)",
                "parameters": [query("statement", "A Lean statement, with or without `theorem name`", json!({"type": "string", "maxLength": qed_core::read::statement::MAX_STATEMENT_BYTES})), query("type_sha256", "SHA-256 of the exported type", hash.clone()), query("statement_sha256", "SHA-256 of the statement: its type and every definition it uses", hash), query("limit", "Similar statements to return, at most 50", json!({"type": "integer", "minimum": 1, "maximum": 50, "default": 10}))],
                "responses": with(json!({"200": ok("Exact matches and the closest verified statements", matches.clone())}))
            },
            "post": {
                "tags": ["theorems"], "operationId": "findStatement", "summary": "Has this been proved already?",
                "description": "Exact matches by the statement's SHA-256, then the exported type's, then by statement text, then the closest verified statements. Check here before spending compute on a statement.",
                "requestBody": request(find_body),
                "responses": with(json!({"200": ok("Exact matches and the closest verified statements", matches)}))
            }
        },
        "/api/v1/modules/{key}": {"get": {
            "tags": ["modules"], "operationId": "getModule", "summary": "A module record: a compiled Lean module that a QED run built and every counted kernel of that run replayed",
            "description": "The record, its status (what the kernels did, nothing about axioms or sorry) and the date of the run behind it, the verification and attestation whose build step compiled it, and where to download the compiled file. A verification client's credential (Bearer qedv_…) also finds its own private records; any other request finds public ones. A private record another client owns answers 404, as a missing one does. A key may be sent in capitals.",
            "security": [{}, {"qedVerificationToken": []}],
            "parameters": [path_param("key", "The module's key, 64 hexadecimal digits"),
                           query("verification_id", "Read only the record from this verification, if the request may see it. Omit to prefer the public record, else the client's own.", json!({"type": "string", "format": "uuid"}))],
            "responses": with(json!({"200": ok("The module record", module_record), "400": err("Invalid key or verification ID"), "401": err("The verification client credential is not current"), "404": err("QED has no matching module record that the request may see")}))
        }},
        "/api/v1/modules/{key}/compiled": {"get": {
            "tags": ["modules"], "operationId": "getModuleFile", "summary": "Download a recorded module's compiled file",
            "description": "The bytes the record's run sealed, streamed as stored and never compressed, and checked against their SHA-256 as they go: a file that does not match ends in an error before its last chunk. HEAD answers with the size and reads nothing. One byte range (Range: bytes=…, with If-Range set to the ETag) resumes a download: a part goes out unchecked, so check the whole file against X-QED-SHA256. Several ranges, or an If-Range that does not match, get the whole file. A server sends at most 16 files at once and 2 to one client (an IPv4 address or an IPv6 /64); a download that stalls for 60 seconds or runs for 15 minutes ends, and so does a connection whose client takes nothing for 60 seconds.",
            "security": [{}, {"qedVerificationToken": []}],
            "parameters": [path_param("key", "The module's key, 64 hexadecimal digits"),
                           query("verification_id", "Download only the record from this verification, if the request may see it. Omit to prefer the public record, else the client's own.", json!({"type": "string", "format": "uuid"})),
                           {"name": "Range", "in": "header", "required": false, "description": "One byte range, such as bytes=1048576-", "schema": {"type": "string"}},
                           {"name": "If-Range", "in": "header", "required": false, "description": "The ETag of the file a range continues", "schema": {"type": "string"}}],
            "responses": with(json!({
                "200": {"description": "The compiled module (a Lean .olean file)",
                        "headers": {"X-QED-SHA256": {"description": "The file's SHA-256, the record's compiled.sha256", "schema": {"type": "string", "pattern": "^[0-9a-f]{64}$"}},
                                    "ETag": {"description": "The file's SHA-256, quoted", "schema": {"type": "string"}},
                                    "Accept-Ranges": {"description": "bytes", "schema": {"type": "string"}},
                                    "Content-Length": {"description": "The file's size in bytes, the record's compiled.bytes", "schema": {"type": "integer"}}},
                        "content": {"application/octet-stream": {"schema": {"type": "string", "format": "binary"}}}},
                "206": {"description": "The bytes of one range, unchecked",
                        "headers": {"Content-Range": {"description": "The range and the file's size, such as bytes 1048576-2097151/4194304", "schema": {"type": "string"}},
                                    "X-QED-SHA256": {"description": "The whole file's SHA-256", "schema": {"type": "string", "pattern": "^[0-9a-f]{64}$"}},
                                    "ETag": {"description": "The file's SHA-256, quoted", "schema": {"type": "string"}},
                                    "Content-Length": {"description": "The range's size in bytes", "schema": {"type": "integer"}}},
                        "content": {"application/octet-stream": {"schema": {"type": "string", "format": "binary"}}}},
                "400": err("Invalid key or verification ID"),
                "401": err("The verification client credential is not current"),
                "404": err("QED has no matching module record that the request may see"),
                "429": err("This client has 2 downloads open (too_many_downloads), or used its reads for this window (rate_limited). Retry-After says when to send again."),
                "416": err("The range starts past the end of the file (range_not_satisfiable). Content-Range gives the size."),
                "500": err("The record stands, but storage has no file under its SHA-256 (missing_file). Sending again will not help."),
                "503": err("Every download slot is taken, storage did not answer, or this server keeps no compiled modules. Retry-After says when to send again.")
            }))
        }},
        "/api/v1/modules/find": {"post": {
            "tags": ["modules"], "operationId": "findModule", "summary": "Has QED compiled this module already?",
            "description": "Looks a module up by what its key is made from: the environment, the module name, its source's SHA-256 and the compiled SHA-256 of each module compiled before it. Without lean_sha256 or environment_image it matches a record of any lean build or library image of the environment. Counted against the read limit.",
            "security": [{}, {"qedVerificationToken": []}],
            "requestBody": request(find_module_body),
            "responses": with(json!({"200": ok("The record, when QED has one the request may see", module_match), "401": err("The verification client credential is not current"), "422": err("QED has no environment with this id (unknown_environment)")}))
        }},
        "/api/v1/witness-runs": {"post": {
            "tags": ["verifications"], "operationId": "postWitnessRun", "summary": "Post a signed witness run",
            "description": "The qed.witness-run/v1 file qed-verify writes, unchanged. QED verifies its signature against a registered key and compares it with its latest run of the same subject.",
            "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object"}}}},
            "responses": with(json!({"201": json_body("Stored, with the agreement", witness), "409": err("This run was received before (code duplicate)."), "422": err("The key is not registered (unknown_witness; next says how to register it) or the signature or seal does not hold (refused).")}))
        }},
        "/api/v1/packages/resolve": {"get": {
            "tags": ["packages"], "operationId": "resolvePackage", "summary": "Resolve an exact checked Lean package",
            "description": "Lookup uses the exact repository key, Git commit, project directory and toolchain manifest SHA-256. A missing result says nothing about the source's validity. More than one admission requires an explicit choice. Private and pending artifacts are never included.",
            "parameters": query_params::<crate::packages::ResolvePackage>(),
            "responses": with(json!({"200": ok("Current signed public admissions", package_result)}))
        }},
        "/api/v1/packages/{manifest}/{transport}/objects/{kind}": {"get": {
            "tags": ["packages"], "operationId": "getPackageObject", "summary": "Download one immutable package object",
            "description": "Choose manifest, source_tree, toolchain_manifest, build_profile, transport or mapping with no query fields; file with path; module_view with module; archive with input_hash and lake_hash; coverage or synthetic_root with verification_id and attestation_sha256; coverage_view with verification_id, attestation_sha256, observer and target. All bytes are checked for exact version, SHA-256 and length before sending. No range, redirect or provider URL. The separate signed admission identifies the check.",
            "parameters": package_params(std::iter::once({
                let mut p = path_param("kind", "Object role");
                p["schema"] = json!({"type":"string","enum":["manifest","source_tree","toolchain_manifest","build_profile","transport","mapping","file","module_view","archive","coverage","synthetic_root","coverage_view"]});
                p
            }).chain(query_params::<crate::packages::ObjectQuery>()).collect()),
            "responses": package_bytes()
        }},
        "/api/v1/packages/{manifest}/{transport}/lake/revisions/{scope}/{file}": {"get": {
            "tags": ["packages"], "operationId": "getLakeRevision", "summary": "Download the stock Lake revision mapping",
            "description": "The scope is the exact package name in the manifest. The file is the exact full Git commit followed by .jsonl. The manifest and transport must be selected first. Exact mapping bytes, never a latest mapping.",
            "parameters": package_params(vec![path_param("scope", "Exact package name"), path_param("file", "40 lowercase hexadecimal Git commit followed by .jsonl")]),
            "responses": package_bytes()
        }},
        "/api/v1/packages/{manifest}/{transport}/lake/artifacts/{scope}/{file}": {"get": {
            "tags": ["packages"], "operationId": "getLakeArtifact", "summary": "Download one stock Lake archive",
            "description": "The scope is the exact package name. The file is the 16-digit Lake content hash followed by .art. The hash selects one exact SHA-256 archive only within the current signed manifest and transport. Lake hashes alone are not proof identities.",
            "parameters": package_params(vec![path_param("scope", "Exact package name"), path_param("file", "16 lowercase hexadecimal Lake content hash followed by .art")]),
            "responses": package_bytes()
        }},
        "/api/v1/verification-batches": {"post": {
            "tags": ["submissions"], "operationId": "submitVerificationBatch",
            "summary": "Queue an authenticated private batch of verification requests",
            "security": [{"qedVerificationToken": []}],
            "requestBody": request(batch_request),
            "responses": with(json!({"202": json_body("Queued batch", batch_reply.clone()),
                                      "200": json_body("Existing batch", batch_reply.clone()),
                                      "400": err("Invalid or unsupported request"), "401": err("Verification client credential required"),
                                      "409": err("Request ID reused with different inputs"), "429": err("Client quota exhausted"),
                                      "503": err("QED could not store a check source or reach the database. Retry the same batch with the same request ID.")}))
        }},
        "/api/v1/verification-batches/{id}/publish": {"post": {
            "tags": ["submissions"], "operationId": "publishVerificationBatchItems",
            "summary": "Publish passing items of a batch from a public repository at a commit",
            "description": "QED checks that the repository at that commit holds every file of each item with the same bytes (by git blob id), on a branch or tag, under a licence it recognises. QED then publishes the item's own private verification, which a log entry binds to the repository and commit, and lists the theorem under the repository's project, with the reported contributors as reported credit. Nothing runs again. Each item's publication in the answer says where it stands and what to do next. An item has one publication in progress or done; one refused at a source may be published from another, and a repeated request changes nothing. Without items, every item that passed as requested is published.",
            "security": [{"qedVerificationToken": []}],
            "parameters": [path_param("id", "Batch ID")],
            "requestBody": request(publish_items),
            "responses": with(json!({"202": json_body("Items recorded for publication", batch_reply.clone()),
                                      "200": json_body("Nothing new: every named item was already requested from this source", batch_reply.clone()),
                                      "400": err("Invalid source or item list, or a key the batch lacks"),
                                      "401": err("Verification client credential required"),
                                      "404": err("Batch not found"),
                                      "409": err("An item cannot be published (publication_not_eligible), or was requested from another source (publication_source_conflict)"),
                                      "429": err("Too many admissions at once")}))
        }},
        "/api/v1/verification-batches/{id}/withdraw": {"post": {
            "tags": ["submissions"], "operationId": "withdrawVerificationBatchItems",
            "summary": "Withdraw published items at their source's request",
            "description": "Once every client that published the same files withdrew them, the theorem leaves the site and QED stops serving the files. No verdict, attestation or log entry changes. The reason is kept with the request and never shown on a public page.",
            "security": [{"qedVerificationToken": []}],
            "parameters": [path_param("id", "Batch ID")],
            "requestBody": request(withdraw_items),
            "responses": with(json!({"202": json_body("Withdrawal recorded", batch_reply.clone()),
                                      "200": json_body("Nothing new: every named item was already withdrawn", batch_reply.clone()),
                                      "400": err("Invalid item list or reason, or a key the batch lacks"),
                                      "401": err("Verification client credential required"),
                                      "404": err("Batch not found"),
                                      "409": err("An item was never requested for publication (publication_missing)"),
                                      "429": err("Too many admissions at once")}))
        }},
        "/api/v1/verification-batches/{id}": {"get": {
            "tags": ["submissions"], "operationId": "getVerificationBatch",
            "summary": "Read the current status of a private batch",
            "security": [{"qedVerificationToken": []}],
            "parameters": [path_param("id", "Batch ID")],
            "responses": with(json!({"200": json_body("Batch status", batch_reply), "401": err("Verification client credential required"), "404": err("Batch not found")}))
        }},
        "/api/v1/verification-batches/{id}/items/{item}/verification": {"get": {
            "tags": ["submissions"], "operationId": "getVerificationBatchEvidence",
            "summary": "Read sealed private evidence or its captured dependency report",
            "security": [{"qedVerificationToken": []}],
            "parameters": [path_param("id", "Batch ID"), path_param("item", "Item ID"),
                query("verification_id", "Exact finished verification of this item, even while its job retries. Required with report=dependency. Otherwise omit to read the latest finished verification of a completed item.", json!({"type": "string", "format": "uuid"})),
                query("report", "Use dependency to download the exact canonical JSON report named by the private sealed attempt, when it captured one. Omit for the ordinary evidence response.", json!({"type": "string", "enum": ["dependency"]}))],
            "responses": with(json!({"200": {"description": "Private sealed evidence as JSON, or the exact canonical dependency report bytes (up to 32 MiB), checked against the sealed digest before download.",
                "headers": {"X-QED-SHA256": {"description": "SHA-256 of the report bytes when report=dependency", "schema": {"type": "string"}},
                            "Content-Length": {"description": "Exact report byte length when report=dependency", "schema": {"type": "integer"}}},
                "content": {"application/json": {"schema": batch_evidence},
                            "application/octet-stream": {"schema": {"type": "string", "format": "binary"}}}},
                "400": err("Invalid verification ID or report query"), "401": err("Verification client credential required"),
                "404": err("Evidence or dependency report not found"), "429": err("A dependency report download is already under way")}))
        }},
        "/api/v1/exports/{sha256}": {
            "put": {
                "tags": ["checks"], "operationId": "uploadExport",
                "summary": "Upload a delta export you compiled, to be checked",
                "description": "The body is the export as `lake env qed-export --delta Module` wrote it (qed.delta-export/v1, docs/export-format.md), sent as is. QED reads it as it arrives and stops at the first limit it passes: 16 MiB in all (export_too_large), 1 MiB a line (export_line_too_long), 20,000 new declarations (too_many_declarations), 256 imports (too_many_imports), lines nested too deep (export_too_deep). A compiled file such as an .olean is never taken (compiled_file_refused). The address names the SHA-256 of the bytes; an account uploads the same bytes once, and sending them again answers 200 without reading them. An account sends as many uploads at once as its export_uploads_at_once (1 by default), each within 120 s and at least 256 KiB in every 5 s, and up to its upload_bytes_per_day (1 GiB by default, upload_budget; GET /api/v1/account/limits). Every upload that records no export counts against that budget: one QED stops reading for its time or pace, or that breaks off, at its Content-Length, or 16 MiB without one; one QED reads and refuses, at the bytes read. QED compiles nothing: it checks the declarations of the export (POST /api/v1/checks). Off unless QED takes checks in some environment (export_checks_off). An upload no check used is forgotten after 7 days.",
                "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
                "parameters": [path_param("sha256", "SHA-256 of the export's bytes, 64 lowercase hexadecimal digits")],
                "requestBody": {"required": true, "content": {"application/x-ndjson": {"schema": {"type": "string"}}}},
                "responses": with(json!({"201": json_body("Uploaded: what QED found in it", export_reply.clone()),
                                          "200": json_body("Already uploaded by this account", export_reply.clone()),
                                          "401": err("A current QED access token or verification client credential is required"),
                                          "403": err("QED takes no checks of submitted exports (export_checks_off)"),
                                          "408": err("The upload took longer than 120 s (upload_timeout) or sent less than 256 KiB in 5 s (upload_too_slow); it counts against the account's bytes a day"),
                                          "413": err("Over a limit while it streamed (export_too_large, export_line_too_long)"),
                                          "422": err("Not an export QED takes: unsupported_export, export_malformed, export_too_deep, too_many_declarations, too_many_imports, compiled_file_refused"),
                                          "429": err("This account sends as many uploads as it may at once, or QED reads as many as it can, for 5 s (uploads_busy, with Retry-After the seconds until a slot likely frees); the account's API requests a minute or upload bytes a day are used (rate_limited, upload_budget)"),
                                          "503": err("QED could not store the upload")}))
            },
            "get": {
                "tags": ["checks"], "operationId": "getExport",
                "summary": "Whether this account uploaded an export, and what QED found in it",
                "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
                "parameters": [path_param("sha256", "SHA-256 of the export's bytes")],
                "responses": with(json!({"200": json_body("The upload", export_reply),
                                          "401": err("A current QED access token or verification client credential is required"),
                                          "403": err("QED takes no checks of submitted exports (export_checks_off)"),
                                          "404": err("This account uploaded no export with this SHA-256"),
                                          "429": err("The account used its API requests for this window")}))
            }
        },
        "/api/v1/checks": {
            "post": {
                "tags": ["checks"], "operationId": "submitCheck",
                "summary": "Check an export you uploaded: QED's kernels check, QED compiles nothing",
                "description": "Names an export this account uploaded, the Lean module it is of, its registry imports by hash, the source (shown only, at most 256 KiB), a pair's target and expected names or a challenge's statements, the namespace its names bind in, and visibility: every check is private until ADR 0056's Work 9, whatever it names. Every limit is checked before any work: the export with its registry closure stays within 16 MiB, 20,000 declarations and 256 registry modules (closure_too_large). An environment open to every account takes less, and no targets, statements, registry imports, batch items or kernel_time batch: unsupported_export says what it takes. Each counted kernel gets 30 s of CPU unless kernel_time is batch, which is charged to the account's budget. An account has 4 checks in flight unless QED's owner set another cap; one more waits as queued for 60 s, then ends with in_flight_cap, unless QED's cluster has no room for the account's checks, when it keeps its place. Many checks go as items of kind export of a verification batch, which the cap does not hold. The namespace's first part is the account's name (namespace_not_owned). With an Idempotency-Key, sending the same request again answers the check the key made (200) and makes none. Off unless QED takes checks in the environment (export_checks_off).",
                "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
                "parameters": [{"name": "Idempotency-Key", "in": "header", "required": false, "description": "1 to 128 visible ASCII characters, one for each new check request, kept 7 days", "schema": {"type": "string", "minLength": 1, "maxLength": 128}}],
                "requestBody": request(check_request),
                "responses": with(json!({"202": json_body("The check: started, or queued over the account's cap", check_reply.clone()),
                                          "200": json_body("The check this Idempotency-Key made", check_reply.clone()),
                                          "401": err("A current QED access token or verification client credential is required"),
                                          "403": err("QED takes no checks of submitted exports in this environment (export_checks_off), or the namespace belongs to another account (namespace_not_owned)"),
                                          "409": err("A request with this Idempotency-Key is making its check now (check_in_progress)"),
                                          "413": err("The source is over 256 KiB (source_too_large)"),
                                          "422": err("export_not_uploaded, unsupported_export, module_mismatch, target_unknown, target_not_statement, registry_module_unknown, closure_too_large, too_many_imports, too_many_declarations, idempotency_key_reused, or a refusal of the run kind"),
                                          "429": err("The account used its check requests for this window, a new source passes its upload bytes a day (upload_budget), or its kernel budget cannot hold kernel_time batch (kernel_budget)"),
                                          "503": err("An active defect record affects the environment (environment_defect), or QED could not store the source or reach the database. When Retry-After is present, retry with the same key.")}))
            },
            "get": {
                "tags": ["checks"], "operationId": "listChecks",
                "summary": "List this account's checks, newest first",
                "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
                "parameters": [
                    query("state", "Only checks in this state", json!({"type": "string", "enum": ["queued", "started", "ended"]})),
                    query("cursor", "next_cursor of the previous page", json!({"type": "string", "format": "uuid"})),
                    query("limit", "Checks per page", json!({"type": "integer", "minimum": 1, "maximum": 200, "default": 50}))],
                "responses": with(json!({"200": json_body("A page of checks", check_list),
                                          "401": err("A current QED access token or verification client credential is required"),
                                          "403": err("QED takes no checks of submitted exports (export_checks_off)"),
                                          "429": err("The account used its API requests for this window")}))
            }
        },
        "/api/v1/checks/{id}": {"get": {
            "tags": ["checks"], "operationId": "getCheck",
            "summary": "Read a check you made: queued, started, or ended with its outcome",
            "description": "Once the check ended, registry_module is the registry module its run made, or null when it registered nothing, and entries lists every entry of that module with its entry_sha256 and names, the main one first. A list of checks and a batch's status list at most 256 entries a check.",
            "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
            "parameters": [path_param("id", "Check id")],
            "responses": with(json!({"200": json_body("The check", check_reply.clone()),
                                      "401": err("A current QED access token or verification client credential is required"),
                                      "403": err("QED takes no checks of submitted exports (export_checks_off)"),
                                      "404": err("No such check of this account"),
                                      "429": err("The account used its API requests for this window")}))
        }},
        "/api/v1/checks/{id}/verification": {"get": {
            "tags": ["checks"], "operationId": "getCheckVerification",
            "summary": "Read the sealed attestation and log entry of your private export check",
            "description": "Supply the check id, including for a batch item. Only an ended check with its own seal in a served environment granted to this credential has a record here. Verify the entry against a signed log head before relying on it.",
            "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
            "parameters": [path_param("id", "Check id")],
            "responses": with(json!({"200": json_body("The private verification and its log entry", check_verification.clone()),
                                      "401": err("A current QED access token or verification client credential is required"),
                                      "403": err("QED takes no checks of submitted exports (export_checks_off)"),
                                      "404": err("No sealed verification available for this check and credential"),
                                      "429": err("The account used its API requests for this window"),
                                      "503": err("QED could not read or validate the verification")}))
        }},
        "/api/v1/checks/{id}/events": {"get": {
            "tags": ["checks"], "operationId": "followCheck",
            "summary": "Follow a check you made as server-sent events",
            "description": "A text/event-stream of `check` events. Each event's data is what getCheck answers: one at once, then one whenever the check changes. The stream ends after the event of an ended check, when the token is revoked or expires, when the site restarts, or after 30 minutes. An account follows at most 4 checks and drafts at once; poll getCheck meanwhile.",
            "security": [{"qedAccessToken": []}, {"qedVerificationToken": []}],
            "parameters": [path_param("id", "Check id")],
            "responses": with(json!({"200": {"description": "Server-sent events, each a check as JSON",
                                             "content": {"text/event-stream": {"schema": {"type": "string"}}}},
                                      "401": err("A current QED access token or verification client credential is required"),
                                      "403": err("QED takes no checks of submitted exports (export_checks_off)"),
                                      "404": err("No such check of this account"),
                                      "429": err("This account follows 4 streams already (too_many_streams), or used its API requests for this window")}))
        }},
        "/api/v1/native/projects/{project}/drafts": {"post": {
            "tags": ["drafts"], "operationId": "pushNativeDraft",
            "summary": "Queue verification of a private QED revision",
            "description": "A revision QED already verified under the current verifier, as yours or in public, is answered at once from that verification: the draft names it in `reused_from` and has no run of its own. `fresh=true` runs it anyway.",
            "security": [{"qedAccessToken": []}],
            "parameters": std::iter::once(path_param("project", "slug"))
                .chain(query_params::<crate::native::PushQuery>()).collect::<Vec<_>>(),
            "requestBody": request(native_revision),
            "responses": with(json!({"200": json_body("Existing draft", native_draft.clone()),
                                      "201": json_body("New draft answered from an identical verification", native_draft.clone()),
                                      "202": json_body("Queued draft", native_draft.clone()),
                                      "401": err("A current QED access token is required"),
                                      "422": err("Unsupported toolchain or invalid revision")}))
        }},
        "/api/v1/native/drafts/{id}": {"get": {
            "tags": ["drafts"], "operationId": "getNativeDraft",
            "summary": "Read the status of a QED draft you own",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("id", "Draft id")],
            "responses": with(json!({"200": json_body("Private draft status", native_draft),
                                      "401": err("A current QED access token is required"),
                                      "404": err("Draft not found")}))
        }},
        "/api/v1/native/drafts/{id}/events": {"get": {
            "tags": ["drafts"], "operationId": "followNativeDraft",
            "summary": "Follow a QED draft you own as server-sent events",
            "description": "A text/event-stream of `draft` events. Each event's data is what \
                getNativeDraft answers: one at once, then one whenever that changes. The stream \
                ends after the event of a verified, failed, fault, skipped, new or parked draft, \
                when the token is revoked or expires, when the site restarts, or after 30 \
                minutes. An account follows at most 4 drafts at once. Clients without streams, \
                or refused one, poll getNativeDraft.",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("id", "Draft id")],
            "responses": with(json!({"200": {"description": "Server-sent events, each a private \
                                              draft status as JSON",
                                             "content": {"text/event-stream": {"schema": {"type": "string"}}}},
                                      "401": err("A current QED access token is required"),
                                      "404": err("Draft not found"),
                                      "429": err("This account follows 4 drafts already (too_many_streams), or used its reads for this window (rate_limited). Poll getNativeDraft meanwhile; Retry-After says when to open the stream again."),
                                      "503": err("The site follows as many drafts as it can, is stopping, or the database did not answer. Poll getNativeDraft meanwhile.")}))
        }},
        "/api/v1/native/drafts/{id}/runs/{run}": {"get": {
            "tags": ["drafts"], "operationId": "getNativeRun",
            "summary": "Read a private run and its steps",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("id", "Draft id"), path_param("run", "verification_id")],
            "responses": with(json!({"200": json_body("Private run", native_run),
                                      "401": err("A current QED access token is required"),
                                      "404": err("Run not found")}))
        }},
        "/api/v1/native/drafts/{id}/publish": {"post": {
            "tags": ["drafts"], "operationId": "publishNativeDraft",
            "summary": "Publish an exact passing verification",
            "security": [{"qedAccessToken": []}],
            "parameters": [path_param("id", "Draft id")],
            "requestBody": request(publish_request),
            "responses": with(json!({"200": json_body("Published revision and link", native_publication),
                                      "401": err("A current QED access token is required"),
                                      "404": err("Draft not found"),
                                      "409": err("The passing verification changed, this revision was already published, or the draft was answered from an identical verification and needs a fresh run"),
                                      "422": err("This verification had no theorem QED can list")}))
        }},
        "/api/v1/native/search": {"get": {
            "tags": ["drafts"], "operationId": "searchNativeProofs",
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
            "tags": ["drafts"], "operationId": "getNativeRelease",
            "summary": "Download a published native revision and its attestation",
            "parameters": [path_param("id", "Draft id")],
            "responses": with(json!({"200": ok("Published revision", native_release),
                                      "404": err("Release not found")}))
        }},
        "/api/v1/native/releases/{id}/theorems/{name}": {"get": {
            "tags": ["drafts"], "operationId": "getNativeProofGraph",
            "summary": "Read a theorem and its connections in an exact release",
            "parameters": [path_param("id", "Release UUID"), path_param("name", "Exact Lean name")],
            "responses": with(json!({"200": ok("Published theorem and its connections", native_proof_graph),
                                      "404": err("Theorem not found in the release")}))
        }},
        "/api/v1/status": {"get": {"tags": ["registry"], "operationId": "getStatus", "summary": "Queue, runs, workers and the attestation chain", "responses": with(json!({"200": ok("Status", status)}))}},
        "/api/v1/version": {"get": {"tags": ["registry"], "operationId": "getVersion", "summary": "What this server was built from", "responses": {"200": json_body("The version", version)}}}
    });
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "QED REST API",
            "version": "1.0.0",
            "summary": "Lean theorems verified by QED: statements, kernel verdicts, runs and the signed log.",
            "description": "Every theorem listed by QED was verified by QED: a sandboxed build, an export of the compiled environment, a replay through the kernels of its Lean version, and an axiom check. The kernels that count differ by Lean version: each theorem's kernel_verdicts says which counted and which were advisory. QED checks the Lean statement and nothing about its informal meaning. Reads need no key. Errors are {\"error\": {\"code\", \"message\", \"next\"}}. Lists page with next_cursor. Each client address can send 600 reads a minute. A request with a credential also counts against its account's limits, which GET /api/v1/account/limits shows: by default 600 API requests a minute and 20 new drafts an hour. An account QED's operator raised above its plan does not count against its address's reads.",
            "license": {"name": "Apache-2.0", "identifier": "Apache-2.0"}
        },
        "servers": [{"url": origin}],
        "tags": [
            {"name": "theorems"}, {"name": "modules"}, {"name": "packages"}, {"name": "verifications"}, {"name": "log"}, {"name": "registry"}, {"name": "submissions"}, {"name": "checks"}, {"name": "accounts"}
        ],
        "paths": paths,
        "components": {
            "securitySchemes": {"qedAccessToken": {"type": "http", "scheme": "bearer"}, "qedVerificationToken": {"type": "http", "scheme": "bearer"}},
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

#[cfg(test)]
mod tests {
    use qed_core::db::library_replay::{MAX_ATTEMPTS, MAX_INTERRUPTIONS};
    use qed_core::read::library_replay::{NOT_PASSED, OLDER_KEYS, REASON_CHARS, URL_REMOVED};

    /// The status's library replay fields name the limits the code applies, so that a change of a
    /// limit cannot leave the document describing the old one.
    #[test]
    fn the_library_replay_fields_name_the_limits_the_code_applies() {
        let doc = super::document("https://qedsquare.com");
        let schemas = &doc["components"]["schemas"];
        let says = |schema: &str, field: &str, want: &str| {
            let said = schemas[schema]["properties"][field]["description"]
                .as_str()
                .unwrap_or_default();
            assert!(
                said.contains(want),
                "{schema}.{field} says {said:?}, not {want:?}"
            );
        };
        says(
            "LibraryReplay",
            "older",
            &format!("Up to {OLDER_KEYS} keys"),
        );
        says(
            "LibraryReplayCurrent",
            "not_passed",
            &format!("Up to {NOT_PASSED} roots"),
        );
        says(
            "LibraryReplayRoot",
            "reason",
            &format!("longer than {REASON_CHARS} characters"),
        );
        says("LibraryReplayRoot", "reason", URL_REMOVED);
        says(
            "LibraryReplayRoot",
            "attempts",
            &format!("of {MAX_ATTEMPTS}."),
        );
        says(
            "LibraryReplayRoot",
            "interruptions",
            &format!("The first {MAX_INTERRUPTIONS} use no attempt"),
        );
    }
}
