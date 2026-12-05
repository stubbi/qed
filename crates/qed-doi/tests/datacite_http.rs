//! The DataCite adapter against a local HTTP server that records what it receives.

mod support;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::TimeDelta;
use qed_doi::{
    DataCite, DataCiteConfig, DoiError, DoiRegistrar, DoiService, DoiState, EntryRecord, EntryRef,
    EntrySource, EntryStatus, MemoryDoiStore, Registration, Secret, ServiceConfig,
    datacite_attributes,
};
use serde_json::{Value, json};
use support::*;

#[derive(Debug, Clone)]
struct Seen {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Value,
}

/// How the server answers one request.
#[derive(Clone)]
enum Answer {
    /// Store the DOI like DataCite: 201 when new, 200 when it existed.
    Store,
    Status(u16, Value, Vec<(&'static str, &'static str)>),
    /// Store the DOI, then answer only after the client has given up.
    StoreThenHang(Duration),
}

#[derive(Default)]
struct Mock {
    seen: Mutex<Vec<Seen>>,
    answers: Mutex<VecDeque<Answer>>,
    dois: Mutex<BTreeMap<String, Value>>,
}

async fn handle(
    State(mock): State<Arc<Mock>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    mock.seen.lock().unwrap().push(Seen {
        method,
        path: uri.path().to_string(),
        headers,
        body: body.clone(),
    });
    let answer = mock
        .answers
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or(Answer::Store);
    let store = |mock: &Mock| {
        let doi = body["data"]["attributes"]["doi"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let existed = mock
            .dois
            .lock()
            .unwrap()
            .insert(doi, body.clone())
            .is_some();
        if existed {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        }
    };
    match answer {
        Answer::Store => (store(&mock), axum::Json(json!({"data": {}}))).into_response(),
        Answer::Status(code, json_body, headers) => {
            let mut response =
                (StatusCode::from_u16(code).unwrap(), axum::Json(json_body)).into_response();
            for (k, v) in headers {
                response.headers_mut().insert(k, v.parse().unwrap());
            }
            response
        }
        Answer::StoreThenHang(wait) => {
            store(&mock);
            tokio::time::sleep(wait).await;
            StatusCode::OK.into_response()
        }
    }
}

async fn server() -> (Arc<Mock>, String) {
    let mock = Arc::new(Mock::default());
    let app = Router::new().fallback(handle).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (mock, format!("http://{addr}/"))
}

fn client(endpoint: &str) -> DataCite {
    DataCite::new(DataCiteConfig {
        endpoint: endpoint.into(),
        repository_id: "QAPM.QED".into(),
        password: Secret::new("not-the-real-password"),
        prefix: PREFIX.into(),
        timeout: Duration::from_millis(500),
        connect_timeout: Duration::from_millis(500),
    })
    .unwrap()
}

fn attributes(doi: &str) -> qed_doi::Attributes {
    datacite_attributes(
        doi,
        "https://qedsquare.com",
        &theorem_entry(),
        &theorem_record(),
    )
    .unwrap()
    .attributes
}

#[tokio::test]
async fn puts_a_findable_doi_with_basic_auth() {
    let (mock, endpoint) = server().await;
    let datacite = client(&endpoint);
    let attrs = attributes("10.82995/qed.2612.k7q2m");
    assert_eq!(
        datacite.register(&attrs).await.unwrap(),
        Registration::Created
    );
    assert_eq!(
        datacite.register(&attrs).await.unwrap(),
        Registration::Updated
    );

    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    let request = &seen[0];
    assert_eq!(request.method, Method::PUT);
    assert_eq!(request.path, "/dois/10.82995%2Fqed.2612.k7q2m");
    // base64("QAPM.QED:not-the-real-password")
    assert_eq!(
        request.headers["authorization"],
        "Basic UUFQTS5RRUQ6bm90LXRoZS1yZWFsLXBhc3N3b3Jk"
    );
    assert_eq!(request.headers["content-type"], "application/vnd.api+json");
    assert_eq!(request.headers["accept"], "application/vnd.api+json");
    assert!(
        request.headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("qed-doi/")
    );
    assert_eq!(
        request.body,
        json!({"data": {"type": "dois", "attributes": serde_json::to_value(&attrs).unwrap()}})
    );
    assert_eq!(request.body["data"]["attributes"]["event"], "publish");
    assert_eq!(mock.dois.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn refuses_a_doi_outside_the_prefix_before_calling_out() {
    let (mock, endpoint) = server().await;
    let err = client(&endpoint)
        .register(&attributes("10.5281/zenodo.1"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "outside_prefix");
    assert!(mock.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn maps_datacites_answers_to_errors_with_next_steps() {
    let (mock, endpoint) = server().await;
    let datacite = client(&endpoint);
    let attrs = attributes("10.82995/qed.2612.k7q2m");
    let cases: Vec<(Answer, &str)> = vec![
        (
            Answer::Status(
                422,
                json!({"errors": [
                    {"source": "url", "title": "Is not allowed by repository domain settings"},
                    {"title": "Something else"}
                ]}),
                vec![],
            ),
            "datacite_rejected",
        ),
        (
            Answer::Status(401, json!({}), vec![]),
            "datacite_unauthorized",
        ),
        (
            Answer::Status(403, json!({}), vec![]),
            "datacite_unauthorized",
        ),
        (
            Answer::Status(429, json!({}), vec![("retry-after", "7")]),
            "datacite_rate_limited",
        ),
        (
            Answer::Status(503, json!({}), vec![]),
            "datacite_unavailable",
        ),
        (
            Answer::StoreThenHang(Duration::from_secs(2)),
            "datacite_unavailable",
        ),
    ];
    for (answer, code) in cases {
        mock.answers.lock().unwrap().push_back(answer);
        let err = datacite.register(&attrs).await.unwrap_err();
        assert_eq!(err.code(), code, "{err}");
        assert!(!err.next_step().is_empty());
        match err {
            DoiError::Rejected {
                status, details, ..
            } => {
                assert_eq!(status, 422);
                assert_eq!(
                    details,
                    [
                        "url Is not allowed by repository domain settings",
                        "Something else"
                    ]
                );
            }
            DoiError::RateLimited { retry_after } => {
                assert_eq!(retry_after, Some(Duration::from_secs(7)))
            }
            DoiError::Unavailable { reason, .. } if code == "datacite_unavailable" => {
                assert!(
                    reason == "HTTP 503" || reason == "the request timed out",
                    "{reason}"
                )
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn an_unreachable_server_is_unavailable() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let err = client(&endpoint)
        .register(&attributes("10.82995/qed.2612.k7q2m"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "datacite_unavailable");
    assert!(err.is_retryable());
}

struct OneEntry;

#[async_trait::async_trait]
impl EntrySource for OneEntry {
    async fn describe(&self, entry: &EntryRef) -> Result<Option<EntryRecord>, DoiError> {
        Ok((entry == &theorem_entry()).then(theorem_record))
    }
}

#[tokio::test]
async fn a_lost_answer_is_retried_by_put_and_gives_one_doi() {
    let (mock, endpoint) = server().await;
    let store = Arc::new(MemoryDoiStore::new());
    let service = DoiService::new(
        store.clone(),
        Arc::new(client(&endpoint)),
        ServiceConfig::default(),
    );
    let row = service
        .reserve(&theorem_entry(), EntryStatus::Verified, now())
        .await
        .unwrap();

    mock.answers
        .lock()
        .unwrap()
        .push_back(Answer::StoreThenHang(Duration::from_secs(2)));
    let first = service.register_due(&OneEntry, now()).await.unwrap();
    assert_eq!(first.retrying.len(), 1);
    assert_eq!(store.all()[0].state, DoiState::Reserved);

    let second = service
        .register_due(&OneEntry, now() + TimeDelta::minutes(1))
        .await
        .unwrap();
    assert_eq!(second.registered, vec![row.doi.clone()]);

    let paths: Vec<String> = mock
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.path.clone())
        .collect();
    let expected = format!("/dois/{}", row.doi.replace('/', "%2F"));
    assert_eq!(paths, vec![expected.clone(), expected]);
    assert!(
        mock.seen
            .lock()
            .unwrap()
            .iter()
            .all(|s| s.method == Method::PUT)
    );
    assert_eq!(mock.dois.lock().unwrap().len(), 1, "DataCite holds one DOI");
    let stored = store.all();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        (stored[0].state, stored[0].attempts),
        (DoiState::Registered, 2)
    );
}
