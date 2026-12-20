//! Owner-scoped batch ingress. No source integration has repository write authority.
mod dependency_report;
use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Path, State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode, request::Parts};
use axum::response::Response;
use qed_core::db::batch_publications as publications;
use qed_core::db::verification_batches as db;
use qed_source::verification::{Batch, PublicationRequest, WithdrawalRequest};
use uuid::Uuid;

use crate::{
    api::{ApiError, ApiQuery},
    native::{body_error, no_store},
    state::Shared,
};

fn api_error(error: db::Error) -> ApiError {
    api_error_at("", error)
}

/// [`api_error`] where the site's origin is known, so an unserved toolchain links to the absolute
/// `/toolchains` page.
fn api_error_at(origin: &str, error: db::Error) -> ApiError {
    use db::Error::*;
    match error {
        Unauthorized => {
            let mut e = ApiError::new(
                StatusCode::UNAUTHORIZED,
                "verification_authentication_required",
                error.to_string(),
                "Use a current verification client credential (Bearer qedv_…).",
            );
            e.header(
                "www-authenticate",
                "Bearer realm=\"QED verification\"".into(),
            );
            e
        }
        Missing => ApiError::not_found(
            error.to_string(),
            "Use a batch submitted by this verification client.",
        ),
        Conflict => ApiError::new(
            StatusCode::CONFLICT,
            "request_id_conflict",
            error.to_string(),
            "Repeat the original request or use a new request ID.",
        ),
        Quota => {
            let mut e = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "verification_quota",
                error.to_string(),
                "Wait for existing work to finish or the hourly quota to reset.",
            );
            e.header("retry-after", "60".into());
            e
        }
        NotEligible(..) => ApiError::new(
            StatusCode::CONFLICT,
            "publication_not_eligible",
            error.to_string(),
            "Publish items whose verdict is pass and whose polarity matches their request; the batch status shows each item's verdict.",
        ),
        SourceConflict(..) => ApiError::new(
            StatusCode::CONFLICT,
            "publication_source_conflict",
            error.to_string(),
            "Publish the item from the repository and commit it was requested from, or leave it out.",
        ),
        NotPublished(_) => ApiError::new(
            StatusCode::CONFLICT,
            "publication_missing",
            error.to_string(),
            "Withdraw only items requested for publication; the batch status shows each item's publication.",
        ),
        // The same words as a native push of a release QED does not check.
        UnservedToolchain(toolchain) => {
            let (message, next) = crate::native::unsupported_toolchain_copy(&toolchain, origin);
            ApiError::bad_request(message, next)
        }
        UnsupportedEnvironment | UnsupportedRepository | Invalid(_) => ApiError::bad_request(
            error.client_message(),
            "Check the request inputs and the environments assigned to the verification client.",
        ),
        ExportNotUploaded(key) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "export_not_uploaded",
            format!("Item {key} names an export this client did not upload."),
            "Upload each item's export with PUT /api/v1/exports/{sha256} first, then send the batch again.",
        ),
        Database(e) => e.into(),
    }
}

// A credential refused during rate limiting cannot authenticate independently here,
// even if its grant has since been re-enabled.
fn token<'a>(state: &Shared, headers: &'a HeaderMap) -> Result<&'a str, ApiError> {
    crate::native::bearer(headers)
        .filter(|token| !state.callers.refused(token))
        .ok_or_else(|| api_error(db::Error::Unauthorized))
}

// Authenticate and bound admission before the JSON extractor allocates the body.
pub(crate) struct Admission {
    token: String,
    owner: Uuid,
    environments: Vec<String>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}
impl FromRequestParts<Shared> for Admission {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &Shared) -> Result<Self, ApiError> {
        const POSTS: crate::ratelimit::Limit = crate::ratelimit::Limit {
            name: "verification-batch-admission",
            limit: 60,
            window: 60,
        };
        static SLOTS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
            std::sync::OnceLock::new();
        let peer = parts
            .extensions
            .get::<ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0);
        let ip = crate::net::client_ip(&parts.headers, peer, state.cfg.trust_proxy);
        let decision = state.limiter.hit(POSTS, &ip);
        if !decision.allowed {
            return Err(ApiError::limited(&decision, "batch submissions a minute"));
        }
        let token = token(state, &parts.headers)?.to_owned();
        let (owner, environments) = db::client(&state.db, &token).await.map_err(api_error)?;
        let permit = SLOTS
            .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(4)))
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                let mut e = ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "verification_busy",
                    "QED is admitting other batches.",
                    "Retry after a short delay.",
                );
                e.header("retry-after", "2".into());
                e
            })?;
        Ok(Self {
            token,
            owner,
            environments,
            _permit: permit,
        })
    }
}

pub(crate) async fn post(
    State(state): State<Shared>,
    admission: Admission,
    body: crate::native::JsonWithBytes<Batch>,
) -> Result<Response, ApiError> {
    let token = &admission.token;
    let batch = match body.json {
        Ok(Json(batch)) => batch,
        Err(rejection) => {
            let pointer = "/input/revision/source/toolchain";
            let owner = admission.owner;
            crate::native::record_refused_toolchains(
                &state,
                &body.bytes,
                true,
                pointer,
                owner,
                "batch",
            )
            .await;
            return Err(body_error(rejection));
        }
    };
    // Checks of submitted exports (ADR 0056): every limit is checked before the batch is recorded,
    // and while the kind is off in an item's environment the batch is refused whole.
    let checks = batch.items.iter().any(|i| i.input.is_export());
    if checks {
        crate::checks::admissible_batch(&state, admission.owner, admission.environments, &batch)
            .await?;
    }
    let (id, created) = db::submit(&state.db, token, &batch)
        .await
        .map_err(|e| api_error_at(&state.cfg.origin, e))?;
    if checks {
        crate::checks::make_batch_checks(&state, admission.owner, id).await?;
    }
    let status = db::status(&state.db, token, id).await.map_err(api_error)?;
    Ok(no_store(
        if created {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        status,
    ))
}

pub(crate) async fn get(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let status = db::status(&state.db, token(&state, &headers)?, id)
        .await
        .map_err(api_error)?;
    Ok(no_store(StatusCode::OK, status))
}

/// `POST /api/v1/verification-batches/{id}/publish` (ADR 0045).
pub(crate) async fn publish(
    State(state): State<Shared>,
    admission: Admission,
    Path(id): Path<Uuid>,
    body: Result<Json<PublicationRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let token = &admission.token;
    let Json(request) = body.map_err(body_error)?;
    let recorded = publications::publish(&state.db, token, id, &request)
        .await
        .map_err(api_error)?;
    let status = db::status(&state.db, token, id).await.map_err(api_error)?;
    Ok(no_store(
        if recorded {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        status,
    ))
}

/// `POST /api/v1/verification-batches/{id}/withdraw` (ADR 0045).
pub(crate) async fn withdraw(
    State(state): State<Shared>,
    admission: Admission,
    Path(id): Path<Uuid>,
    body: Result<Json<WithdrawalRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let token = &admission.token;
    let Json(request) = body.map_err(body_error)?;
    let recorded = publications::withdraw(&state.db, token, id, &request)
        .await
        .map_err(api_error)?;
    let status = db::status(&state.db, token, id).await.map_err(api_error)?;
    Ok(no_store(
        if recorded {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        status,
    ))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReportQuery {
    Dependency,
}

#[derive(serde::Deserialize)]
pub(crate) struct EvidenceQuery {
    verification_id: Option<Uuid>,
    report: Option<ReportQuery>,
}

pub(crate) async fn evidence(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((batch, item)): Path<(Uuid, Uuid)>,
    ApiQuery(query): ApiQuery<EvidenceQuery>,
) -> Result<Response, ApiError> {
    let token = token(&state, &headers)?;
    if let Some(ReportQuery::Dependency) = query.report {
        let verification = query.verification_id.ok_or_else(|| {
            ApiError::bad_request(
                "A dependency report needs an exact verification ID.",
                "Pass verification_id with report=dependency.",
            )
        })?;
        let evidence = db::evidence_for_attempt(&state.db, token, batch, item, Some(verification))
            .await
            .map_err(|error| match error {
                db::Error::Missing | db::Error::Invalid(_) => dependency_report::missing(),
                other => api_error(other),
            })?;
        return dependency_report::response(&state, evidence, verification, item).await;
    }
    Ok(no_store(
        StatusCode::OK,
        db::evidence_for_attempt(&state.db, token, batch, item, query.verification_id)
            .await
            .map_err(api_error)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refused batch tells the client why: the whole chain, item and cause.
    #[test]
    fn a_refused_batch_says_why() {
        let refused = anyhow::anyhow!("use an owner/repository locator").context("origin of k");
        let e = api_error(db::Error::from(refused));
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        assert_eq!(e.message, "origin of k: use an owner/repository locator");
    }

    /// A refused publication names the item, why, and what to do instead.
    #[test]
    fn a_refused_publication_names_the_item_and_the_next_step() {
        let e = api_error(db::Error::NotEligible(
            "proof-1".into(),
            "failed its verification".into(),
        ));
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(
            e.message,
            "item proof-1 cannot be published: it failed its verification"
        );
        let e = api_error(db::Error::SourceConflict(
            "proof-1".into(),
            "github.com/o/r at abc".into(),
        ));
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert!(e.message.contains("github.com/o/r at abc"));
    }
}
