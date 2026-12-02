use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Map, Number, Value, json};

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

#[derive(Default)]
pub struct Rerank {
    pub query: Option<String>,
    pub fields: Vec<String>,
    /// Uses the formatted response's page size when omitted. Falls back to 10 for standalone hits or a zero page size.
    pub top_k: Option<usize>,
}

impl Rerank {
    const DEFAULT_TOP_K: usize = 10;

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
        let page_size = response["per_page"]
            .as_u64()
            .and_then(|size| usize::try_from(size).ok());
        let limit = self
            .top_k
            .or(page_size.filter(|size| *size > 0))
            .unwrap_or(Self::DEFAULT_TOP_K);
        self.run_hits(hits, query, limit, provider).await
    }

    pub fn payload(&self, hits: &[Value]) -> Vec<String> {
        hits.iter()
            .map(|hit| {
                let source = &hit["_source"];
                if self.fields.is_empty() {
                    return yaml_document(source.as_object().unwrap_or(&Map::new()));
                }
                let selected = self
                    .fields
                    .iter()
                    .filter_map(|field| {
                        let values = source_values(source, field);
                        match values.as_slice() {
                            [] => None,
                            [value] => Some((field.clone(), (*value).clone())),
                            _ => Some((field.clone(), json!(values))),
                        }
                    })
                    .collect();
                yaml_document(&selected)
            })
            .collect()
    }

    pub async fn run(&self, hits: &[Value], provider: &dyn RerankProvider) -> Result<Vec<Value>> {
        let limit = self.top_k.unwrap_or(Self::DEFAULT_TOP_K);
        self.run_hits(hits, self.query.as_deref(), limit, provider).await
    }

    async fn run_hits(
        &self,
        hits: &[Value],
        query: Option<&str>,
        limit: usize,
        provider: &dyn RerankProvider,
    ) -> Result<Vec<Value>> {
        let Some(query) = query.filter(|query| !is_blank(query)) else {
            return Ok(hits.to_vec());
        };
        let limit = limit.min(hits.len());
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

// NewRerank uses Symfony YAML with inline depth 1. The provider receives the YAML text verbatim.
fn yaml_document(fields: &Map<String, Value>) -> String {
    if fields.is_empty() {
        return "{  }".into();
    }
    let mut output = String::new();
    let string_keys = yaml_string_keys(fields);
    for (key, value) in fields {
        write_yaml_entry(&mut output, key, value, string_keys);
        output.push('\n');
    }
    output
}

fn yaml_string_keys(fields: &Map<String, Value>) -> bool {
    // PHP preserves a JSON object with list-shaped keys as stdClass, whose keys stay strings.
    fields.keys().enumerate().all(|(index, key)| *key == index.to_string())
}

fn write_yaml_entry(output: &mut String, key: &str, value: &Value, string_keys: bool) {
    if !string_keys && key.parse::<i64>().is_ok_and(|number| number.to_string() == key) {
        output.push_str(key);
    } else {
        write_yaml_string(output, key);
    }
    output.push_str(": ");
    write_yaml_value(output, value);
}

fn write_yaml_value(output: &mut String, value: &Value) {
    match value {
        Value::Array(values) if values.is_empty() => output.push_str("{  }"),
        Value::Array(values) => {
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_yaml_value(output, value);
            }
            output.push(']');
        }
        Value::Object(fields) => {
            output.push_str("{ ");
            let string_keys = yaml_string_keys(fields);
            for (index, (key, value)) in fields.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_yaml_entry(output, key, value, string_keys);
            }
            output.push_str(" }");
        }
        Value::String(value) => write_yaml_string(output, value),
        Value::Number(value) => write_yaml_number(output, value),
        Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        Value::Null => output.push_str("null"),
    }
}

fn write_yaml_number(output: &mut String, number: &Number) {
    // The PHP response decoder retains integers above PHP_INT_MAX as strings.
    if crate::php_json::is_php_bigint(number) {
        output.push('\'');
        output.push_str(&number.to_string());
        output.push('\'');
        return;
    }

    let text = crate::php_json::number(number, false);
    output.push_str(&text);
    if number.is_f64() && !text.contains(['.', 'E']) && number.as_f64().is_some_and(|value| value.fract() == 0.0) {
        output.push_str(".0");
    }
}

fn write_yaml_string(output: &mut String, value: &str) {
    if value.bytes().any(|byte| matches!(byte, 1..=6 | 14..=26 | 28..=31)) {
        output.push_str("!!binary ");
        output.push_str(&STANDARD.encode(value));
        return;
    }
    if value.chars().any(|ch| {
        matches!(
            ch,
            '\0'..='\u{1f}' | '\u{7f}' | '\u{85}' | '\u{a0}' | '\u{2028}' | '\u{2029}'
        )
    }) {
        write_yaml_double_quoted(output, value);
        return;
    }

    let quote = value.is_empty()
        || value.starts_with(['-', '?', '|', '<', '>', '=', '!', '%', '@', '`', '\u{feff}'])
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '\u{180e}' || "'\":{}[],&*#?".contains(ch))
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "null" | "~" | "true" | "false" | "y" | "n" | "yes" | "no" | "on" | "off" | ".inf" | ".nan" | "..."
        )
        || yaml_looks_typed(value);
    if !quote {
        output.push_str(value);
        return;
    }

    // Symfony picks double quotes only when escaping the apostrophes would take more bytes.
    let apostrophes = value.bytes().filter(|byte| *byte == b'\'').count();
    let double_escapes = value.bytes().filter(|byte| matches!(byte, b'"' | b'\\')).count();
    if apostrophes > double_escapes {
        write_yaml_double_quoted(output, value);
    } else {
        output.push('\'');
        output.push_str(&value.replace('\'', "''"));
        output.push('\'');
    }
}

fn yaml_looks_typed(value: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if value.bytes().any(|byte| byte.is_ascii_digit()) && value.parse::<f64>().is_ok() {
        return true;
    }
    if let Some(hex) = value.strip_prefix("0x") {
        return !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'_');
    }
    let unsigned = value.strip_prefix('+').unwrap_or(value);
    if let Some(octal) = unsigned.strip_prefix("0o") {
        return !octal.is_empty() && octal.bytes().all(|byte| matches!(byte, b'0'..=b'7' | b'_'));
    }
    if let Some((year, rest)) = value.split_once('-')
        && let Some((month, day)) = rest.split_once('-')
    {
        return year.len() == 4 && month.len() <= 2 && day.len() <= 2 && [year, month, day].into_iter().all(digits);
    }
    let decimal_digits =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit() || byte == b'_');
    let (whole, fraction) = unsigned.split_once('.').map_or((unsigned, None), |(a, b)| (a, Some(b)));
    whole.starts_with(|ch: char| ch.is_ascii_digit()) && decimal_digits(whole) && fraction.is_none_or(decimal_digits)
}

fn write_yaml_double_quoted(output: &mut String, value: &str) {
    output.push('"');
    for ch in value.chars() {
        let escaped = match ch {
            '"' => r#"\""#,
            '\\' => r"\\",
            '\0' => r"\0",
            '\u{7}' => r"\a",
            '\u{8}' => r"\b",
            '\t' => r"\t",
            '\n' => r"\n",
            '\u{b}' => r"\v",
            '\u{c}' => r"\f",
            '\r' => r"\r",
            '\u{1b}' => r"\e",
            '\u{7f}' => r"\x7f",
            '\u{85}' => r"\N",
            '\u{a0}' => r"\_",
            '\u{2028}' => r"\L",
            '\u{2029}' => r"\P",
            _ => {
                output.push(ch);
                continue;
            }
        };
        output.push_str(escaped);
    }
    output.push('"');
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
    // PHP's $ accepts a final LF, which the rebuilt text omits.
    static EXPERIENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(.+) at (.+) from (.+) to (.+?)(?: in (.+))?: (.+)\n?\z")
            .expect("valid legacy experience pattern")
    });

    EXPERIENCE.replace(text, "$1 at $2 from $3 to $4: $6").into_owned()
}
