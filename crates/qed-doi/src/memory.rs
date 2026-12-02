//! A registrar that keeps DOIs in memory, for tests and a development stack without DataCite.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;

use crate::error::DoiError;
use crate::record::Attributes;
use crate::registrar::{DoiRegistrar, Registration, ensure_under_prefix};

/// What the next call does instead of succeeding.
#[derive(Debug, Clone)]
pub enum Scripted {
    /// Fail without registering.
    Fail(DoiError),
    /// Register, then fail: the answer was lost on the way back.
    RegisterThenFail(DoiError),
}

#[derive(Debug, Default)]
struct State {
    records: BTreeMap<String, Attributes>,
    calls: Vec<String>,
    script: VecDeque<Scripted>,
}

#[derive(Debug)]
pub struct MemoryRegistrar {
    prefix: String,
    state: Mutex<State>,
}

impl MemoryRegistrar {
    pub fn new(prefix: impl Into<String>) -> MemoryRegistrar {
        MemoryRegistrar {
            prefix: prefix.into(),
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves plain data behind; carry on with it.
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queue an outcome for the next call that reaches the registrar.
    pub fn script(&self, outcome: Scripted) {
        self.state().script.push_back(outcome);
    }

    pub fn get(&self, doi: &str) -> Option<Attributes> {
        self.state().records.get(doi).cloned()
    }

    pub fn len(&self) -> usize {
        self.state().records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.state().records.is_empty()
    }

    /// Every DOI a call was made for, in order.
    pub fn calls(&self) -> Vec<String> {
        self.state().calls.clone()
    }
}

#[async_trait]
impl DoiRegistrar for MemoryRegistrar {
    fn prefix(&self) -> &str {
        &self.prefix
    }

    async fn register(&self, attributes: &Attributes) -> Result<Registration, DoiError> {
        ensure_under_prefix(&attributes.doi, &self.prefix)?;
        let mut state = self.state();
        state.calls.push(attributes.doi.clone());
        let store = |state: &mut State| match state
            .records
            .insert(attributes.doi.clone(), attributes.clone())
        {
            Some(_) => Registration::Updated,
            None => Registration::Created,
        };
        match state.script.pop_front() {
            None => Ok(store(&mut state)),
            Some(Scripted::Fail(e)) => Err(e),
            Some(Scripted::RegisterThenFail(e)) => {
                store(&mut state);
                Err(e)
            }
        }
    }
}
