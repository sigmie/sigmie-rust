//! Batch keyword searches and raw engine queries in a single NDJSON request.
use super::{PreparedSemanticSearch, Search, SearchContext, SearchHits, builder::Compiled};
use crate::analytics::Dashboard;
use crate::engine::{Client, Engine, Error, Hit, MultiSearchRequest, SearchResponse};
use serde_json::{Map, Value};

type BatchFormatter<'a> = Box<dyn Fn(&[&Value]) -> Result<Value, String> + Send + Sync + 'a>;

struct NamedEntry<'a> {
    name: String,
    query: Entry<'a>,
}

enum Entry<'a> {
    Search {
        index: String,
        search: Box<Search<'a>>,
    },
    Semantic {
        index: String,
        search: Box<PreparedSemanticSearch<'a>>,
    },
    Raw {
        index: String,
        query: Value,
    },
    Analytics {
        index: String,
        dashboard: Box<Dashboard<'a>>,
    },
    Custom(Vec<MultiSearchRequest>, BatchFormatter<'a>),
}

#[derive(Default)]
pub struct MultiSearch<'a> {
    entries: Vec<NamedEntry<'a>>,
}

#[derive(Debug, PartialEq)]
pub struct MultiSearchResults {
    entries: Vec<MultiSearchResult>,
}

/// One entry's name, result and hits. Duplicate names remain separate entries.
#[derive(Debug, PartialEq)]
pub struct MultiSearchResult {
    name: String,
    result: ResultValue,
}

#[derive(Debug, PartialEq)]
enum ResultValue {
    Raw(Value),
    PhpSummary(Value),
    Search { value: Value, context: Box<SearchContext> },
    WithHits { value: Value, hits: Vec<Value> },
}

impl MultiSearchResult {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn value(&self) -> &Value {
        match &self.result {
            ResultValue::Raw(value)
            | ResultValue::PhpSummary(value)
            | ResultValue::Search { value, .. }
            | ResultValue::WithHits { value, .. } => value,
        }
    }

    pub fn hits(&self) -> &[Value] {
        match &self.result {
            ResultValue::Raw(value) => hit_list(&value["hits"]["hits"]),
            ResultValue::PhpSummary(value) | ResultValue::Search { value, .. } => hit_list(&value["hits"]),
            ResultValue::WithHits { hits, .. } => hits,
        }
    }

    /// The settings used to produce this keyword or semantic response.
    /// Raw, analytics, and custom entries return `None`.
    pub fn context(&self) -> Option<&SearchContext> {
        match &self.result {
            ResultValue::Search { context, .. } => Some(context),
            _ => None,
        }
    }
}

fn hit_list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

impl MultiSearchResults {
    pub fn entries(&self) -> &[MultiSearchResult] {
        &self.entries
    }

    pub fn hits(&self) -> Vec<&Value> {
        self.entries.iter().flat_map(MultiSearchResult::hits).collect()
    }

    pub fn grouped_hits(&self) -> Value {
        let mut groups = Map::new();
        for entry in &self.entries {
            let hits = groups.entry(entry.name()).or_insert_with(|| Value::Array(Vec::new()));
            hits.as_array_mut()
                .expect("grouped hit list")
                .extend_from_slice(entry.hits());
        }
        Value::Object(groups)
    }
}

impl<'a> MultiSearch<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, name: &str, query: Entry<'a>) -> &mut Self {
        self.entries.push(NamedEntry {
            name: name.into(),
            query,
        });
        self
    }

    pub fn add(&mut self, index: &str, name: &str, search: Search<'a>) -> &mut Self {
        self.push(
            name,
            Entry::Search {
                index: index.into(),
                search: Box::new(search),
            },
        )
    }

    pub fn query(&mut self, index: &str, name: &str, query: &super::query::Request) -> &mut Self {
        self.raw(index, name, query.to_raw())
    }

    pub fn raw(&mut self, index: &str, name: &str, mut query: Value) -> &mut Self {
        super::query::normalize_named_sections(&mut query);
        self.push(
            name,
            Entry::Raw {
                index: index.into(),
                query,
            },
        )
    }

    /// Combine one or more validated response slices into one named result.
    pub fn custom(
        &mut self,
        name: &str,
        requests: impl IntoIterator<Item = MultiSearchRequest>,
        format: impl Fn(&[&Value]) -> Result<Value, String> + Send + Sync + 'a,
    ) -> &mut Self {
        self.push(name, Entry::Custom(requests.into_iter().collect(), Box::new(format)))
    }

    pub fn semantic(&mut self, index: &str, name: &str, search: PreparedSemanticSearch<'a>) -> &mut Self {
        self.push(
            name,
            Entry::Semantic {
                index: index.into(),
                search: Box::new(search),
            },
        )
    }

    pub fn analytics(&mut self, index: &str, name: &str, dashboard: Dashboard<'a>) -> &mut Self {
        self.push(
            name,
            Entry::Analytics {
                index: index.into(),
                dashboard: Box::new(dashboard),
            },
        )
    }

    pub fn new_analytics(&mut self, index: &str, name: &str, configure: impl FnOnce(&mut Dashboard<'a>)) -> &mut Self {
        let mut dashboard = Dashboard::default();
        configure(&mut dashboard);
        self.analytics(index, name, dashboard)
    }

    /// Visit keyword, semantic and raw search hits in insertion order. Analytics and custom
    /// entries are skipped. The first request occurs on `next_hit`.
    pub fn lazy<'b>(&'b self, client: &'b Client) -> MultiSearchHits<'b, 'a> {
        MultiSearchHits {
            entries: self.entries.iter(),
            client,
            scan: None,
            finished: false,
        }
    }

    /// Visit the same entries as [`Self::lazy`].
    pub async fn each(&self, client: &Client, mut visit: impl FnMut(Hit)) -> Result<(), Error> {
        let mut hits = self.lazy(client);
        while let Some(hit) = hits.next_hit().await? {
            visit(hit);
        }
        Ok(())
    }

    /// Format captured multi-search responses using the same contract as [`Self::execute`].
    pub fn format_response(&self, engine: Engine, raw: &Value) -> Result<MultiSearchResults, Error> {
        self.format_captured(engine, raw, BatchFormat::Native)
    }

    /// Replay the legacy PHP formatter, which reduces raw query entries to a search summary.
    pub fn format_php_response(&self, engine: Engine, raw: &Value) -> Result<MultiSearchResults, Error> {
        self.format_captured(engine, raw, BatchFormat::Php)
    }

    fn format_captured(&self, engine: Engine, raw: &Value, mode: BatchFormat) -> Result<MultiSearchResults, Error> {
        let captured = raw
            .as_object()
            .ok_or(Error::InvalidResponse("expected a multi-search response object"))?;
        let status = response_status(raw, 200);
        if !(200..300).contains(&status) || !raw["error"].is_null() {
            SearchResponse::decode(status, raw.clone())?;
        }
        let items = captured
            .get("responses")
            .and_then(Value::as_array)
            .ok_or(Error::InvalidResponse("expected multi-search responses"))?;
        let plan = self.plan(engine)?;
        if items.len() != plan.requests.len() {
            return Err(RESPONSE_COUNT_MISMATCH);
        }
        let responses = items
            .iter()
            .map(|item| {
                let mut value = item.clone();
                if let BatchFormat::Php = mode {
                    crate::php_json::stringify_bigints(&mut value);
                }
                SearchResponse::decode(response_status(item, status), value)
            })
            .collect::<Result<Vec<_>, _>>()?;
        plan.format(responses, mode)
    }

    /// Execute a single multi-search request. Raw query entries retain the engine payload.
    pub async fn execute(&self, client: &Client) -> Result<MultiSearchResults, Error> {
        let plan = self.plan(client.engine())?;
        let responses = client.multi_search(&plan.requests).await?;
        plan.format(responses, BatchFormat::Native)
    }

    fn plan(&self, engine: Engine) -> Result<BatchPlan<'_, 'a>, Error> {
        let mut requests = Vec::new();
        let mut entries = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            let formatter = match &entry.query {
                Entry::Search { index, search } => {
                    let search = search.bound_to(engine);
                    let compiled = search.compile(false).map_err(Error::Validation)?;
                    requests.push(MultiSearchRequest::new(index, compiled.request.value.clone()));
                    Format::Search(Box::new((search, compiled)))
                }
                Entry::Semantic { index, search } => {
                    search.check_engine(engine)?;
                    requests.push(MultiSearchRequest::new(index, search.body().clone()));
                    if let Some(facets) = &search.facets {
                        requests.push(MultiSearchRequest::new(index, facets.clone()));
                    }
                    Format::Semantic(search)
                }
                Entry::Raw { index, query } => {
                    requests.push(MultiSearchRequest::new(index, query.clone()));
                    Format::Raw
                }
                Entry::Analytics { index, dashboard } => {
                    let body = dashboard.request().map_err(Error::Validation)?;
                    requests.push(MultiSearchRequest::new(index, body));
                    Format::Analytics(dashboard)
                }
                Entry::Custom(slices, format) => {
                    requests.extend(slices.iter().cloned());
                    Format::Custom(slices.len(), format)
                }
            };
            entries.push((&entry.name, formatter));
        }
        Ok(BatchPlan { requests, entries })
    }
}

struct BatchPlan<'b, 'a> {
    requests: Vec<MultiSearchRequest>,
    entries: Vec<(&'b String, Format<'b, 'a>)>,
}

enum Format<'b, 'a> {
    Search(Box<(Search<'a>, Compiled)>),
    Semantic(&'b PreparedSemanticSearch<'a>),
    Raw,
    Analytics(&'b Dashboard<'a>),
    Custom(usize, &'b BatchFormatter<'a>),
}

#[derive(Clone, Copy)]
enum BatchFormat {
    Native,
    Php,
}

const RESPONSE_COUNT_MISMATCH: Error = Error::InvalidResponse("multi-search response count differs from request");

fn response_status(value: &Value, fallback: u16) -> u16 {
    value["status"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        .unwrap_or(fallback)
}

impl BatchPlan<'_, '_> {
    fn format(self, responses: Vec<SearchResponse>, mode: BatchFormat) -> Result<MultiSearchResults, Error> {
        let mut responses = responses.into_iter();
        let mut entries = Vec::with_capacity(self.entries.len());
        for (name, formatter) in self.entries {
            let result = formatter.format(&mut responses, mode)?;
            entries.push(MultiSearchResult {
                name: name.clone(),
                result,
            });
        }
        if responses.next().is_some() {
            return Err(RESPONSE_COUNT_MISMATCH);
        }
        Ok(MultiSearchResults { entries })
    }
}

impl Format<'_, '_> {
    fn format(
        self,
        responses: &mut impl Iterator<Item = SearchResponse>,
        mode: BatchFormat,
    ) -> Result<ResultValue, Error> {
        if let Self::Custom(count, format) = self {
            let slices = (0..count)
                .map(|_| responses.next().ok_or(RESPONSE_COUNT_MISMATCH))
                .collect::<Result<Vec<_>, _>>()?;
            let slices: Vec<_> = slices.iter().map(SearchResponse::raw).collect();
            let value = format(&slices).map_err(Error::Validation)?;
            let hits = slices
                .iter()
                .flat_map(|slice| hit_list(&slice["hits"]["hits"]))
                .cloned()
                .collect();
            return Ok(ResultValue::WithHits { value, hits });
        }

        let response = responses.next().ok_or(RESPONSE_COUNT_MISMATCH)?;
        let raw = response.raw();
        let status = response.status();
        Ok(match self {
            Self::Search(search) => {
                let (search, compiled) = *search;
                let formatted = search
                    .format_compiled_response(raw, None, status, &compiled)
                    .map_err(Error::Validation)?;
                ResultValue::Search {
                    value: formatted.native,
                    context: Box::new(search.context(&compiled)),
                }
            }
            Self::Semantic(search) => {
                let facets = if search.facets.is_some() {
                    Some(responses.next().ok_or(RESPONSE_COUNT_MISMATCH)?)
                } else {
                    None
                };
                let formatted = search
                    .format(raw, facets.as_ref().map(SearchResponse::raw), status)
                    .map_err(Error::Validation)?;
                ResultValue::Search {
                    value: formatted.native,
                    context: Box::new(search.context()),
                }
            }
            Self::Raw => match mode {
                BatchFormat::Native => ResultValue::Raw(response.into_raw()),
                BatchFormat::Php => ResultValue::PhpSummary(super::response::summary(raw)),
            },
            Self::Analytics(dashboard) => {
                let value = dashboard.format_response(raw).map_err(Error::Validation)?;
                let hits = hit_list(&raw["hits"]["hits"]).to_vec();
                ResultValue::WithHits { value, hits }
            }
            Self::Custom(..) => unreachable!(),
        })
    }
}

/// A paged multi-search cursor. Await `close` to confirm snapshot release when stopping early.
pub struct MultiSearchHits<'b, 'a> {
    entries: std::slice::Iter<'b, NamedEntry<'a>>,
    client: &'b Client,
    scan: Option<SearchHits>,
    finished: bool,
}

impl MultiSearchHits<'_, '_> {
    pub async fn close(&mut self) -> Result<(), Error> {
        self.finished = true;
        if let Some(mut scan) = self.scan.take() {
            scan.close().await?;
        }
        Ok(())
    }

    pub async fn next_hit(&mut self) -> Result<Option<Hit>, Error> {
        if self.finished {
            return Ok(None);
        }
        loop {
            if let Some(scan) = &mut self.scan {
                match scan.next_document().await {
                    Ok(Some(hit)) => return Ok(Some(hit)),
                    Ok(None) => self.scan = None,
                    Err(error) => {
                        self.finished = true;
                        return Err(error);
                    }
                }
            }
            let Some(entry) = self.entries.next() else {
                return Ok(None);
            };
            self.finished = true;
            let scan = match &entry.query {
                Entry::Search { index, search } => search.lazy(self.client, index, 500).await?,
                Entry::Semantic { index, search } => search.lazy(self.client, index, 500).await?,
                Entry::Raw { index, query } => {
                    let mut body = query.clone();
                    body.as_object_mut()
                        .ok_or(Error::InvalidInput("expected a search body object"))?
                        .remove("size");
                    SearchHits::raw(self.client.start_scan(index, &body, "1m").await?)
                }
                Entry::Analytics { .. } | Entry::Custom(..) => {
                    self.finished = false;
                    continue;
                }
            };
            self.scan = Some(scan);
            self.finished = false;
        }
    }
}
