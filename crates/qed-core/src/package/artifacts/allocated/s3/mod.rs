//! Held single-PUT S3 allocation transport. No runtime caller constructs it. Provider
//! permissions, version retention and finite-lifetime writer credentials remain qualification
//! gates. In particular, the current ordinary blob adapter is not a substitute for this one.

use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use object_store::{
    GetOptions, ObjectStore, PutOptions, RetryConfig,
    aws::{AmazonS3, AmazonS3Builder},
    client::{
        ClientOptions, HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest,
        HttpResponse, HttpService,
    },
    path::Path,
};

use crate::package::Scope;

use super::super::{
    ArtifactError, ArtifactResult, ArtifactStream, ExactRead, StoreId, Version,
    identity::scope_valid, stream::MAX_CHUNK_BYTES,
};
use super::{AllocationKey, AllocationPort, AllocationVersion, WritePermit};

#[cfg(test)]
mod tests;

/// The held transport buffers at most this many input bytes for a single PUT. It cannot use
/// multipart completion, fall back to a larger upload, or claim to support arbitrary artifacts yet.
pub const MAX_SINGLE_PUT_BYTES: u64 = 16 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const VERSION_HEADER: &str = "x-amz-version-id";

/// Operator configuration, resolved before calling this transport. Neither a submitted spec nor
/// an external API request can supply these settings. Scope is an already authorized identity.
pub struct S3AllocationConfig {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub scope: Scope,
}

/// Explicitly supplied by a trusted credential adapter. No environment or instance credential
/// chain, and no debug formatting. The concrete provider must qualify scope and lifetime before
/// the held route can run.
pub struct S3AllocationCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

pub struct S3AllocationPort {
    client: AmazonS3,
    scope: Scope,
    store: StoreId,
}

impl S3AllocationPort {
    pub fn new(
        config: S3AllocationConfig,
        credentials: S3AllocationCredentials,
    ) -> ArtifactResult<Self> {
        Self::build(config, credentials, false)
    }

    fn build(
        config: S3AllocationConfig,
        credentials: S3AllocationCredentials,
        allow_loopback: bool,
    ) -> ArtifactResult<Self> {
        let endpoint = reqwest13::Url::parse(&config.endpoint)
            .map_err(|_| ArtifactError::InvalidIdentity("S3 endpoint"))?;
        let loopback = cfg!(test)
            && allow_loopback
            && endpoint.scheme() == "http"
            && endpoint.host_str() == Some("127.0.0.1");
        if !(endpoint.scheme() == "https" || loopback)
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.path() != "/"
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !scope_valid(config.scope)
            || !dns_component(&config.bucket, 3, 63)
            || !dns_component(&config.region, 1, 64)
            || !valid_access_key(&credentials.access_key_id)
            || credentials.secret_access_key.is_empty()
            || credentials
                .session_token
                .as_deref()
                .is_some_and(|token| !valid_session_token(token))
        {
            return Err(ArtifactError::InvalidIdentity(
                "S3 allocation configuration",
            ));
        }
        // Bind the identity to this exact configured provider namespace and versioning policy,
        // independently of scope or credentials. The digest is not evidence the policy is live.
        let identity = crate::canonical::sha256_of_serializable(&serde_json::json!({
            "schema": "qed.artifact-store/v1",
            "provider": "s3",
            "endpoint": endpoint.as_str(),
            "region": config.region,
            "bucket": config.bucket,
            "version_policy": "allocated-exact-version/v1"
        }))
        .map_err(|_| ArtifactError::InvalidIdentity("S3 store identity"))?;
        let store = StoreId::new(identity)?;
        let http = reqwest13::Client::builder()
            .https_only(!loopback)
            .no_proxy()
            .redirect(reqwest13::redirect::Policy::none())
            .retry(reqwest13::retry::never())
            // Hyper retries canceled sends on reused connections. HTTP/1 with no idle
            // connection pool prevents reuse and HTTP/2 multiplex/replay.
            .http1_only()
            .pool_max_idle_per_host(0)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .connect_timeout(Duration::from_secs(15))
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| ArtifactError::StoreFailure)?;
        let mut builder = AmazonS3Builder::new()
            .with_endpoint(endpoint.as_str())
            .with_region(config.region)
            .with_bucket_name(config.bucket)
            .with_virtual_hosted_style_request(false)
            .with_allow_http(loopback)
            .with_access_key_id(credentials.access_key_id)
            .with_secret_access_key(credentials.secret_access_key)
            .with_retry(RetryConfig {
                max_retries: 0,
                retry_timeout: REQUEST_TIMEOUT,
                ..Default::default()
            })
            .with_http_connector(ExactConnector(http));
        if let Some(token) = credentials.session_token {
            builder = builder.with_token(token);
        }
        let client = builder.build().map_err(|_| ArtifactError::StoreFailure)?;
        Ok(Self {
            client,
            scope: config.scope,
            store,
        })
    }

    fn require_key(&self, store: &StoreId, key: &AllocationKey) -> ArtifactResult<()> {
        if store != &self.store || key.scope() != self.scope {
            return Err(ArtifactError::VersionMismatch);
        }
        if key.artifact().bytes() > MAX_SINGLE_PUT_BYTES {
            return Err(ArtifactError::TransportLimit);
        }
        Ok(())
    }
}

fn dns_component(s: &str, minimum: usize, maximum: usize) -> bool {
    (minimum..=maximum).contains(&s.len())
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

// The pinned signer inserts the key ID in the SigV4 Credential field, and constructs the
// token and full Authorization as HeaderValues. Refuse malformed inputs before reaching it.
fn valid_access_key(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_session_token(value: &str) -> bool {
    (1..=8192).contains(&value.len())
        && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
        && reqwest13::header::HeaderValue::from_str(value).is_ok()
}

fn mark_signed_headers(headers: &mut reqwest13::header::HeaderMap) {
    for (name, value) in headers.iter_mut() {
        if matches!(name.as_str(), "authorization" | "x-amz-security-token") {
            value.set_sensitive(true);
        }
    }
}

/// object_store's own retry cap does not configure its underlying reqwest redirect or retry
/// policy. This connector supplies our explicitly configured client and constrains the response
/// before the library can infer metadata or buffer an unbounded error body.
#[derive(Debug)]
struct ExactConnector(reqwest13::Client);

impl HttpConnector for ExactConnector {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(ExactHttp(self.0.clone())))
    }
}

#[derive(Debug)]
struct ExactHttp(reqwest13::Client);

fn invalid_response() -> HttpError {
    HttpError::new(
        HttpErrorKind::Decode,
        std::io::Error::other("ambiguous exact-version S3 response"),
    )
}

#[async_trait]
impl HttpService for ExactHttp {
    async fn call(&self, mut request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let put = request.method() == reqwest13::Method::PUT;
        let get = request.method() == reqwest13::Method::GET;
        let url =
            reqwest13::Url::parse(&request.uri().to_string()).map_err(|_| invalid_response())?;
        let versioned_get = if get {
            let mut query = url.query_pairs();
            query.next().is_some_and(|(key, value)| {
                key == "versionId" && !value.is_empty() && value != "null"
            }) && query.next().is_none()
                && !request.headers().contains_key("range")
        } else {
            false
        };
        // No multipart, HEAD, list, current-key GET or conditional fallback request.
        let ordinary_put = put
            && url.query().is_none()
            && !request.headers().contains_key("if-match")
            && !request.headers().contains_key("if-none-match");
        if !(ordinary_put || versioned_get) {
            return Err(invalid_response());
        }
        mark_signed_headers(request.headers_mut());
        let response = HttpService::call(&self.0, request).await?;
        if response.status() != reqwest13::StatusCode::OK {
            // Return a bounded error immediately. In particular, never follow a redirect or
            // read a provider error body into memory.
            return Err(invalid_response());
        }
        let headers = response.headers();
        let mut versions = headers.get_all(VERSION_HEADER).iter();
        let version = versions.next().and_then(|v| v.to_str().ok());
        if version.is_none_or(|v| v.is_empty() || v == "null" || v.contains(','))
            || versions.next().is_some()
        {
            return Err(invalid_response());
        }
        if get {
            let mut encodings = headers.get_all("content-encoding").iter();
            let encoding_ok = match encodings.next() {
                None => true,
                Some(value) => value == "identity" && encodings.next().is_none(),
            };
            if headers.get_all("content-length").iter().count() != 1
                || headers.contains_key("content-range")
                || !encoding_ok
            {
                return Err(invalid_response());
            }
            return Ok(response);
        }
        // A successful single PutObject response has an empty body. Do not treat a response
        // containing an error XML document, or a lost response after the headers, as a receipt.
        let (parts, body) = response.into_parts();
        let mut chunks = body.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            if !chunk?.is_empty() {
                return Err(invalid_response());
            }
        }
        Ok(HttpResponse::from_parts(parts, Vec::<u8>::new().into()))
    }
}

#[async_trait]
impl AllocationPort for S3AllocationPort {
    fn store_id(&self) -> &StoreId {
        &self.store
    }

    async fn write_once(
        &self,
        permit: WritePermit,
        mut input: ArtifactStream,
    ) -> ArtifactResult<AllocationVersion> {
        let reservation = permit.reservation();
        let key = reservation.key();
        self.require_key(reservation.store_id(), key)?;
        let expected = key.artifact().bytes() as usize;
        let mut data = Vec::with_capacity(expected);
        while let Some(chunk) = input.next().await {
            let chunk = chunk?;
            if chunk.is_empty() || chunk.len() > MAX_CHUNK_BYTES {
                return Err(ArtifactError::ChunkBounds);
            }
            if data.len() + chunk.len() > expected {
                return Err(ArtifactError::LengthMismatch);
            }
            data.extend_from_slice(&chunk);
        }
        if data.len() != expected {
            return Err(ArtifactError::LengthMismatch);
        }
        let path = Path::from(key.storage_path());
        // One ordinary PUT to the fresh dispatched allocation path. object_store calls this
        // mode Overwrite; the immutable ledger and one-use permit prohibit reusing the key.
        let result = self
            .client
            .put_opts(&path, data.into(), PutOptions::default())
            .await
            .map_err(|_| ArtifactError::StoreFailure)?;
        let version = result.version.ok_or(ArtifactError::VersionMismatch)?;
        Version::new(self.store.clone(), key.clone(), version)
    }

    async fn read_exact(
        &self,
        version: &AllocationVersion,
    ) -> ArtifactResult<ExactRead<AllocationVersion>> {
        self.require_key(version.store_id(), version.key())?;
        let path = Path::from(version.key().storage_path());
        let bytes = version.key().artifact().bytes();
        let result = self
            .client
            .get_opts(
                &path,
                GetOptions {
                    version: Some(version.version_id().to_owned()),
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| ArtifactError::StoreFailure)?;
        if result.meta.location != path
            || result.meta.version.as_deref() != Some(version.version_id())
            || result.meta.size != bytes
            || result.range != (0..bytes)
        {
            return Err(ArtifactError::VersionMismatch);
        }
        let chunks = result.into_stream().map(|chunk| {
            let chunk = chunk.map_err(|_| ArtifactError::StoreFailure)?;
            if chunk.is_empty() || chunk.len() > MAX_CHUNK_BYTES {
                return Err(ArtifactError::ChunkBounds);
            }
            Ok(chunk.to_vec())
        });
        Ok(ExactRead {
            version: version.clone(),
            chunks: Box::pin(chunks),
        })
    }
}
