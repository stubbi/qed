//! OpenAI's Responses API (`POST /v1/responses`) with a strict JSON schema for the answer.
//!
//! Request and answer follow https://developers.openai.com/api/reference/resources/responses and
//! the structured outputs guide. `store: false` keeps the request out of OpenAI's stored responses.

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

use crate::error::ReviewError;
use crate::prompt::SCHEMA_NAME;
use crate::provider::{
    Finish, HttpConfig, ProviderAnswer, ProviderRequest, ReviewProvider, client, send, tokens,
};

pub const OPENAI_ENDPOINT: &str = "https://api.openai.com";

#[derive(Debug)]
pub struct OpenAi {
    http: reqwest::Client,
    config: HttpConfig,
    url: String,
}

impl OpenAi {
    pub fn new(config: HttpConfig) -> Result<OpenAi, ReviewError> {
        Ok(OpenAi {
            http: client(&config)?,
            url: format!("{}/v1/responses", config.endpoint.trim_end_matches('/')),
            config,
        })
    }
}

pub(crate) fn body(model: &str, request: &ProviderRequest<'_>) -> Value {
    json!({
        "model": model,
        "instructions": request.system,
        "input": request.user,
        "max_output_tokens": request.max_output_tokens,
        "store": false,
        "text": {"format": {
            "type": "json_schema",
            "name": SCHEMA_NAME,
            "schema": request.schema,
            "strict": true
        }},
    })
}

pub(crate) fn answer(
    provider: &str,
    model: &str,
    v: &Value,
) -> Result<ProviderAnswer, ReviewError> {
    let mut text = String::new();
    let mut refusal = None;
    for item in v["output"].as_array().into_iter().flatten() {
        if item["type"] != "message" {
            continue;
        }
        for part in item["content"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("output_text") => text.push_str(part["text"].as_str().unwrap_or_default()),
                Some("refusal") => {
                    refusal = Some(part["refusal"].as_str().unwrap_or("refusal").to_string())
                }
                _ => {}
            }
        }
    }
    let status = v["status"].as_str().unwrap_or("none");
    let finish = match (refusal, status) {
        (Some(reason), _) => Finish::Refused(reason),
        (None, "completed") => Finish::Complete,
        (None, other) => Finish::Truncated(format!(
            "status {other}{}",
            v["incomplete_details"]["reason"]
                .as_str()
                .map(|r| format!(", {r}"))
                .unwrap_or_default()
        )),
    };
    if v["object"] != "response" {
        return Err(ReviewError::Unavailable {
            provider: provider.to_string(),
            reason: "the answer is not a response".into(),
            billed: true,
        });
    }
    let usage = &v["usage"];
    Ok(ProviderAnswer {
        text,
        model_version: v["model"].as_str().unwrap_or(model).to_string(),
        response_id: v["id"].as_str().map(String::from),
        input_tokens: tokens(&usage["input_tokens"]),
        output_tokens: tokens(&usage["output_tokens"]),
        finish,
    })
}

#[async_trait]
impl ReviewProvider for OpenAi {
    fn provider(&self) -> &str {
        "openai"
    }

    fn model(&self) -> &str {
        &self.config.model
    }

    async fn complete(&self, request: &ProviderRequest<'_>) -> Result<ProviderAnswer, ReviewError> {
        let body = body(&self.config.model, request);
        let v = send("openai", &self.config, || {
            self.http
                .post(&self.url)
                .bearer_auth(self.config.api_key.expose())
                .header(CONTENT_TYPE, "application/json")
                .json(&body)
        })
        .await?;
        answer("openai", &self.config.model, &v)
    }
}
