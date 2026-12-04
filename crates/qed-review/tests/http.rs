//! The Anthropic and OpenAI adapters against a local HTTP server that records what it receives.

mod support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use qed_review::{
    Anthropic, Finish, HttpConfig, MemoryReviewStore, OpenAi, PROMPT, Price, PriceTable,
    ProviderRequest, ReviewError, ReviewProvider, ReviewService, Secret, ServiceConfig,
};
use serde_json::{Value, json};
use support::*;

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Value,
}

#[derive(Clone)]
enum Answer {
    Json(u16, Value, Vec<(&'static str, &'static str)>),
    Hang(Duration),
}

#[derive(Default)]
struct Mock {
    seen: Mutex<Vec<Seen>>,
    answers: Mutex<VecDeque<Answer>>,
}

async fn handle(
    State(mock): State<Arc<Mock>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mock.seen.lock().unwrap().push(Seen {
        path: uri.path().to_string(),
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let answer = mock.answers.lock().unwrap().pop_front();
    match answer {
        Some(Answer::Json(code, body, headers)) => {
            let mut r = (StatusCode::from_u16(code).unwrap(), axum::Json(body)).into_response();
            for (k, v) in headers {
                r.headers_mut().insert(k, v.parse().unwrap());
            }
            r
        }
        Some(Answer::Hang(wait)) => {
            tokio::time::sleep(wait).await;
            StatusCode::OK.into_response()
        }
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn server() -> (Arc<Mock>, String) {
    let mock = Arc::new(Mock::default());
    let app = Router::new().fallback(handle).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (mock, format!("http://{addr}"))
}

fn config(endpoint: &str, model: &str) -> HttpConfig {
    HttpConfig {
        endpoint: endpoint.into(),
        api_key: Secret::new("test-key-not-real"),
        model: model.into(),
        timeout: Duration::from_millis(500),
        connect_timeout: Duration::from_millis(500),
        retries: 2,
        max_retry_wait: Duration::from_millis(10),
    }
}

fn push(mock: &Mock, answer: Answer) {
    mock.answers.lock().unwrap().push_back(answer);
}

fn anthropic_message(text: &str, stop: &str) -> Value {
    json!({
        "type": "message", "id": "msg_01", "role": "assistant", "model": "claude-opus-5-5-20261101",
        "content": [{"type": "text", "text": text}],
        "stop_reason": stop, "stop_sequence": null,
        "usage": {"input_tokens": 1200, "output_tokens": 300, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}
    })
}

fn openai_response(content: Value, status: &str) -> Value {
    json!({
        "object": "response", "id": "resp_01", "model": "gpt-test-2026-11-01", "status": status,
        "incomplete_details": if status == "incomplete" { json!({"reason": "max_output_tokens"}) } else { Value::Null },
        "output": [
            {"type": "reasoning", "id": "rs_01", "summary": []},
            {"type": "message", "id": "msg_01", "role": "assistant", "status": "completed", "content": [content]}
        ],
        "usage": {"input_tokens": 1500, "output_tokens": 400, "total_tokens": 1900}
    })
}

fn request<'a>(schema: &'a Value, user: &'a str) -> ProviderRequest<'a> {
    ProviderRequest {
        system: PROMPT,
        user,
        schema,
        max_output_tokens: 8_000,
    }
}

#[tokio::test]
async fn anthropic_sends_the_prompt_with_a_json_schema() {
    let (mock, endpoint) = server().await;
    let provider = Anthropic::new(config(&endpoint, "claude-opus-5-5")).unwrap();
    let schema = qed_review::prompt::schema().unwrap();
    let user = inputs().render();
    push(
        &mock,
        Answer::Json(200, anthropic_message(NO, "end_turn"), vec![]),
    );
    let answer = provider.complete(&request(&schema, &user)).await.unwrap();
    assert_eq!(answer.text, NO);
    assert_eq!(answer.model_version, "claude-opus-5-5-20261101");
    assert_eq!(answer.response_id.as_deref(), Some("msg_01"));
    assert_eq!((answer.input_tokens, answer.output_tokens), (1200, 300));
    assert_eq!(answer.finish, Finish::Complete);

    let seen = mock.seen.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/v1/messages");
    assert_eq!(seen.headers["x-api-key"], "test-key-not-real");
    assert_eq!(seen.headers["anthropic-version"], "2026-10-21");
    assert_eq!(seen.headers["content-type"], "application/json");
    assert_eq!(
        seen.body,
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 8000,
            "system": PROMPT,
            "messages": [{"role": "user", "content": user}],
            "output_config": {"format": {"type": "json_schema", "schema": schema}}
        })
    );
    assert!(seen.body.get("temperature").is_none());
}

#[tokio::test]
async fn anthropic_refusals_and_truncation_are_not_answers() {
    let (mock, endpoint) = server().await;
    let provider = Anthropic::new(config(&endpoint, "claude-opus-5-5")).unwrap();
    let schema = qed_review::prompt::schema().unwrap();
    push(
        &mock,
        Answer::Json(200, anthropic_message("", "refusal"), vec![]),
    );
    push(
        &mock,
        Answer::Json(200, anthropic_message("{\"faith", "max_tokens"), vec![]),
    );
    let refused = provider.complete(&request(&schema, "u")).await.unwrap();
    assert!(matches!(refused.finish, Finish::Refused(_)));
    let cut = provider.complete(&request(&schema, "u")).await.unwrap();
    assert_eq!(
        cut.finish,
        Finish::Truncated("stop_reason max_tokens".into())
    );
}

#[tokio::test]
async fn openai_sends_a_strict_schema_and_stores_nothing() {
    let (mock, endpoint) = server().await;
    let provider = OpenAi::new(config(&endpoint, "gpt-test")).unwrap();
    let schema = qed_review::prompt::schema().unwrap();
    let user = inputs().render();
    push(
        &mock,
        Answer::Json(
            200,
            openai_response(
                json!({"type": "output_text", "text": YES, "annotations": []}),
                "completed",
            ),
            vec![],
        ),
    );
    let answer = provider.complete(&request(&schema, &user)).await.unwrap();
    assert_eq!(answer.text, YES);
    assert_eq!(answer.model_version, "gpt-test-2026-11-01");
    assert_eq!((answer.input_tokens, answer.output_tokens), (1500, 400));
    assert_eq!(answer.finish, Finish::Complete);

    let seen = mock.seen.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/v1/responses");
    assert_eq!(seen.headers["authorization"], "Bearer test-key-not-real");
    assert_eq!(
        seen.body,
        json!({
            "model": "gpt-test",
            "instructions": PROMPT,
            "input": user,
            "max_output_tokens": 8000,
            "store": false,
            "text": {"format": {"type": "json_schema", "name": "statement_review", "schema": schema, "strict": true}}
        })
    );
}

#[tokio::test]
async fn openai_refusals_and_incomplete_answers_are_not_answers() {
    let (mock, endpoint) = server().await;
    let provider = OpenAi::new(config(&endpoint, "gpt-test")).unwrap();
    let schema = qed_review::prompt::schema().unwrap();
    push(
        &mock,
        Answer::Json(
            200,
            openai_response(
                json!({"type": "refusal", "refusal": "I can't help with that."}),
                "completed",
            ),
            vec![],
        ),
    );
    push(
        &mock,
        Answer::Json(
            200,
            openai_response(json!({"type": "output_text", "text": "{"}), "incomplete"),
            vec![],
        ),
    );
    let refused = provider.complete(&request(&schema, "u")).await.unwrap();
    assert_eq!(
        refused.finish,
        Finish::Refused("I can't help with that.".into())
    );
    let cut = provider.complete(&request(&schema, "u")).await.unwrap();
    assert_eq!(
        cut.finish,
        Finish::Truncated("status incomplete, max_output_tokens".into())
    );
}

#[tokio::test]
async fn answers_that_mean_not_processed_are_retried() {
    let (mock, endpoint) = server().await;
    let provider = Anthropic::new(config(&endpoint, "claude-opus-5-5")).unwrap();
    let schema = qed_review::prompt::schema().unwrap();
    push(
        &mock,
        Answer::Json(
            429,
            json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}}),
            vec![("retry-after", "0")],
        ),
    );
    push(
        &mock,
        Answer::Json(
            529,
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "overloaded"}}),
            vec![],
        ),
    );
    push(
        &mock,
        Answer::Json(200, anthropic_message(NO, "end_turn"), vec![]),
    );
    let answer = provider.complete(&request(&schema, "u")).await.unwrap();
    assert_eq!(answer.text, NO);
    assert_eq!(mock.seen.lock().unwrap().len(), 3);

    for _ in 0..3 {
        push(
            &mock,
            Answer::Json(529, json!({"error": {"message": "overloaded"}}), vec![]),
        );
    }
    let err = provider.complete(&request(&schema, "u")).await.unwrap_err();
    assert_eq!(err.code(), "provider_rate_limited", "{err}");
    assert_eq!(
        mock.seen.lock().unwrap().len(),
        6,
        "two retries, then give up"
    );
}

#[tokio::test]
async fn errors_carry_codes_and_whether_the_call_was_billed() {
    let (mock, endpoint) = server().await;
    let provider = OpenAi::new(config(&endpoint, "gpt-test")).unwrap();
    let schema = qed_review::prompt::schema().unwrap();
    push(
        &mock,
        Answer::Json(
            401,
            json!({"error": {"message": "Incorrect API key"}}),
            vec![],
        ),
    );
    let err = provider.complete(&request(&schema, "u")).await.unwrap_err();
    assert_eq!(err.code(), "provider_unauthorized");
    assert!(err.next_step().contains("qed-openai"));

    push(
        &mock,
        Answer::Json(
            400,
            json!({"error": {"message": "Invalid schema: maxLength is not supported"}}),
            vec![],
        ),
    );
    let err = provider.complete(&request(&schema, "u")).await.unwrap_err();
    assert_eq!(err.code(), "provider_bad_request");
    assert!(err.to_string().contains("maxLength"));
    assert!(!err.is_retryable());

    push(&mock, Answer::Hang(Duration::from_secs(2)));
    let err = provider.complete(&request(&schema, "u")).await.unwrap_err();
    assert!(
        matches!(err, ReviewError::Unavailable { billed: true, .. }),
        "{err:?}"
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let err = OpenAi::new(config(&closed, "gpt-test"))
        .unwrap()
        .complete(&request(&schema, "u"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ReviewError::Unavailable { billed: false, .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_review_through_both_adapters_end_to_end() {
    let (anthropic_mock, anthropic_endpoint) = server().await;
    let (openai_mock, openai_endpoint) = server().await;
    push(
        &anthropic_mock,
        Answer::Json(200, anthropic_message(NO, "end_turn"), vec![]),
    );
    push(
        &openai_mock,
        Answer::Json(
            200,
            openai_response(json!({"type": "output_text", "text": NO}), "completed"),
            vec![],
        ),
    );
    let providers: Vec<Arc<dyn ReviewProvider>> = vec![
        Arc::new(Anthropic::new(config(&anthropic_endpoint, "claude-opus-5-5")).unwrap()),
        Arc::new(OpenAi::new(config(&openai_endpoint, "gpt-test")).unwrap()),
    ];
    let mut prices = PriceTable::default();
    prices.insert(
        "anthropic",
        "claude-opus-5-5",
        Price::parse("4:20").unwrap(),
    );
    prices.insert("openai", "gpt-test", Price::parse("1.25:10").unwrap());
    let store = Arc::new(MemoryReviewStore::new());
    let service = ReviewService::new(
        store.clone(),
        providers,
        prices,
        ServiceConfig {
            monthly_budget_micro_usd: 5_000_000,
            ..ServiceConfig::default()
        },
    )
    .unwrap();
    service.request(&subject(), now()).await.unwrap();
    let report = service
        .run_due(&Source::with(subject(), inputs()), now())
        .await
        .unwrap();
    assert_eq!(report.reviewed.len(), 2);
    assert!(report.agreements[0].agree);
    let versions: Vec<String> = store
        .reviews()
        .into_iter()
        .map(|r| r.model_version)
        .collect();
    assert_eq!(
        versions,
        ["claude-opus-5-5-20261101", "gpt-test-2026-11-01"]
    );
    // 1,200 × $4 + 300 × $20 = 10,800 µ$; 1,500 × $1.25 + 400 × $10 = 5,875 µ$.
    assert_eq!(report.spent_micro_usd, 16_675);
}
