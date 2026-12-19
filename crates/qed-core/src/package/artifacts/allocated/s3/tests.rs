use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::stream;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use uuid::Uuid;

use super::*;
use crate::package::artifacts::ArtifactDigest;
use crate::package::artifacts::allocated::{
    AllocationRecords, AllocationReservation, Allocations, SelectionKey, UploadReceipt,
    VerifiedCandidate, WriterFence,
};

const BODY: &[u8] = b"Lean module";
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct Request {
    method: String,
    target: String,
    authorization: String,
    body: Vec<u8>,
}

#[derive(Clone)]
enum Reply {
    Response(String, Vec<u8>),
    DropAfterRequest,
}

fn put(version: &str) -> Reply {
    reply("200 OK", &format!("x-amz-version-id: {version}\r\n"), b"")
}

fn get(version: &str, body: &[u8]) -> Reply {
    reply("200 OK", &format!("x-amz-version-id: {version}\r\n"), body)
}

fn reply(status: &str, headers: &str, body: &[u8]) -> Reply {
    Reply::Response(
        format!(
            "HTTP/1.1 {status}\r\nETag: \"fixture\"\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
            body.len()
        ),
        body.into(),
    )
}

/// A loopback HTTP/1.1 fixture. It records each complete request before replying, including a
/// successful request whose response is lost. No connection to an actual provider is possible.
struct Mock {
    endpoint: String,
    requests: Arc<Mutex<Vec<Request>>>,
    task: JoinHandle<()>,
}

impl Mock {
    async fn new(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let records = requests.clone();
        let task = tokio::spawn(async move {
            let mut replies = VecDeque::from(replies);
            while let Ok((mut socket, _)) = listener.accept().await {
                let request = receive(&mut socket).await;
                records.lock().unwrap().push(request);
                match replies.pop_front() {
                    Some(Reply::Response(head, body)) => {
                        socket.write_all(head.as_bytes()).await.unwrap();
                        socket.write_all(&body).await.unwrap();
                    }
                    Some(Reply::DropAfterRequest) => {}
                    None => {
                        // An unexpected retry/fallback is recorded, then rejected.
                        let _ = socket.write_all(b"HTTP/1.1 500 Unexpected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    }
                }
                let _ = socket.shutdown().await;
            }
        });
        Self {
            endpoint,
            requests,
            task,
        }
    }

    fn client(&self, scope: Scope) -> S3AllocationPort {
        S3AllocationPort::build(
            S3AllocationConfig {
                endpoint: self.endpoint.clone(),
                region: "fixture-region".into(),
                bucket: "fixture-bucket".into(),
                scope,
            },
            S3AllocationCredentials {
                access_key_id: "fixture-key".into(),
                secret_access_key: "fixture-secret".into(),
                session_token: None,
            },
            true,
        )
        .unwrap()
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn receive(socket: &mut TcpStream) -> Request {
    let mut bytes = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0, "incomplete mock request");
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(i) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
            break i + 4;
        }
        assert!(bytes.len() <= 16 * 1024, "overlong mock request headers");
    };
    let head = std::str::from_utf8(&bytes[..header_end]).unwrap();
    let mut lines = head.split("\r\n");
    let first: Vec<_> = lines.next().unwrap().split_whitespace().collect();
    let method = first[0].to_string();
    let target = first[1].to_string();
    let mut authorization = String::new();
    let mut length = 0;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().unwrap();
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorization = value.trim().into();
            }
        }
    }
    assert!(length <= MAX_SINGLE_PUT_BYTES as usize);
    while bytes.len() < header_end + length {
        let mut chunk = [0_u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&chunk[..n]);
    }
    Request {
        method,
        target,
        authorization,
        body: bytes[header_end..header_end + length].to_vec(),
    }
}

// This transport fixture exercises the real one-use permit and exact readback coordinator.
// The durable selection race and fencing semantics have their own real Postgres tests.
struct Ledger;

#[async_trait]
impl AllocationRecords for Ledger {
    async fn reserve_dispatch(
        &self,
        request: &AllocationReservation,
    ) -> ArtifactResult<AllocationReservation> {
        Ok(request.clone())
    }
    async fn retain_receipt(&self, receipt: &UploadReceipt) -> ArtifactResult<AllocationVersion> {
        Ok(receipt.version().clone())
    }
    async fn select(&self, checked: &VerifiedCandidate) -> ArtifactResult<AllocationVersion> {
        Ok(checked.version().clone())
    }
    async fn selected(&self, _: &SelectionKey) -> ArtifactResult<Option<AllocationVersion>> {
        Ok(None)
    }
}

fn expected() -> ArtifactDigest {
    ArtifactDigest::new(crate::sha256_hex(BODY), BODY.len() as u64).unwrap()
}

fn source() -> ArtifactStream {
    Box::pin(stream::iter(BODY.chunks(3).map(|x| Ok(x.to_vec()))))
}

fn writer() -> WriterFence {
    WriterFence::new(Uuid::new_v4(), 1).unwrap()
}

#[tokio::test]
async fn signed_one_use_put_and_versioned_get_match_receipt_key_and_bytes() {
    let v = "immutable/+version";
    let mock = Mock::new(vec![put(v), get(v, BODY)]).await;
    let scope = Scope::Public;
    let port = mock.client(scope);
    let c = Allocations::new(&port, &Ledger, TIMEOUT).unwrap();
    let receipt = c
        .begin_upload(scope, writer(), expected(), source())
        .await
        .unwrap();
    let selected = c.verify_and_select(&receipt).await.unwrap();
    assert_eq!(selected.version(), receipt.version());
    assert_eq!(selected.version().version_id(), v);
    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let path = format!("/fixture-bucket/{}", receipt.version().key().storage_path());
    assert_eq!(requests[0].method, "PUT");
    assert_eq!(requests[0].target, path);
    assert_eq!(requests[0].body, BODY);
    assert_eq!(requests[1].method, "GET");
    let url = reqwest13::Url::parse(&format!("{}{}", mock.endpoint, requests[1].target)).unwrap();
    assert_eq!(url.path(), path);
    assert_eq!(
        url.query_pairs().collect::<Vec<_>>(),
        [("versionId".into(), v.into())]
    );
    for req in requests.iter() {
        assert!(
            req.authorization
                .starts_with("AWS4-HMAC-SHA256 Credential=fixture-key/")
        );
    }
}

#[tokio::test]
async fn uncertain_write_never_retries_or_looks_up_current_object() {
    for response in [
        reply("503 Service Unavailable", "", b"unknown"),
        reply("429 Too Many Requests", "", b"unknown"),
        Reply::DropAfterRequest,
        reply(
            "307 Temporary Redirect",
            "Location: /fixture-bucket/redirected\r\n",
            b"",
        ),
        reply(
            "308 Permanent Redirect",
            "Location: /fixture-bucket/redirected\r\n",
            b"",
        ),
    ] {
        let mock = Mock::new(vec![response]).await;
        let port = mock.client(Scope::Public);
        let c = Allocations::new(&port, &Ledger, TIMEOUT).unwrap();
        assert!(
            c.begin_upload(Scope::Public, writer(), expected(), source())
                .await
                .is_err()
        );
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "PUT");
    }
}

#[tokio::test]
async fn only_unambiguous_successful_put_response_yields_receipt() {
    for response in [
        reply("200 OK", "", b""),
        put("null"),
        put(""),
        put("v1,v2"),
        Reply::Response(
            "HTTP/1.1 200 OK\r\nETag: \"fixture\"\r\nx-amz-version-id: v1\r\nContent-Length: 5\r\nConnection: close\r\n\r\n".into(),
            Vec::new(),
        ),
        reply(
            "200 OK",
            "x-amz-version-id: v1\r\nx-amz-version-id: v2\r\n",
            b"",
        ),
        reply("200 OK", "x-amz-version-id: v1\r\n", b"<Error/>"),
        reply("201 Created", "x-amz-version-id: v1\r\n", b""),
    ] {
        let mock = Mock::new(vec![response]).await;
        let port = mock.client(Scope::Public);
        let c = Allocations::new(&port, &Ledger, TIMEOUT).unwrap();
        assert!(
            c.begin_upload(Scope::Public, writer(), expected(), source())
                .await
                .is_err()
        );
        assert_eq!(mock.count(), 1);
    }
}

#[tokio::test]
async fn readback_refuses_wrong_version_length_range_body_and_transport_without_fallback() {
    for response in [
        get("other", BODY),
        get("null", BODY),
        get("v1,v2", BODY),
        reply("307 Temporary Redirect", "Location: /fixture-bucket/redirected\r\n", b""),
        reply("503 Service Unavailable", "", b"unknown"),
        reply("200 OK", "x-amz-version-id: v1\r\nContent-Encoding: gzip\r\n", BODY),
        reply("200 OK", "x-amz-version-id: v1\r\nContent-Encoding: identity\r\nContent-Encoding: gzip\r\n", BODY),
        reply("200 OK", "x-amz-version-id: v1\r\nContent-Encoding: identity\r\nContent-Encoding: identity\r\n", BODY),
        reply("200 OK", "", BODY),
        reply("200 OK", "x-amz-version-id: v1\r\nx-amz-version-id: v2\r\n", BODY),
        get("v1", b"short"),
        get("v1", b"Lean modulE"),
        reply("206 Partial Content", "x-amz-version-id: v1\r\nContent-Range: bytes 0-10/11\r\n", BODY),
        reply("200 OK", "x-amz-version-id: v1\r\nContent-Range: bytes 0-10/11\r\n", BODY),
        Reply::Response(
            "HTTP/1.1 200 OK\r\nETag: \"fixture\"\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\nContent-Length: 11\r\nx-amz-version-id: v1\r\nConnection: close\r\n\r\n".into(),
            b"short".into(),
        ),
        Reply::DropAfterRequest,
    ] {
        let mock = Mock::new(vec![put("v1"), response]).await;
        let port = mock.client(Scope::Public);
        let c = Allocations::new(&port, &Ledger, TIMEOUT).unwrap();
        let receipt = c.begin_upload(Scope::Public, writer(), expected(), source()).await.unwrap();
        assert!(c.verify_and_select(&receipt).await.is_err());
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, "PUT");
        assert_eq!(requests[1].method, "GET");
        assert!(requests[1].target.ends_with("?versionId=v1"));
    }
}

#[tokio::test]
async fn transport_size_scope_and_store_are_bounded_before_network() {
    let mock = Mock::new(Vec::new()).await;
    let port = mock.client(Scope::Public);
    let c = Allocations::new(&port, &Ledger, TIMEOUT).unwrap();
    let too_large = ArtifactDigest::new("a".repeat(64), MAX_SINGLE_PUT_BYTES + 1).unwrap();
    // Refuse before even polling the input.
    assert_eq!(
        c.begin_upload(
            Scope::Public,
            writer(),
            too_large.clone(),
            Box::pin(stream::pending())
        )
        .await
        .unwrap_err(),
        ArtifactError::TransportLimit,
    );
    let owner = Scope::Owner {
        owner_id: Uuid::new_v4(),
    };
    assert!(
        c.begin_upload(owner, writer(), expected(), source())
            .await
            .is_err()
    );
    assert_eq!(mock.count(), 0);
    for (store, scope, digest) in [
        (port.store_id().clone(), Scope::Public, too_large),
        (port.store_id().clone(), owner, expected()),
        (
            StoreId::new("b".repeat(64)).unwrap(),
            Scope::Public,
            expected(),
        ),
    ] {
        let version = Version::new(
            store,
            AllocationKey::new(scope, Uuid::new_v4(), digest).unwrap(),
            "v1".into(),
        )
        .unwrap();
        assert!(port.read_exact(&version).await.is_err());
    }
    assert_eq!(mock.count(), 0);
}

#[test]
fn actual_constructor_refuses_http_or_ambiguous_endpoint_configuration() {
    for endpoint in [
        "http://127.0.0.1:1",
        "https://user:secret@example.invalid",
        "https://example.invalid/bucket",
        "https://example.invalid/?query=1",
        "https://example.invalid/#fragment",
    ] {
        assert!(
            S3AllocationPort::new(
                S3AllocationConfig {
                    endpoint: endpoint.into(),
                    region: "fixture-region".into(),
                    bucket: "fixture-bucket".into(),
                    scope: Scope::Public
                },
                S3AllocationCredentials {
                    access_key_id: "fixture-key".into(),
                    secret_access_key: "fixture-secret".into(),
                    session_token: None
                },
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn empty_artifact_and_scoped_path_remain_exact() {
    let mock = Mock::new(vec![
        put("v1"),
        reply(
            "200 OK",
            "x-amz-version-id: v1\r\nContent-Encoding: identity\r\n",
            b"",
        ),
    ])
    .await;
    let owner_id = Uuid::new_v4();
    let scope = Scope::Owner { owner_id };
    let port = mock.client(scope);
    let c = Allocations::new(&port, &Ledger, TIMEOUT).unwrap();
    let empty = ArtifactDigest::new(crate::sha256_hex(b""), 0).unwrap();
    let receipt = c
        .begin_upload(scope, writer(), empty, Box::pin(stream::empty()))
        .await
        .unwrap();
    assert_eq!(
        c.verify_and_select(&receipt).await.unwrap().version(),
        receipt.version()
    );
    let requests = mock.requests.lock().unwrap();
    let path = format!("/fixture-bucket/{}", receipt.version().key().storage_path());
    assert!(path.starts_with(&format!("/fixture-bucket/owners/{owner_id}/allocations/")));
    assert_eq!(requests[0].target, path);
    assert_eq!(requests[0].body.len(), 0);
    assert_eq!(requests[1].target, format!("{path}?versionId=v1"));
}

#[test]
fn configured_namespace_identity_is_stable_and_binds_bucket_endpoint_and_region() {
    let client = |endpoint: &str, bucket: &str, region: &str, scope| {
        S3AllocationPort::new(
            S3AllocationConfig {
                endpoint: endpoint.into(),
                region: region.into(),
                bucket: bucket.into(),
                scope,
            },
            S3AllocationCredentials {
                access_key_id: "fixture-key".into(),
                secret_access_key: "fixture-secret".into(),
                session_token: None,
            },
        )
        .unwrap()
    };
    let public = Scope::Public;
    let base = client(
        "https://example.invalid",
        "fixture-bucket",
        "region",
        public,
    );
    let same = client(
        "https://example.invalid/",
        "fixture-bucket",
        "region",
        Scope::Owner {
            owner_id: Uuid::new_v4(),
        },
    );
    assert_eq!(base.store_id(), same.store_id());
    for other in [
        client("https://other.invalid", "fixture-bucket", "region", public),
        client("https://example.invalid", "other-bucket", "region", public),
        client(
            "https://example.invalid",
            "fixture-bucket",
            "other-region",
            public,
        ),
    ] {
        assert_ne!(base.store_id(), other.store_id());
    }
}

#[tokio::test]
async fn invalid_or_truncated_input_never_reaches_a_put() {
    let mock = Mock::new(Vec::new()).await;
    let port = mock.client(Scope::Public);
    let c = Allocations::new(&port, &Ledger, TIMEOUT).unwrap();
    for (bytes, error) in [
        (b"Lean modulE".as_slice(), ArtifactError::DigestMismatch),
        (b"short".as_slice(), ArtifactError::LengthMismatch),
    ] {
        assert_eq!(
            c.begin_upload(
                Scope::Public,
                writer(),
                expected(),
                Box::pin(stream::iter([Ok(bytes.to_vec())])),
            )
            .await
            .unwrap_err(),
            error,
        );
    }
    assert_eq!(mock.count(), 0);
}

#[test]
fn invalid_signing_header_inputs_fail_at_construction() {
    let make = |access_key_id: String, session_token: Option<String>| {
        S3AllocationPort::new(
            S3AllocationConfig {
                endpoint: "https://example.invalid".into(),
                region: "fixture-region".into(),
                bucket: "fixture-bucket".into(),
                scope: Scope::Public,
            },
            S3AllocationCredentials {
                access_key_id,
                secret_access_key: "fixture-secret".into(),
                session_token,
            },
        )
    };
    for key in [
        "",
        "line\nbreak",
        "space key",
        "a\tb",
        "a/b",
        "a,b",
        "a=b",
        "aé",
    ] {
        assert!(make(key.into(), None).is_err());
    }
    for token in [
        "",
        "line\nbreak",
        "space token",
        "a\tb",
        "a\r",
        "a\x7f",
        "aé",
    ] {
        assert!(make("fixture-key".into(), Some(token.into())).is_err());
    }
    assert!(make("a".repeat(129), None).is_err());
    assert!(make("fixture-key".into(), Some("a".repeat(8193))).is_err());
    assert!(make("fixture_key-1".into(), Some("fixture+/=".into())).is_ok());
}

#[test]
fn signed_header_values_are_preserved_and_marked_sensitive() {
    use reqwest13::header::{HeaderMap, HeaderValue};
    let mut headers = HeaderMap::new();
    headers.insert("authorization", HeaderValue::from_static("dummy-signature"));
    headers.insert(
        "x-amz-security-token",
        HeaderValue::from_static("dummy-token"),
    );
    headers.insert("content-length", HeaderValue::from_static("11"));
    mark_signed_headers(&mut headers);
    for (name, bytes) in [
        ("authorization", b"dummy-signature".as_slice()),
        ("x-amz-security-token", b"dummy-token".as_slice()),
    ] {
        assert!(headers[name].is_sensitive());
        assert_eq!(headers[name].as_bytes(), bytes);
    }
    assert!(!headers["content-length"].is_sensitive());
}
