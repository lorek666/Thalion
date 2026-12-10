//! Bounded model discovery and local suggestions for the desktop model picker.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::de::DeserializeOwned;
use thalion_core::provider::{ModelInfo, ProviderError};

use crate::openai::{ProviderResponse, SecretKey};
use crate::selfcheck::sort_models_by_mainstream_priority;

pub(crate) const MAX_PAGES: usize = 8;
const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_MODELS: usize = 4096;
const MAX_ID_BYTES: usize = 512;
const MAX_CURSOR_BYTES: usize = 1024;
const MAX_SUGGESTIONS: usize = 8;
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);

/// One ranked snapshot of discovered chat models. No connection or credentials are retained.
pub struct ModelCatalog {
    entries: Vec<ModelInfo>,
    partial: bool,
}

impl ModelCatalog {
    /// The first eight matching suggestions, or the default suggestions for an empty query.
    pub fn search(&self, query: &str) -> Vec<ModelInfo> {
        let query = query.trim();
        if query.len() > MAX_ID_BYTES {
            return Vec::new();
        }
        let needle = query.to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|model| needle.is_empty() || model.id.to_ascii_lowercase().contains(&needle))
            .take(MAX_SUGGESTIONS)
            .cloned()
            .collect()
    }

    /// Whether a discovery limit or unusable continuation prevented a complete snapshot.
    pub fn is_partial(&self) -> bool {
        self.partial
    }
}

pub(crate) struct Page {
    pub models: Vec<ModelInfo>,
    pub next: Continuation,
}

impl Page {
    pub(crate) fn checked(self, key: &SecretKey) -> Result<Self, ProviderError> {
        if self
            .models
            .iter()
            .any(|model| model.id.contains(key.expose()))
            || matches!(&self.next, Continuation::Cursor(cursor) if cursor.contains(key.expose()))
        {
            return Err(ProviderError::Network("invalid model list".into()));
        }
        Ok(self)
    }
}

pub(crate) enum Continuation {
    End,
    Cursor(String),
    Unavailable,
}

pub(crate) async fn collect_pages<Fut>(
    timeout: Duration,
    pages: usize,
    mut fetch: impl FnMut(Option<String>, Duration) -> Fut,
) -> Result<ModelCatalog, ProviderError>
where
    Fut: Future<Output = Result<Page, ProviderError>>,
{
    let started = Instant::now();
    let budget = timeout.min(MODELS_TIMEOUT);
    let mut time_left = budget;
    let mut cursor = None;
    let mut cursors = HashSet::new();
    let mut ids = HashSet::new();
    let mut entries = Vec::new();
    let mut partial = true;
    'pages: for _ in 0..pages {
        if time_left.is_zero() {
            return Err(ProviderError::Timeout);
        }
        let page = fetch(cursor.take(), time_left).await?;
        for model in page.models {
            let id = &model.id;
            if id.is_empty()
                || id.len() > MAX_ID_BYTES
                || id.trim() != id
                || id.chars().any(char::is_control)
            {
                continue;
            }
            if ids.insert(id.clone()) {
                if entries.len() == MAX_MODELS {
                    break 'pages;
                }
                entries.push(model);
            }
        }
        let next = match page.next {
            Continuation::End => {
                partial = false;
                break;
            }
            Continuation::Unavailable => break,
            Continuation::Cursor(next) => next,
        };
        if next.trim().is_empty()
            || next.len() > MAX_CURSOR_BYTES
            || next.chars().any(char::is_control)
            || !cursors.insert(next.clone())
        {
            break;
        }
        cursor = Some(next);
        time_left = budget.saturating_sub(started.elapsed());
    }
    sort_models_by_mainstream_priority(&mut entries);
    if started.elapsed() >= budget {
        return Err(ProviderError::Timeout);
    }
    Ok(ModelCatalog { entries, partial })
}

pub(crate) async fn read_page<T: DeserializeOwned>(
    response: ProviderResponse,
) -> Result<T, ProviderError> {
    let mut body = Vec::new();
    let mut chunks = response.byte_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if chunk.len() > MAX_PAGE_BYTES - body.len() {
            return Err(ProviderError::Network(
                "the model list exceeded its size limit".to_owned(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| {
        ProviderError::Network(
            "the model list was not valid JSON or lacked its model array".to_owned(),
        )
    })
}

#[cfg(test)]
mod tests;
