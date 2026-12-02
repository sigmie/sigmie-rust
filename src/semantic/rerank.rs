use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use serde_json::{Value, json};

use super::{
    HttpTransport, JsonTransport, ProviderFuture, Result, SemanticError, flatten_scalars, is_blank, provider::batches,
    scalar_text, source_values,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ranking {
    pub index: usize,
    pub score: f64,
}

pub trait RerankProvider: Send + Sync {
    fn rerank<'a>(
        &'a self,
        documents: &'a [String],
        query: &'a str,
        top_k: Option<usize>,
    ) -> ProviderFuture<'a, Vec<Ranking>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerankService {
    Cohere,
    Voyage,
    Infinity,
}

impl RerankService {
    fn defaults(self) -> (&'static str, &'static str) {
        match self {
            Self::Cohere => ("https://api.cohere.com", "rerank-v3.5"),
            Self::Voyage => ("https://api.voyageai.com", "rerank-2.5-lite"),
            Self::Infinity => ("http://localhost:7998", "cross-encoder/ms-marco-MiniLM-L-6-v2"),
        }
    }
}

pub struct HttpReranker<T = HttpTransport> {
    service: RerankService,
    model: String,
    transport: T,
}

impl HttpReranker {
    pub fn new(
        service: RerankService,
        base_url: Option<&str>,
        model: Option<&str>,
        token: Option<String>,
    ) -> Result<Self> {
        let (default_url, default_model) = service.defaults();
        let transport = HttpTransport::new(base_url.unwrap_or(default_url), token, Duration::from_secs(60))?;
        Ok(Self::with_transport(service, model.unwrap_or(default_model), transport))
    }
}

impl<T: JsonTransport> HttpReranker<T> {
    pub fn with_transport(service: RerankService, model: impl Into<String>, transport: T) -> Self {
        Self {
            service,
            model: model.into(),
            transport,
        }
    }

    async fn request(&self, documents: &[String], query: &str, top_k: Option<usize>) -> Result<Vec<Ranking>> {
        let (path, limit_key, results_key) = match self.service {
            RerankService::Cohere => ("/v2/rerank", "top_n", "results"),
            RerankService::Voyage => ("/v1/rerank", "top_k", "data"),
            RerankService::Infinity => ("rerank", "top_n", "results"),
        };
        let mut body = json!({"model": self.model, "query": query, "documents": documents});
        if let Some(top_k) = top_k {
            body[limit_key] = json!(top_k);
        }
        let response = self.transport.post(path, body).await?;
        let rows = response[results_key]
            .as_array()
            .ok_or_else(|| SemanticError::InvalidResponse("Rerank response is missing the result list.".into()))?;
        let rankings = rows
            .iter()
            .map(|row| {
                let index = row["index"]
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .ok_or_else(|| {
                        SemanticError::InvalidResponse("Rerank response contains an invalid document index.".into())
                    })?;
                let score = row["relevance_score"].as_f64().ok_or_else(|| {
                    SemanticError::InvalidResponse("Rerank response contains an invalid relevance score.".into())
                })?;
                Ok(Ranking { index, score })
            })
            .collect::<Result<Vec<_>>>()?;
        validate(&rankings, documents.len())?;
        Ok(rankings)
    }
}

impl<T: JsonTransport> RerankProvider for HttpReranker<T> {
    fn rerank<'a>(
        &'a self,
        documents: &'a [String],
        query: &'a str,
        top_k: Option<usize>,
    ) -> ProviderFuture<'a, Vec<Ranking>> {
        Box::pin(async move {
            if documents.is_empty() || top_k == Some(0) {
                return Ok(Vec::new());
            }
            let chunks = match self.service {
                RerankService::Cohere => vec![documents],
                RerankService::Infinity => documents.chunks(2048).collect(),
                RerankService::Voyage => {
                    let budget = if matches!(self.model.as_str(), "rerank-1" | "rerank-lite-1") {
                        300_000
                    } else {
                        600_000
                    };
                    batches(documents, 1000, budget, |doc| 3 * (query.len() + doc.len()) + 10)
                }
            };
            if chunks.len() == 1 {
                return self.request(documents, query, top_k).await;
            }
            let mut rankings = Vec::new();
            let mut offset = 0;
            for chunk in chunks {
                let ranked = self.request(chunk, query, top_k.map(|k| k.min(chunk.len()))).await?;
                rankings.extend(ranked.into_iter().map(|item| Ranking {
                    index: item.index + offset,
                    ..item
                }));
                offset += chunk.len();
            }
            rankings.sort_by(|a, b| b.score.total_cmp(&a.score));
            if let Some(top_k) = top_k {
                rankings.truncate(top_k);
            }
            Ok(rankings)
        })
    }
}

/// A predictable provider for callers who want to retain the engine order.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopReranker;

impl RerankProvider for NoopReranker {
    fn rerank<'a>(
        &'a self,
        documents: &'a [String],
        _query: &'a str,
        top_k: Option<usize>,
    ) -> ProviderFuture<'a, Vec<Ranking>> {
        Box::pin(async move {
            Ok((0..top_k.unwrap_or(documents.len()).min(documents.len()))
                .map(|index| Ranking { index, score: 0.0 })
                .collect())
        })
    }
}

pub struct Rerank {
    pub query: Option<String>,
    pub fields: Vec<String>,
    pub top_k: usize,
}

impl Default for Rerank {
    fn default() -> Self {
        Self {
            query: None,
            fields: Vec::new(),
            top_k: 10,
        }
    }
}

impl Rerank {
    /// Rerank a formatted search result, using its first nonblank query by default.
    pub async fn run_formatted(&self, response: &Value, provider: &dyn RerankProvider) -> Result<Vec<Value>> {
        crate::search::check_response(response).map_err(SemanticError::InvalidResponse)?;
        let hits = response["hits"].as_array().map(Vec::as_slice).unwrap_or_default();
        let query = self.query.as_deref().or_else(|| {
            response["query_strings"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .find(|query| !is_blank(query))
        });
        Self {
            query: query.map(str::to_owned),
            fields: self.fields.clone(),
            top_k: self.top_k,
        }
        .run(hits, provider)
        .await
    }

    pub fn payload(&self, hits: &[Value]) -> Vec<String> {
        hits.iter()
            .map(|hit| {
                let source = &hit["_source"];
                if self.fields.is_empty() {
                    let Some(values) = source.as_object() else {
                        return "[]\n".into();
                    };
                    return yaml_document(values.iter());
                }
                let selected: BTreeMap<_, _> = self
                    .fields
                    .iter()
                    .filter_map(|field| {
                        let values = source_values(source, field);
                        match values.as_slice() {
                            [] => None,
                            [value] => Some((field, (*value).clone())),
                            _ => Some((field, json!(values))),
                        }
                    })
                    .collect();
                yaml_document(selected.into_iter())
            })
            .collect()
    }

    pub async fn run(&self, hits: &[Value], provider: &dyn RerankProvider) -> Result<Vec<Value>> {
        let Some(query) = self.query.as_deref().filter(|query| !is_blank(query)) else {
            return Ok(hits.to_vec());
        };
        let limit = self.top_k.min(hits.len());
        if limit == 0 {
            return Ok(vec![]);
        }
        let documents = self.payload(hits);
        let mut rankings = provider.rerank(&documents, query, Some(limit)).await?;
        validate(&rankings, hits.len())?;
        rankings.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(apply(hits, rankings.into_iter().take(limit)))
    }

    pub async fn rerank_response(
        &self,
        response: &mut Value,
        provider: &dyn RerankProvider,
        threshold: f64,
    ) -> Result<()> {
        let Some(query) = self.query.as_deref().filter(|query| !is_blank(query)) else {
            return Ok(());
        };
        let Some(hits) = response["hits"]["hits"].as_array().filter(|hits| !hits.is_empty()) else {
            return Ok(());
        };
        let documents: Vec<_> = hits
            .iter()
            .map(|hit| legacy_document(&hit["_source"], &self.fields))
            .collect();
        let mut rankings = provider.rerank(&documents, query, None).await?;
        validate(&rankings, hits.len())?;
        rankings.retain(|item| item.score >= threshold);
        rankings.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
        response["hits"]["hits"] = json!(apply(hits, rankings));
        Ok(())
    }
}

fn validate(rankings: &[Ranking], count: usize) -> Result<()> {
    let mut seen = HashSet::new();
    for ranking in rankings {
        if ranking.index >= count || !seen.insert(ranking.index) {
            return Err(SemanticError::InvalidResponse(
                "Rerank response contains an invalid or duplicate document index.".into(),
            ));
        }
        if !ranking.score.is_finite() {
            return Err(SemanticError::InvalidResponse(
                "Rerank response contains an invalid relevance score.".into(),
            ));
        }
    }
    Ok(())
}

fn apply(hits: &[Value], rankings: impl IntoIterator<Item = Ranking>) -> Vec<Value> {
    rankings
        .into_iter()
        .map(|item| {
            let mut hit = hits[item.index].clone();
            if let Some(raw) = hit.as_object_mut() {
                raw.insert("_rerank_score".into(), json!(item.score));
            }
            hit
        })
        .collect()
}

fn yaml_document<'a>(fields: impl IntoIterator<Item = (&'a String, impl std::borrow::Borrow<Value>)>) -> String {
    let mut result = String::new();
    for (field, value) in fields {
        let field = if field.bytes().all(|c| c.is_ascii_alphabetic() || b"_.-".contains(&c))
            && !field.is_empty()
            && !matches!(
                field.to_ascii_lowercase().as_str(),
                "null" | "true" | "false" | "yes" | "no" | "on" | "off" | "~" | "-" | "---" | "..."
            ) {
            field.clone()
        } else {
            Value::String(field.clone()).to_string()
        };
        result.push_str(&format!("{field}: {}\n", value.borrow()));
    }
    if result.is_empty() { "[]\n".into() } else { result }
}

fn legacy_document(source: &Value, fields: &[String]) -> String {
    fields
        .iter()
        .map(|field| {
            let values = source_values(source, field);
            let text = match values.as_slice() {
                [value] if !value.is_array() => scalar_text(value).unwrap_or_default(),
                _ => {
                    let mut flattened = Vec::new();
                    for value in values {
                        flatten_scalars(value, &mut flattened);
                    }
                    flattened
                        .into_iter()
                        .map(|part| format!("{} | ", omit_branches(&part)))
                        .collect()
                }
            };
            format!("{field}: {text}")
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn omit_branches(text: &str) -> String {
    if let Some((heading, description)) = text.split_once(": ") {
        if let Some((work, years)) = heading.rsplit_once(" from ") {
            if work.contains(" at ") && years.contains(" to ") {
                if let Some((without_branches, _)) = heading.rsplit_once(" in ") {
                    return format!("{without_branches}: {description}");
                }
            }
        }
    }
    text.to_owned()
}
