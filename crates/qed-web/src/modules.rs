//! Verified modules over REST and MCP (ADR 0023): `GET /api/v1/modules/{key}`,
//! `POST /api/v1/modules/find` and `GET /api/v1/modules/{key}/compiled`. Every answer comes from
//! `qed_core::db::modules::find`, the lookup the worker's runs make too.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_core::db::modules::{self, Lookup, VerifiedModule};
use qed_core::module::{KeyInputs, is_sha256};
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

use crate::api::ApiError;
use crate::net::{Peer, client_ip};
use crate::ratelimit;
use crate::responses as r;
use crate::state::{AppState, Shared};

/// The body of `POST /api/v1/modules/find`: what a key is made from.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindModuleBody {
    /// The environment id, such as v4.33.1-core: the Lean toolchain and its libraries.
    #[schemars(length(min = 1, max = 512))]
    pub environment: String,
    /// The Lean module name, such as Statements.S_1.
    #[schemars(length(min = 1, max = 512))]
    pub module: String,
    /// SHA-256 of the module's source file, 64 hexadecimal digits.
    #[schemars(regex(pattern = r"^[0-9a-fA-F]{64}$"))]
    pub source_sha256: String,
    /// The compiled SHA-256 of each module the run compiled before this one, in build order: what
    /// it may import from the run. Empty for the first module. Each module record gives its own in
    /// compiled.sha256.
    #[serde(default)]
    #[schemars(length(max = 64))]
    pub imports: Vec<String>,
    /// SHA-256 of the lean binary, as a run's environment.json names it. Leave it out to match a
    /// record of any lean build of the environment.
    #[schemars(regex(pattern = r"^[0-9a-fA-F]{64}$"))]
    pub lean_sha256: Option<String>,
}

const NOTE_VERIFIED: &str = "QED compiled this module in a sandboxed build, and every counted kernel of that run replayed it, as many as QED's listing rule needs. A compiled module is a building block: it may declare axioms or contain sorry, as a statement module does. A run that reuses it exports it and replays it in its own kernels.";
const NOTE_UNCHECKED: &str = "QED compiled this module in a sandboxed build, and every counted kernel of that run replayed it, but on top of a library QED has not replayed, or with fewer kernels than QED's listing rule needs (docs/decisions/0021-library-module-replay.md). A run that reuses it exports it and replays it in its own kernels.";

/// The identity a request reads modules as. A verification client's credential
/// (`Authorization: Bearer qedv_…`) adds its own private modules; without one, or with any other
/// credential, a request reads public modules, since only verification clients have private ones.
pub async fn viewer(st: &AppState, headers: Option<&HeaderMap>) -> Result<Option<Uuid>, ApiError> {
    let token = headers
        .and_then(|h| h.get(header::AUTHORIZATION))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim())
        .filter(|t| t.starts_with("qedv_"));
    let Some(token) = token else {
        return Ok(None);
    };
    match qed_core::db::verification_batches::owner(&st.db, token).await {
        Ok(owner) => Ok(Some(owner)),
        Err(qed_core::db::verification_batches::Error::Database(e)) => Err(e.into()),
        Err(_) => {
            let mut e = ApiError::new(
                StatusCode::UNAUTHORIZED,
                "verification_authentication_required",
                "The verification client credential is not current.",
                "Send a current credential (Bearer qedv_…), or none to read public modules.",
            );
            e.header(
                "www-authenticate",
                "Bearer realm=\"QED verification\"".into(),
            );
            Err(e)
        }
    }
}

fn record_json(st: &AppState, m: VerifiedModule) -> r::ModuleRecord {
    let public = m.visibility == "public";
    let key = m.key.clone();
    r::ModuleRecord {
        note: if m.status == "verified" {
            NOTE_VERIFIED
        } else {
            NOTE_UNCHECKED
        }
        .to_string(),
        compiled: r::CompiledModule {
            sha256: m.compiled_sha256,
            bytes: m.compiled_bytes,
            url: st.cfg.url(&format!("/api/v1/modules/{key}/compiled")),
        },
        verification: r::ModuleVerification {
            id: m.verification_id,
            result: m.verification_result,
            attestation_sha256: m.attestation_sha256,
            step: m.step,
            url: public.then(|| st.cfg.url(&format!("/v/{}", m.verification_id))),
            api_url: public.then(|| {
                st.cfg
                    .url(&format!("/api/v1/verifications/{}", m.verification_id))
            }),
        },
        key,
        module: m.module,
        environment: m.environment_id,
        source_sha256: m.source_sha256,
        lean_sha256: m.lean_sha256,
        imports: m.imports,
        status: m.status,
        verified_at: crate::util::rfc3339(&m.verified_at),
        visibility: m.visibility,
    }
}

fn bad_key(key: &str) -> Option<ApiError> {
    (!is_sha256(key)).then(|| {
        ApiError::bad_request(
            format!("{key:.80} is not a module key: a key is 64 lowercase hexadecimal digits."),
            "Use a key a module record gives, or a run's build step in module_key, or look the module up by its inputs with POST /api/v1/modules/find.",
        )
        .mcp("Use a key from a module record, or call find_module with the module's inputs.")
    })
}

/// The record of `key` that `viewer` may see. Shared with MCP.
pub async fn module_json(
    st: &AppState,
    key: &str,
    viewer: Option<Uuid>,
) -> Result<r::ModuleRecord, ApiError> {
    if let Some(e) = bad_key(key) {
        return Err(e);
    }
    match modules::find(&st.db, &Lookup::Key(key), viewer).await? {
        Some(m) => Ok(record_json(st, m)),
        None => Err(ApiError::not_found(
            format!("QED has no verified module with key {key}."),
            "QED records a module once one of its runs compiled it and every counted kernel of that run replayed it. POST /api/v1/modules/find looks a module up by its environment, name, source SHA-256 and imports.",
        )
        .mcp("Call find_module with the module's environment, name, source SHA-256 and imports.")),
    }
}

/// "Has QED compiled and checked this module already?" Shared with MCP.
pub async fn find_json(
    st: &AppState,
    b: &FindModuleBody,
    viewer: Option<Uuid>,
) -> Result<r::ModuleMatch, ApiError> {
    let lower = |s: &str| s.trim().to_ascii_lowercase();
    let lean = b.lean_sha256.as_deref().map(lower);
    let inputs = KeyInputs {
        environment: b.environment.trim().to_string(),
        // A placeholder that passes the check when the caller left lean_sha256 out.
        lean_sha256: lean.clone().unwrap_or_else(|| "0".repeat(64)),
        module: b.module.trim().to_string(),
        source_sha256: lower(&b.source_sha256),
        imports: b.imports.iter().map(|i| lower(i)).collect(),
    };
    if let Some(problem) = inputs.problem() {
        return Err(ApiError::bad_request(
            format!("The inputs do not name a module: {problem}."),
            "Send environment, module and source_sha256, the compiled SHA-256 of each module compiled before it in imports, and lean_sha256 if you know it.",
        ));
    }
    let found = modules::find(
        &st.db,
        &Lookup::Inputs {
            environment: &inputs.environment,
            module: &inputs.module,
            source_sha256: &inputs.source_sha256,
            imports: &inputs.imports,
            lean_sha256: lean.as_deref(),
        },
        viewer,
    )
    .await?;
    Ok(match found {
        Some(m) => r::ModuleMatch {
            answer: format!(
                "Yes. QED compiled {} in {} and recorded it from the run that finished {}. Its status is {}.",
                m.module,
                m.environment_id,
                crate::util::rfc3339(&m.verified_at),
                m.status
            ),
            key: Some(m.key.clone()),
            module: Some(record_json(st, m)),
        },
        None => r::ModuleMatch {
            answer: "No. QED has no verified module with these inputs that this request may see. QED records a module once one of its runs compiled it and every counted kernel of that run replayed it.".into(),
            key: lean.map(|_| inputs.key()),
            module: None,
        },
    })
}

/// `GET /api/v1/modules/{key}`
pub async fn get(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let viewer = viewer(&st, Some(&headers)).await?;
    let m = module_json(&st, &key, viewer).await?;
    let mut resp = Json(&m).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if m.visibility == "public" {
            "public, max-age=300"
        } else {
            "private, no-store"
        }),
    );
    Ok(resp)
}

/// `POST /api/v1/modules/find`. Counted against the read limit, as a `GET` is.
pub async fn find(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    body: Result<Json<FindModuleBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let d = st.limiter.hit(ratelimit::READ, &ip);
    if !d.allowed {
        return Err(ApiError::limited(&d, "reads a minute"));
    }
    let Json(b) = body.map_err(|e| {
        ApiError::bad_request(
            format!("The body is not the JSON QED expects: {}", e.body_text()),
            "Send {\"environment\", \"module\", \"source_sha256\", \"imports\"} and optionally \"lean_sha256\", with Content-Type: application/json.",
        )
    })?;
    let viewer = viewer(&st, Some(&headers)).await?;
    let mut resp = Json(find_json(&st, &b, viewer).await?).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for (k, v) in d.headers() {
        if let Ok(v) = HeaderValue::from_str(&v) {
            resp.headers_mut().insert(k, v);
        }
    }
    Ok(resp)
}

/// `GET /api/v1/modules/{key}/compiled`: the compiled module's bytes, as the record's run sealed
/// them. The response's `X-QED-SHA256` is the SHA-256 they hash to.
pub async fn compiled(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let viewer = viewer(&st, Some(&headers)).await?;
    let m = module_json(&st, &key, viewer).await?;
    let Some(blobs) = st.blobs.as_deref() else {
        return Err(ApiError::unavailable(
            "This server keeps no compiled modules: it runs without object storage.",
            "Download the file from https://qedsquare.com, which keeps every recorded module.",
        ));
    };
    let bytes = blobs.get(&m.compiled.sha256).await.map_err(|e| {
        tracing::error!(key, error = %e, "a recorded module's compiled file could not be read");
        let mut a = ApiError::unavailable(
            "QED could not read the compiled module from its storage.",
            "Send the request again in a minute.",
        );
        a.header("retry-after", "60".into());
        a
    })?;
    let file = format!("{}.olean", m.module.rsplit('.').next().unwrap_or("module"));
    let mut resp = bytes.into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{file}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&m.compiled.sha256) {
        h.insert("x-qed-sha256", v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if m.visibility == "public" {
            "public, max-age=31536000, immutable"
        } else {
            "private, no-store"
        }),
    );
    Ok(resp)
}
