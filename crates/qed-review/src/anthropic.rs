//! Anthropic's Messages API (`POST /v1/messages`) with a JSON schema for the answer.
//!
//! Request and answer follow https://platform.claude.com/docs/en/api/messages/create and
//! https://platform.claude.com/docs/en/build-with-claude/structured-outputs. API version
//! 2026-10-21 refuses `temperature`, so none is sent.

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

use crate::error::ReviewError;
use crate::provider::{
    Finish, HttpConfig, ProviderAnswer, ProviderRequest, ReviewProvider, client, send, tokens,
};

pub const ANTHROPIC_ENDPOINT: &str = "https://api.anthropic.com";
pub const ANTHROPIC_VERSION: &str = "2026-10-21";

#[derive(Debug)]
pub struct Anthropic {
    http: reqwest::Client,
    config: HttpConfig,
    url: String,
}

impl Anthropic {
    pub fn new(config: HttpConfig) -> Result<Anthropic, ReviewError> {
        Ok(Anthropic {
            http: client(&config)?,
            url: format!("{}/v1/messages", config.endpoint.trim_end_matches('/')),
            config,
        })
    }
}

pub(crate) fn body(model: &str, request: &ProviderRequest<'_>) -> Value {
    json!({
        "model": model,
        "max_tokens": request.max_output_tokens,
        "system": request.system,
        "messages": [{"role": "user", "content": request.user}],
        "output_config": {"format": {"type": "json_schema", "schema": request.schema}},
    })
}

pub(crate) fn answer(
    provider: &str,
    model: &str,
    v: &Value,
) -> Result<ProviderAnswer, ReviewError> {
    if v["type"] != "message" {
        return Err(ReviewError::Unavailable {
            provider: provider.to_string(),
            reason: "the answer is not a message".into(),
            billed: true,
        });
    }
    let text: String = v["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect()
        })
        .unwrap_or_default();
    let stop = v["stop_reason"].as_str().unwrap_or("none");
    let finish = match stop {
        "end_turn" => Finish::Complete,
        "refusal" => Finish::Refused(
            v["stop_details"]["explanation"]
                .as_str()
                .unwrap_or("stop_reason refusal")
                .to_string(),
        ),
        other => Finish::Truncated(format!("stop_reason {other}")),
    };
    let usage = &v["usage"];
    Ok(ProviderAnswer {
        text,
        model_version: v["model"].as_str().unwrap_or(model).to_string(),
        response_id: v["id"].as_str().map(String::from),
        // Everything read counts as input; cache reads are billed lower, so this errs high.
        input_tokens: tokens(&usage["input_tokens"])
            + tokens(&usage["cache_creation_input_tokens"])
            + tokens(&usage["cache_read_input_tokens"]),
        output_tokens: tokens(&usage["output_tokens"]),
        finish,
    })
}

#[async_trait]
impl ReviewProvider for Anthropic {
    fn provider(&self) -> &str {
        "anthropic"
    }

    fn model(&self) -> &str {
        &self.config.model
    }

    async fn complete(&self, request: &ProviderRequest<'_>) -> Result<ProviderAnswer, ReviewError> {
        let body = body(&self.config.model, request);
        let v = send("anthropic", &self.config, || {
            self.http
                .post(&self.url)
                .header("x-api-key", self.config.api_key.expose())
                .header("anthropic-version", ANTHROPIC_VERSION)
                .header(CONTENT_TYPE, "application/json")
                .json(&body)
        })
        .await?;
        answer("anthropic", &self.config.model, &v)
    }
}
