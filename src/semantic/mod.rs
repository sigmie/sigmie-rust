//! Embedding adapters, semantic query clauses, and ranking.
mod classify;
mod document;
mod field;
mod image;
mod provider;
mod query;
mod recommend;
mod rerank;

use serde_json::Value;
use std::fmt;

pub use classify::{Classification, ClassificationResult, Example};
pub use document::embed_documents;
pub(crate) use document::{EmbeddingPatch, embed_prepared, populate_combo};
pub(crate) use field::author_mapping;
pub use field::{FieldKind, SemanticField, Similarity, Strategy, VectorField, embedding_mapping};
pub use image::{ImageInput, fetch_image, image_data_uri, image_url, process_image, resize_image};
pub use provider::{
    CohereInput, EmbedInput, EmbeddingMode, EmbeddingProvider, EmbeddingService, EmbeddingValue, HttpEmbeddings,
    HttpTransport, JsonTransport, NoopEmbeddings, ProviderFuture, VectorPool,
};
pub use query::{DocumentBoost, SemanticClauses, SemanticEngine, SemanticInput, SemanticQuery, SemanticSearch};
pub use recommend::{Recommendation, diversify, document_vectors, reciprocal_rank_fusion};
pub use rerank::{HttpReranker, NoopReranker, Ranking, Rerank, RerankProvider, RerankService};

#[derive(Debug)]
pub enum SemanticError {
    Configuration(String),
    InvalidResponse(String),
    Transport(reqwest::Error),
    ProviderHttp(Box<ProviderHttpError>),
    Engine(crate::engine::Error),
    Image(String),
    Dimensions(crate::vector::DimensionMismatch),
}

impl fmt::Display for SemanticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(message) | Self::InvalidResponse(message) | Self::Image(message) => {
                f.write_str(message)
            }
            Self::Transport(error) => fmt::Display::fmt(error, f),
            Self::ProviderHttp(error) => write!(f, "Embedding or reranking provider returned HTTP {}.", error.status),
            Self::Engine(error) => fmt::Display::fmt(error, f),
            Self::Dimensions(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for SemanticError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::Engine(error) => Some(error),
            Self::Dimensions(error) => Some(error),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for SemanticError {
    fn from(error: reqwest::Error) -> Self {
        Self::Transport(error)
    }
}

impl From<crate::engine::Error> for SemanticError {
    fn from(error: crate::engine::Error) -> Self {
        Self::Engine(error)
    }
}

impl From<crate::vector::DimensionMismatch> for SemanticError {
    fn from(error: crate::vector::DimensionMismatch) -> Self {
        Self::Dimensions(error)
    }
}

#[derive(Debug)]
pub struct ProviderHttpError {
    pub status: reqwest::StatusCode,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
}

pub type Result<T> = std::result::Result<T, SemanticError>;

fn is_blank(value: &str) -> bool {
    value.trim_matches(|c: char| c == '\0' || c.is_whitespace()).is_empty()
}

use crate::source::source_values;

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

fn flatten_scalars(value: &Value, out: &mut Vec<String>) {
    if let Some(items) = value.as_array() {
        for item in items {
            flatten_scalars(item, out);
        }
    } else if let Some(value) = scalar_text(value) {
        out.push(value);
    }
}

pub(crate) use query::VectorWindow;
