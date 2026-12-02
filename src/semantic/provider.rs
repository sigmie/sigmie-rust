use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose};
use serde_json::{Value, json};

use super::{ImageInput, ProviderHttpError, Result, SemanticError};
use crate::vector::{is_normalized, normalize};

pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EmbeddingValue {
    Text(String),
    Image(ImageInput),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EmbedInput {
    pub value: EmbeddingValue,
    pub dimensions: Option<usize>,
    omit_default_dimensions: bool,
}

impl EmbedInput {
    /// Embed the supplied string as text. With `None`, use the adapter's default dimensions.
    pub fn new(text: impl Into<String>, dimensions: Option<usize>) -> Self {
        Self::with_value(EmbeddingValue::Text(text.into()), dimensions)
    }

    pub fn image(image: ImageInput, dimensions: Option<usize>) -> Self {
        Self::with_value(EmbeddingValue::Image(image), dimensions)
    }

    pub(super) fn with_value(value: EmbeddingValue, dimensions: Option<usize>) -> Self {
        Self {
            value,
            dimensions,
            omit_default_dimensions: false,
        }
    }

    /// Leave dimensions unspecified even when the adapter supplies a batch default.
    pub fn without_dimensions(text: impl Into<String>) -> Self {
        Self {
            omit_default_dimensions: true,
            ..Self::new(text, None)
        }
    }

    pub fn text(&self) -> Option<&str> {
        match &self.value {
            EmbeddingValue::Text(text) => Some(text),
            EmbeddingValue::Image(_) => None,
        }
    }

    pub fn uses_default_dimensions(&self) -> bool {
        self.dimensions.is_none() && !self.omit_default_dimensions
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddingMode {
    Document,
    Query,
}

pub trait EmbeddingProvider: Send + Sync {
    fn max_batch_size(&self) -> usize;
    fn embed_batch<'a>(&'a self, inputs: &'a [EmbedInput], mode: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>>;

    fn embed<'a>(&'a self, input: &'a EmbedInput, mode: EmbeddingMode) -> ProviderFuture<'a, Vec<f64>> {
        Box::pin(async move { Ok(checked_batch(self, std::slice::from_ref(input), mode).await?.remove(0)) })
    }
}

/// Sigmie's one-dimensional placeholder for applications that disable embeddings.
pub struct NoopEmbeddings;

impl EmbeddingProvider for NoopEmbeddings {
    fn max_batch_size(&self) -> usize {
        100
    }

    fn embed_batch<'a>(&'a self, inputs: &'a [EmbedInput], _: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move { Ok(vec![vec![-1.0]; inputs.len()]) })
    }
}

/// A batch returns vectors in input order. Validate the adapter boundary before
/// the caller writes any vectors to a document or pool.
pub(super) async fn checked_batch(
    provider: &(impl EmbeddingProvider + ?Sized),
    inputs: &[EmbedInput],
    mode: EmbeddingMode,
) -> Result<Vec<Vec<f64>>> {
    let vectors = provider.embed_batch(inputs, mode).await?;
    if vectors.len() != inputs.len()
        || vectors
            .iter()
            .any(|vector| vector.is_empty() || vector.iter().any(|coordinate| !coordinate.is_finite()))
    {
        return Err(SemanticError::InvalidResponse(
            "The embedding provider returned missing or invalid vectors.".into(),
        ));
    }
    Ok(vectors)
}

pub trait JsonTransport: Send + Sync {
    fn post<'a>(&'a self, path: &'a str, body: Value) -> ProviderFuture<'a, Value>;
}

pub struct HttpTransport {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
}

impl HttpTransport {
    pub fn new(base_url: impl Into<String>, token: Option<String>, timeout: Duration) -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder().timeout(timeout).build()?,
            base_url: base_url.into(),
            token,
        })
    }
}

impl JsonTransport for HttpTransport {
    fn post<'a>(&'a self, path: &'a str, body: Value) -> ProviderFuture<'a, Value> {
        Box::pin(async move {
            let url = format!(
                "{}/{}",
                self.base_url.trim_end_matches('/'),
                path.trim_start_matches('/')
            );
            let mut request = self.client.post(url).json(&body);
            if let Some(token) = &self.token {
                request = request.bearer_auth(token);
            }
            let response = request.send().await?;
            let status = response.status();
            if status.is_client_error() || status.is_server_error() {
                let headers = response.headers().clone();
                let body = response.bytes().await?.to_vec();
                return Err(SemanticError::ProviderHttp(Box::new(ProviderHttpError {
                    status,
                    headers,
                    body,
                })));
            }
            Ok(response.json().await?)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CohereInput {
    SearchDocument,
    SearchQuery,
    Classification,
    Clustering,
}

impl CohereInput {
    fn name(self, mode: EmbeddingMode) -> &'static str {
        match (self, mode) {
            (Self::SearchDocument, EmbeddingMode::Document) => "search_document",
            (Self::SearchDocument, EmbeddingMode::Query) | (Self::SearchQuery, _) => "search_query",
            (Self::Classification, _) => "classification",
            (Self::Clustering, _) => "clustering",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddingService {
    OpenAi,
    Voyage,
    /// Send Voyage inputs without task-specific conditioning.
    VoyageLegacy,
    Cohere(CohereInput),
    Infinity,
    InfinityClip,
    JinaClip,
}

impl EmbeddingService {
    fn defaults(self) -> (&'static str, &'static str, u64) {
        match self {
            Self::OpenAi => ("https://api.openai.com", "text-embedding-3-small", 60),
            Self::Voyage => ("https://api.voyageai.com", "voyage-2", 60),
            Self::VoyageLegacy => ("https://api.voyageai.com", "voyage-3", 60),
            Self::Cohere(_) => ("https://api.cohere.ai", "embed-english-v3.0", 60),
            Self::Infinity => ("http://localhost:7997", "BAAI/bge-small-en-v1.5", 60),
            Self::InfinityClip => ("http://localhost:7996", "wkcn/TinyCLIP-ViT-8M-16-Text-3M-YFCC15M", 120),
            Self::JinaClip => ("http://localhost:7996", "ViT-B/32", 120),
        }
    }
}

pub struct HttpEmbeddings<T = HttpTransport> {
    service: EmbeddingService,
    model: String,
    transport: T,
}

impl HttpEmbeddings {
    pub fn new(
        service: EmbeddingService,
        base_url: Option<&str>,
        model: Option<&str>,
        token: Option<String>,
    ) -> Result<Self> {
        let (default_url, default_model, timeout) = service.defaults();
        let transport = HttpTransport::new(base_url.unwrap_or(default_url), token, Duration::from_secs(timeout))?;
        Ok(Self::with_transport(service, model.unwrap_or(default_model), transport))
    }
}

impl<T: JsonTransport> HttpEmbeddings<T> {
    pub fn with_transport(service: EmbeddingService, model: impl Into<String>, transport: T) -> Self {
        Self {
            service,
            model: model.into(),
            transport,
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    fn cohere_dimensions(&self) -> &[usize] {
        match self.model.as_str() {
            "embed-v4.0" => &[256, 512, 1024, 1536],
            "embed-v5.0-fast" | "embed-v5.0-pro" => &[256, 512, 768, 1024, 1536, 2048],
            _ => &[],
        }
    }

    fn openai_default_dimensions(&self) -> usize {
        if self.model == "text-embedding-3-large" {
            3072
        } else {
            1536
        }
    }

    fn voyage_dimensions(&self, dimensions: Option<usize>) -> bool {
        matches!(dimensions, Some(256 | 512 | 1024 | 2048))
            && matches!(
                self.model.as_str(),
                "voyage-3-large"
                    | "voyage-3.5"
                    | "voyage-3.5-lite"
                    | "voyage-code-3"
                    | "voyage-4"
                    | "voyage-4-large"
                    | "voyage-4-lite"
                    | "voyage-code-4"
            )
    }

    fn batch_cost(&self, text: &str, mode: EmbeddingMode) -> usize {
        match self.service {
            EmbeddingService::OpenAi => text.len().min(8192),
            EmbeddingService::Voyage | EmbeddingService::VoyageLegacy => {
                let prefix = match (self.service, mode) {
                    (EmbeddingService::VoyageLegacy, _) => "",
                    (_, EmbeddingMode::Document) => "Represent the document for retrieval: ",
                    (_, EmbeddingMode::Query) => "Represent the query for retrieving supporting documents: ",
                };
                let legacy = self.model.ends_with("-2") || self.model == "voyage-large-2-instruct";
                (text.len() + prefix.len()) * if legacy || !text.is_ascii() { 3 } else { 1 } + 5
            }
            _ => 0,
        }
    }

    fn token_limit(&self) -> usize {
        match self.service {
            EmbeddingService::OpenAi => 300_000,
            EmbeddingService::Voyage | EmbeddingService::VoyageLegacy => match self.model.as_str() {
                "voyage-4-lite" | "voyage-3.5-lite" => 1_000_000,
                "voyage-4" | "voyage-3.5" | "voyage-2" => 320_000,
                "voyage-4-large"
                | "voyage-3-large"
                | "voyage-code-3"
                | "voyage-finance-2"
                | "voyage-law-2"
                | "voyage-large-2-instruct"
                | "voyage-multilingual-2" => 120_000,
                _ => usize::MAX,
            },
            _ => usize::MAX,
        }
    }

    async fn request(
        &self,
        inputs: &[Value],
        dimensions: Option<usize>,
        mode: EmbeddingMode,
        single: bool,
        image: bool,
    ) -> Result<Vec<Vec<f64>>> {
        let input = if single && self.service != EmbeddingService::VoyageLegacy {
            inputs[0].clone()
        } else {
            json!(inputs)
        };
        let mut body = json!({"model": self.model, "input": input});
        let path = match self.service {
            EmbeddingService::OpenAi => {
                if let Some(dims) = dimensions {
                    let fixed = self.model == "text-embedding-ada-002";
                    let limited = matches!(self.model.as_str(), "text-embedding-3-small" | "text-embedding-3-large");
                    if (fixed && dims != 1536) || dims == 0 || (limited && dims > self.openai_default_dimensions()) {
                        return Err(SemanticError::Configuration(format!(
                            "Invalid dimensions for {}: {dims}.",
                            self.model
                        )));
                    }
                    if !fixed {
                        body["dimensions"] = json!(dims);
                    }
                }
                "/v1/embeddings"
            }
            EmbeddingService::Voyage | EmbeddingService::VoyageLegacy => {
                if self.service == EmbeddingService::Voyage {
                    body["input_type"] = json!(if mode == EmbeddingMode::Query {
                        "query"
                    } else {
                        "document"
                    });
                }
                if self.voyage_dimensions(dimensions) {
                    body["output_dimension"] = json!(dimensions);
                }
                "/v1/embeddings"
            }
            EmbeddingService::Cohere(kind) => {
                body = json!({"model": self.model, "texts": inputs, "input_type": kind.name(mode), "embedding_types": ["float"]});
                if dimensions.is_some_and(|dims| self.cohere_dimensions().contains(&dims)) {
                    body["output_dimension"] = json!(dimensions);
                }
                if single && self.cohere_dimensions().is_empty() {
                    "/v1/embed"
                } else {
                    "/v2/embed"
                }
            }
            EmbeddingService::Infinity | EmbeddingService::InfinityClip => {
                if let Some(dims) = dimensions {
                    body["dimensions"] = json!(dims);
                }
                if self.service == EmbeddingService::InfinityClip {
                    body["modality"] = json!(if image { "image" } else { "text" });
                }
                "embeddings"
            }
            EmbeddingService::JinaClip => {
                body = json!({"data": inputs, "execEndpoint": "/"});
                "post"
            }
        };

        let response = self.transport.post(path, body).await?;
        let mut vectors = parse_embeddings(self.service, &response, inputs.len())?;
        if matches!(
            self.service,
            EmbeddingService::Voyage
                | EmbeddingService::VoyageLegacy
                | EmbeddingService::Cohere(_)
                | EmbeddingService::JinaClip
        ) {
            if let Some(dims) = dimensions.filter(|dims| *dims > 0) {
                for vector in &mut vectors {
                    vector.resize(dims, 0.0);
                }
            }
        }
        Ok(vectors)
    }

    fn input(&self, input: &EmbeddingValue) -> Result<(Value, bool)> {
        let value = match (self.service, input) {
            (EmbeddingService::JinaClip, EmbeddingValue::Text(text)) => json!({"text": text}),
            (_, EmbeddingValue::Text(text)) => json!(text),
            (EmbeddingService::InfinityClip, EmbeddingValue::Image(image)) => {
                return Ok((json!(image.uri()), true));
            }
            (EmbeddingService::JinaClip, EmbeddingValue::Image(image)) => match image.blob() {
                Some(blob) => json!({"blob": blob}),
                None => json!({"uri": image.uri()}),
            },
            (_, EmbeddingValue::Image(_)) => {
                return Err(SemanticError::Configuration(
                    "The embedding provider does not support image inputs.".into(),
                ));
            }
        };
        Ok((value, false))
    }
}

impl<T: JsonTransport> EmbeddingProvider for HttpEmbeddings<T> {
    fn max_batch_size(&self) -> usize {
        match self.service {
            EmbeddingService::Cohere(_) => 96,
            EmbeddingService::Voyage | EmbeddingService::VoyageLegacy => 1000,
            EmbeddingService::InfinityClip => 512,
            _ => 2048,
        }
    }

    fn embed_batch<'a>(&'a self, inputs: &'a [EmbedInput], mode: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            type Group = (Option<usize>, bool, Vec<(usize, Value)>);
            let mut groups: Vec<Group> = Vec::new();
            for (position, input) in inputs.iter().enumerate() {
                let (prepared, image) = self.input(&input.value)?;
                let dimensions = if self.service == EmbeddingService::OpenAi && input.uses_default_dimensions() {
                    Some(self.openai_default_dimensions())
                } else {
                    input.dimensions
                };
                if let Some((_, _, entries)) = groups.iter_mut().find(|(d, m, _)| *d == dimensions && *m == image) {
                    entries.push((position, prepared));
                } else {
                    groups.push((dimensions, image, vec![(position, prepared)]));
                }
            }

            let mut vectors = vec![vec![]; inputs.len()];
            for (dimensions, image, entries) in groups {
                let limit = if image { 32 } else { self.max_batch_size() };
                let budget = self.token_limit();
                // PHP applies the token budget independently to each input-count page.
                let windows = entries.chunks(limit).flat_map(|page| {
                    batches(page, page.len(), budget, |(slot, _)| {
                        inputs[*slot].text().map_or(0, |text| self.batch_cost(text, mode))
                    })
                });
                for window in windows {
                    let values: Vec<_> = window.iter().map(|(_, value)| value.clone()).collect();
                    let response = self.request(&values, dimensions, mode, false, image).await?;
                    for ((slot, _), vector) in window.iter().zip(response) {
                        vectors[*slot] = vector;
                    }
                }
            }
            Ok(vectors)
        })
    }

    fn embed<'a>(&'a self, input: &'a EmbedInput, mode: EmbeddingMode) -> ProviderFuture<'a, Vec<f64>> {
        Box::pin(async move {
            let (value, image) = self.input(&input.value)?;
            Ok(self
                .request(&[value], input.dimensions, mode, true, image)
                .await?
                .remove(0))
        })
    }
}

pub(super) fn batches<T>(entries: &[T], limit: usize, budget: usize, cost: impl Fn(&T) -> usize) -> Vec<&[T]> {
    let mut groups = Vec::new();
    let mut start = 0;
    let mut total = 0_usize;
    for (offset, item) in entries.iter().enumerate() {
        let next = cost(item);
        if offset > start && (offset - start == limit || total.saturating_add(next) > budget) {
            groups.push(&entries[start..offset]);
            start = offset;
            total = 0;
        }
        total = total.saturating_add(next);
    }
    if start < entries.len() {
        groups.push(&entries[start..]);
    }
    groups
}

pub(super) fn decode_base64(encoded: &str) -> Option<Vec<u8>> {
    let compact: String = encoded.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    general_purpose::STANDARD
        .decode(&compact)
        .or_else(|_| general_purpose::STANDARD_NO_PAD.decode(&compact))
        .ok()
}

fn parse_vector(value: &Value) -> Result<Vec<f64>> {
    let vector = match value {
        Value::Array(values) => values.iter().map(Value::as_f64).collect::<Option<Vec<_>>>(),
        Value::String(encoded) => decode_base64(encoded)
            .filter(|bytes| bytes.len() % 4 == 0)
            .map(|bytes| {
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|part| f32::from_le_bytes(*part) as f64)
                    .collect()
            }),
        _ => None,
    };
    vector
        .filter(|v| !v.is_empty() && v.iter().all(|coordinate| coordinate.is_finite()))
        .ok_or_else(|| SemanticError::InvalidResponse("Embedding response contains an invalid vector.".into()))
}

fn parse_embeddings(service: EmbeddingService, body: &Value, expected: usize) -> Result<Vec<Vec<f64>>> {
    let status = &body["header"]["status"];
    if service == EmbeddingService::JinaClip && (status["code"] == "ERROR" || status["code"] == 1) {
        let message = status["description"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("Jina executor failed.");
        return Err(SemanticError::InvalidResponse(message.into()));
    }

    let cohere = matches!(service, EmbeddingService::Cohere(_));
    let rows = if cohere {
        &body["embeddings"]["float"]
    } else {
        &body["data"]
    };
    let rows = rows.as_array().filter(|rows| rows.len() == expected).ok_or_else(|| {
        SemanticError::InvalidResponse(format!("Embedding response must contain {expected} vector(s)."))
    })?;

    if cohere {
        return rows.iter().map(parse_vector).collect();
    }

    let mut result = vec![vec![]; expected];
    for (offset, row) in rows.iter().enumerate() {
        let index = match row.get("index") {
            None | Some(Value::Null) => Some(offset),
            Some(value) => value.as_u64().and_then(|index| usize::try_from(index).ok()),
        };
        let slot = index
            .and_then(|index| result.get_mut(index))
            .filter(|vector| vector.is_empty())
            .ok_or_else(|| {
                SemanticError::InvalidResponse(
                    "Embedding response contains an invalid or duplicate input index.".into(),
                )
            })?;
        *slot = parse_vector(&row["embedding"])?;
    }
    Ok(result)
}

pub struct VectorPool {
    entries: HashMap<EmbedInput, Vec<f64>>,
    normalize: bool,
}

impl Default for VectorPool {
    fn default() -> Self {
        Self::new(true)
    }
}

impl VectorPool {
    pub fn new(normalize: bool) -> Self {
        Self {
            entries: HashMap::new(),
            normalize,
        }
    }

    pub fn seed(&mut self, input: EmbedInput, vector: Vec<f64>) {
        self.entries.entry(input).or_insert_with(|| {
            if self.normalize && !is_normalized(&vector, 0.0001) {
                normalize(&vector)
            } else {
                vector
            }
        });
    }

    pub fn get(&self, input: &EmbedInput) -> Option<&[f64]> {
        self.entries.get(input).map(Vec::as_slice)
    }

    pub async fn fetch(&mut self, provider: &dyn EmbeddingProvider, input: EmbedInput) -> Result<&[f64]> {
        if !self.entries.contains_key(&input) {
            let vector = provider.embed(&input, EmbeddingMode::Query).await?;
            self.seed(input.clone(), vector);
        }
        Ok(&self.entries[&input])
    }

    pub async fn fetch_many(&mut self, provider: &dyn EmbeddingProvider, inputs: &[EmbedInput]) -> Result<()> {
        let mut seen = HashSet::new();
        let missing: Vec<_> = inputs
            .iter()
            .filter(|input| !self.entries.contains_key(*input) && seen.insert(*input))
            .cloned()
            .collect();

        for batch in missing.chunks(provider.max_batch_size().max(1)) {
            let result = checked_batch(provider, batch, EmbeddingMode::Query).await?;
            for (input, vector) in batch.iter().zip(result) {
                self.seed(input.clone(), vector);
            }
        }
        Ok(())
    }
}
