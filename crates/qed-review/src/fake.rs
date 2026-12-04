//! A provider that answers from a script, for tests and a development stack without keys.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;

use crate::error::ReviewError;
use crate::provider::{Finish, ProviderAnswer, ProviderRequest, ReviewProvider};

#[derive(Debug, Clone)]
pub enum FakeAnswer {
    /// The text the model returns, as a complete answer.
    Text(String),
    Refuse,
    Truncate,
    Fail(ReviewError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenRequest {
    pub system: String,
    pub user: String,
    pub max_output_tokens: u32,
}

#[derive(Debug)]
pub struct FakeProvider {
    name: String,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    script: Mutex<VecDeque<FakeAnswer>>,
    seen: Mutex<Vec<SeenRequest>>,
}

impl FakeProvider {
    /// A provider named `name` whose every answer uses the given token counts.
    pub fn new(name: &str, model: &str, input_tokens: u64, output_tokens: u64) -> FakeProvider {
        FakeProvider {
            name: name.into(),
            model: model.into(),
            input_tokens,
            output_tokens,
            script: Mutex::default(),
            seen: Mutex::default(),
        }
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn push(&self, answer: FakeAnswer) {
        Self::lock(&self.script).push_back(answer);
    }

    pub fn seen(&self) -> Vec<SeenRequest> {
        Self::lock(&self.seen).clone()
    }
}

#[async_trait]
impl ReviewProvider for FakeProvider {
    fn provider(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(&self, request: &ProviderRequest<'_>) -> Result<ProviderAnswer, ReviewError> {
        Self::lock(&self.seen).push(SeenRequest {
            system: request.system.to_string(),
            user: request.user.to_string(),
            max_output_tokens: request.max_output_tokens,
        });
        let next = Self::lock(&self.script).pop_front();
        let (text, finish) = match next {
            Some(FakeAnswer::Text(t)) => (t, Finish::Complete),
            Some(FakeAnswer::Refuse) => (String::new(), Finish::Refused("scripted refusal".into())),
            Some(FakeAnswer::Truncate) => (
                "{\"faithful\":".into(),
                Finish::Truncated("stop_reason max_tokens".into()),
            ),
            Some(FakeAnswer::Fail(e)) => return Err(e),
            None => {
                return Err(ReviewError::Unavailable {
                    provider: self.name.clone(),
                    reason: "the fake has no answer scripted".into(),
                    billed: false,
                });
            }
        };
        Ok(ProviderAnswer {
            text,
            model_version: format!("{}-fake-1", self.model),
            response_id: Some(format!("fake-{}", uuid::Uuid::new_v4())),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            finish,
        })
    }
}
