use std::{error, fmt, ops::Deref};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{search::SearchError, semantic::SemanticError};

use super::{BulkResponse, Document};

/// A failure when preparing or executing a Sigmie operation.
#[derive(Debug)]
pub enum Error {
    InvalidInput(&'static str),
    Validation(String),
    /// A schema-aware search could not compile or format a response.
    Search(SearchError),
    /// Serde could not serialize a model into JSON.
    DocumentSerialization(serde_json::Error),
    /// A serialized model must be a JSON object to use as a document source.
    InvalidDocumentSource,
    /// Serde could not map the document source to the requested model.
    DocumentDeserialization(serde_json::Error),
    Embedding(Box<SemanticError>),
    Transport(TransportError),
    NoLiveNodes,
    InvalidResponse(&'static str),
    Lifecycle(String),
    LifecycleRecovery {
        cause: Box<Error>,
        recovery: Box<Error>,
    },
    Engine(Box<EngineError>),
    Bulk(Box<BulkResponse>),
    /// A later request failed after the engine returned some operation results.
    BulkInterrupted {
        partial: Box<BulkResponse>,
        cause: Box<Error>,
    },
}

/// A request failure or an HTTP error returned in strict status mode.
#[derive(Debug)]
pub struct TransportError {
    source: reqwest::Error,
    /// Available when strict HTTP status handling rejects a response.
    pub request: Option<Box<RequestDetails>>,
    /// The response body with signing credentials redacted.
    pub response_body: Option<String>,
}

impl Deref for TransportError {
    type Target = reqwest::Error;

    fn deref(&self) -> &Self::Target {
        &self.source
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.source, formatter)
    }
}

impl error::Error for TransportError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        Some(&self.source)
    }
}

impl TransportError {
    pub(super) fn with_response(error: reqwest::Error, request: RequestDetails, response_body: String) -> Self {
        Self {
            source: error.without_url(),
            request: Some(Box::new(request)),
            response_body: Some(response_body),
        }
    }
}

#[derive(Debug)]
pub struct EngineError {
    pub status: u16,
    pub kind: Option<String>,
    pub reason: Option<String>,
    pub payload: Value,
    pub request: Option<RequestDetails>,
    pub response_body: Option<String>,
}

/// Details of the dispatched request, without authorization headers.
#[derive(Debug)]
pub struct RequestDetails {
    pub method: String,
    pub uri: String,
    /// JSON body or an array of NDJSON records.
    pub body: Option<Value>,
}

impl RequestDetails {
    pub fn get(&self, path: &str) -> Option<&Value> {
        response_value(self.body.as_ref()?, path)
    }
}

impl EngineError {
    pub fn get(&self, path: &str) -> Option<&Value> {
        response_value(&self.payload, path)
    }
}

impl Error {
    pub(super) fn transport(error: reqwest::Error) -> Self {
        Self::Transport(TransportError {
            source: error.without_url(),
            request: None,
            response_body: None,
        })
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Engine(error) => Some(error.status),
            Self::Transport(error) => error.status().map(|status| status.as_u16()),
            Self::Bulk(response) => response.failures().next().map(|item| item.status),
            Self::BulkInterrupted { cause, .. } | Self::LifecycleRecovery { cause, .. } => cause.status(),
            _ => None,
        }
    }

    pub fn kind(&self) -> Option<&str> {
        match self {
            Self::Engine(error) => error.kind.as_deref(),
            Self::BulkInterrupted { cause, .. } | Self::LifecycleRecovery { cause, .. } => cause.kind(),
            Self::Bulk(response) => response.failures().next().map(|item| {
                item.error
                    .get("type")
                    .and_then(Value::as_str)
                    .or_else(|| item.error.as_str())
                    .unwrap_or("bulk_item_failed")
            }),
            _ => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Engine(error) => error.reason.as_deref(),
            Self::Bulk(response) => response.failures().next()?.error["reason"].as_str(),
            Self::BulkInterrupted { cause, .. } | Self::LifecycleRecovery { cause, .. } => cause.reason(),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) | Self::InvalidResponse(message) => formatter.write_str(message),
            Self::Validation(message) | Self::Lifecycle(message) => formatter.write_str(message),
            Self::Search(error) => fmt::Display::fmt(error, formatter),
            Self::DocumentSerialization(error) => write!(formatter, "could not serialize document model: {error}"),
            Self::InvalidDocumentSource => formatter.write_str("expected a document source object"),
            Self::DocumentDeserialization(error) => write!(formatter, "could not deserialize document model: {error}"),
            Self::Embedding(error) => write!(formatter, "embedding generation failed: {error}"),
            Self::LifecycleRecovery { cause, recovery } => {
                write!(formatter, "{cause}. Index lifecycle recovery failed: {recovery}")
            }
            Self::Transport(error) => write!(formatter, "engine transport failed: {error}"),
            Self::NoLiveNodes => formatter.write_str("no live engine nodes"),
            Self::Engine(error) => match &error.kind {
                Some(kind) => write!(formatter, "engine request failed ({}): {kind}", error.status),
                None => write!(formatter, "engine request failed ({})", error.status),
            },
            Self::Bulk(response) => {
                write!(formatter, "{} bulk items failed", response.failures().count())
            }
            Self::BulkInterrupted { partial, cause } => {
                write!(
                    formatter,
                    "bulk stopped after {} item results: {cause}",
                    partial.items.len()
                )
            }
        }
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(&error.source),
            Self::Search(error) => Some(error),
            Self::DocumentSerialization(error) | Self::DocumentDeserialization(error) => Some(error),
            Self::Embedding(error) => Some(error.as_ref()),
            Self::BulkInterrupted { cause, .. } | Self::LifecycleRecovery { cause, .. } => Some(cause.as_ref()),
            _ => None,
        }
    }
}

impl From<SearchError> for Error {
    fn from(error: SearchError) -> Self {
        Self::Search(error)
    }
}

pub(super) fn object(value: &Value) -> Result<&Map<String, Value>, Error> {
    value.as_object().ok_or(Error::InvalidInput("expected a JSON object"))
}

pub(super) fn engine_error(status: u16, payload: Value) -> Error {
    let details = [
        payload.pointer("/failures/0/cause"),
        payload.pointer("/response/failures/0/cause"),
        payload.pointer("/response/error"),
        payload.pointer("/_shards/failures/0/reason"),
        payload.pointer("/error/root_cause/0"),
        payload.pointer("/error/caused_by"),
        payload.get("error"),
        Some(&payload),
    ];
    let kind = details
        .into_iter()
        .flatten()
        .find_map(|detail| detail["type"].as_str().or_else(|| detail.as_str()))
        .map(str::to_owned);
    let reason = details
        .into_iter()
        .flatten()
        .find_map(|detail| detail["reason"].as_str())
        .map(str::to_owned);
    Error::Engine(Box::new(EngineError {
        status,
        kind,
        reason,
        payload,
        request: None,
        response_body: None,
    }))
}

pub(super) fn check_engine_error(status: u16, value: &Value) -> Result<(), Error> {
    let error = &value["error"];
    if !(200..300).contains(&status) || error.is_string() || error["type"].is_string() {
        return Err(engine_error(status, value.clone()));
    }
    Ok(())
}

pub(super) fn failed_shards(payload: &Value) -> bool {
    positive(&payload["_shards"]["failed"])
}

pub(super) fn incomplete_shards(payload: &Value) -> bool {
    let shards = &payload["_shards"];
    failed_shards(payload)
        || shards["successful"]
            .as_u64()
            .zip(shards["total"].as_u64())
            .is_some_and(|(successful, total)| successful < total)
}

pub(super) fn partial_search(payload: &Value) -> bool {
    payload["timed_out"].as_bool() == Some(true)
        || positive(&payload["_clusters"]["partial"])
        || positive(&payload["_clusters"]["failed"])
        || incomplete_shards(payload)
}

pub(super) fn positive(value: &Value) -> bool {
    value.as_u64().unwrap_or(0) > 0
}

/// Resolve dotted paths, preferring the longest literal field name that contains the leaf.
pub fn response_value<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let get = |key: &str| match value {
        Value::Object(object) => object.get(key),
        Value::Array(items) => key.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    };
    get(path).or_else(|| {
        for (split, _) in path.rmatch_indices('.') {
            if let Some(result) = get(&path[..split]).and_then(|child| response_value(child, &path[split + 1..])) {
                return Some(result);
            }
        }
        None
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchTotal {
    pub value: u64,
    pub relation: Option<String>,
}

/// A search hit with its document, score, sort values, and engine metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub document: Document,
    pub score: Option<f64>,
    pub sort: Vec<Value>,
    pub fields: Value,
    pub highlight: Value,
    pub inner_hits: Value,
    pub raw: Value,
}

impl Hit {
    /// Deserialize the hit's source. Use [`Self::document`] for its ID and index.
    ///
    /// # Errors
    ///
    /// Returns [`Error::DocumentDeserialization`] if the source cannot be read as `T`.
    pub fn deserialize<'de, T: Deserialize<'de>>(&'de self) -> Result<T, Error> {
        self.document.deserialize()
    }

    pub fn from_raw(raw: &Value) -> Result<Self, Error> {
        Ok(Self {
            document: Document::from_raw(raw)?,
            score: raw["_score"].as_f64().or_else(|| match raw["_score"].as_str()? {
                "Infinity" => Some(f64::INFINITY),
                "-Infinity" => Some(f64::NEG_INFINITY),
                score => score.parse().ok(),
            }),
            sort: raw["sort"].as_array().cloned().unwrap_or_default(),
            fields: raw["fields"].clone(),
            highlight: raw["highlight"].clone(),
            inner_hits: raw["inner_hits"].clone(),
            raw: raw.clone(),
        })
    }

    /// Serialize a hit while retaining engine metadata outside its typed fields.
    pub fn to_raw(&self) -> Value {
        let mut raw = self.raw.as_object().cloned().unwrap_or_default();
        raw.insert("_source".into(), self.document.source.clone());
        raw.insert("_id".into(), Value::from(self.document.id.as_deref()));
        if let Some(index) = &self.document.index {
            raw.insert("_index".into(), Value::String(index.clone()));
        }
        if let Some(score) = self.score
            && raw.get("_score").and_then(Value::as_f64) != Some(score)
        {
            let value = match score {
                f64::INFINITY => Value::String("Infinity".into()),
                f64::NEG_INFINITY => Value::String("-Infinity".into()),
                score => Value::from(score),
            };
            raw.insert("_score".into(), value);
        }
        if !self.sort.is_empty() {
            raw.insert("sort".into(), Value::Array(self.sort.clone()));
        }
        for (key, value) in [
            ("fields", &self.fields),
            ("highlight", &self.highlight),
            ("inner_hits", &self.inner_hits),
        ] {
            if !value.is_null() {
                raw.insert(key.into(), value.clone());
            }
        }
        Value::Object(raw)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchResponse {
    status: u16,
    raw: Value,
}

impl SearchResponse {
    /// Validate an engine response before exposing its metadata or hits.
    pub fn decode(status: u16, raw: Value) -> Result<Self, Error> {
        check_engine_error(status, &raw)?;
        let failure_status = raw["status"]
            .as_u64()
            .and_then(|code| u16::try_from(code).ok())
            .filter(|code| *code >= 400);
        if failure_status.is_some() || !raw["error"].is_null() || partial_search(&raw) {
            return Err(engine_error(failure_status.unwrap_or(status), raw));
        }
        if !raw.is_object() {
            return Err(Error::InvalidResponse("expected a search response object"));
        }
        Ok(Self { status, raw })
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn raw(&self) -> &Value {
        &self.raw
    }

    pub fn into_raw(self) -> Value {
        self.raw
    }

    /// Replace the hit list while retaining the engine's total and metadata.
    pub fn with_hits(mut self, hits: impl IntoIterator<Item = Value>) -> Result<Self, Error> {
        let hits: Vec<_> = hits.into_iter().collect();
        for hit in &hits {
            object(hit)?;
        }
        let metadata = self.raw.as_object_mut().expect("decoded search response object");
        let hits_metadata = metadata.entry("hits").or_insert_with(|| Value::Object(Map::new()));
        let hits_metadata = hits_metadata
            .as_object_mut()
            .ok_or(Error::InvalidResponse("expected search hit metadata"))?;
        hits_metadata.insert("hits".into(), Value::Array(hits));
        Ok(self)
    }

    pub fn total(&self) -> Option<SearchTotal> {
        let total = &self.raw["hits"]["total"];
        let value = total.as_u64().or_else(|| total["value"].as_u64())?;
        let relation = total["relation"].as_str().map(str::to_owned);
        Some(SearchTotal { value, relation })
    }

    pub fn hits(&self) -> Result<Vec<Hit>, Error> {
        self.raw["hits"]["hits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(Hit::from_raw)
            .collect()
    }

    pub fn aggregation(&self, path: &str) -> Option<&Value> {
        response_value(&self.raw["aggregations"], path)
    }

    pub fn autocompletion(&self) -> Vec<&str> {
        self.raw["suggest"]["autocompletion"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["options"].as_array())
            .flatten()
            .filter_map(|option| option["text"].as_str())
            .collect()
    }
}
