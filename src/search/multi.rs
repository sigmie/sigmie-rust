//! Batch keyword searches and raw engine queries in a single NDJSON request.
use super::{PreparedSemanticSearch, Search, SearchHits};
use crate::analytics::Dashboard;
use crate::engine::{Client, Error, Hit, MultiSearchRequest};
use serde_json::{Value, json};

type BatchFormatter<'a> = Box<dyn Fn(&[&Value]) -> Result<Value, String> + Send + Sync + 'a>;

enum Entry<'a> {
    Search(Box<Search<'a>>),
    Semantic(Box<PreparedSemanticSearch<'a>>),
    Raw(Value),
    Analytics(Box<Dashboard<'a>>),
    Custom(Vec<MultiSearchRequest>, BatchFormatter<'a>),
}
#[derive(Default)]
pub struct MultiSearch<'a> {
    entries: Vec<(String, String, Entry<'a>)>,
}

pub struct MultiSearchResults {
    pub results: Vec<(String, Value)>,
    raw_hits: std::collections::BTreeMap<usize, Vec<Value>>,
}
fn result_hits(result: &Value) -> &[Value] {
    result["hits"]
        .as_array()
        .or_else(|| result["hits"]["hits"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default()
}
impl MultiSearchResults {
    fn hits_at<'a>(&'a self, position: usize, result: &'a Value) -> &'a [Value] {
        self.raw_hits.get(&position).map_or_else(|| result_hits(result), Vec::as_slice)
    }

    pub fn hits(&self) -> Vec<&Value> {
        self.results
            .iter()
            .enumerate()
            .flat_map(|(position, (_, result))| self.hits_at(position, result))
            .collect()
    }
    pub fn grouped_hits(&self) -> Value {
        let mut groups = json!({});
        for (position, (name, result)) in self.results.iter().enumerate() {
            groups
                .as_object_mut()
                .unwrap()
                .entry(name)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .extend(self.hits_at(position, result).iter().cloned());
        }
        groups
    }
}
impl<'a> MultiSearch<'a> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn add(&mut self, index: &str, name: &str, search: Search<'a>) -> &mut Self {
        self.entries
            .push((name.into(), index.into(), Entry::Search(Box::new(search))));
        self
    }
    pub fn query(&mut self, index: &str, name: &str, query: &super::query::Request) -> &mut Self {
        self.raw(index, name, query.to_raw())
    }

    pub fn raw(&mut self, index: &str, name: &str, mut query: Value) -> &mut Self {
        super::query::normalize_named_sections(&mut query);
        self.entries
            .push((name.into(), index.into(), Entry::Raw(query)));
        self
    }

    /// Combine one or more validated response slices into one named result.
    pub fn custom(
        &mut self,
        name: &str,
        requests: impl IntoIterator<Item = MultiSearchRequest>,
        format: impl Fn(&[&Value]) -> Result<Value, String> + Send + Sync + 'a,
    ) -> &mut Self {
        self.entries.push((name.into(), String::new(),
            Entry::Custom(requests.into_iter().collect(), Box::new(format))));
        self
    }
    pub fn semantic(&mut self, index: &str, name: &str, search: PreparedSemanticSearch<'a>) -> &mut Self {
        self.entries.push((name.into(), index.into(), Entry::Semantic(Box::new(search))));
        self
    }
    pub fn analytics(&mut self, index: &str, name: &str, dashboard: Dashboard<'a>) -> &mut Self {
        self.entries.push((name.into(), index.into(), Entry::Analytics(Box::new(dashboard))));
        self
    }

    pub fn new_analytics(&mut self, index: &str, name: &str, configure: impl FnOnce(&mut Dashboard<'a>)) -> &mut Self {
        let mut dashboard = Dashboard::default();
        configure(&mut dashboard);
        self.analytics(index, name, dashboard)
    }

    /// Iterate over entries in insertion order. The first request occurs on `next_hit`.
    pub fn lazy<'b>(&'b self, client: &'b Client) -> MultiSearchHits<'b, 'a> {
        MultiSearchHits { entries: self.entries.iter(), client, scan: None, finished: false }
    }

    pub async fn each(&self, client: &Client, mut visit: impl FnMut(Hit)) -> Result<(), Error> {
        let mut hits = self.lazy(client);
        while let Some(hit) = hits.next_hit().await? { visit(hit); }
        Ok(())
    }

    /// Format an existing engine multi-search response in the order of this batch.
    /// Raw query entries use Sigmie's compact search summary.
    pub fn format_response(&self, engine: crate::engine::Engine, raw: &Value) -> Result<MultiSearchResults, String> {
        super::response::check(raw)?;
        let responses = raw["responses"].as_array().ok_or("Expected multi-search responses.")?;
        let mut results = Vec::with_capacity(responses.len());
        let mut raw_hits = std::collections::BTreeMap::new();
        let mut responses = responses.iter();
        let mismatch = "Multi-search response count differs from request.";
        for (name, _, entry) in &self.entries {
            if let Entry::Custom(requests, format) = entry {
                let slices = (0..requests.len()).map(|_| {
                    let response = responses.next().ok_or(mismatch)?;
                    if !response.is_object() { return Err("Expected a search response object.".into()); }
                    super::response::check(response)?;
                    Ok::<_, String>(response)
                }).collect::<Result<Vec<_>, _>>()?;
                raw_hits.insert(results.len(), slices.iter().flat_map(|slice| result_hits(slice).iter().cloned()).collect());
                results.push((name.clone(), format(&slices)?));
                continue;
            }
            let response = responses.next().ok_or(mismatch)?;
            if !response.is_object() { return Err("Expected a search response object.".into()); }
            super::response::check(response)?;
            let value = match entry {
                Entry::Search(search) => {
                    let status = response["status"].as_u64().unwrap_or(200);
                    search.bound_to(engine).format_response(response, None,
                        u16::try_from(status).map_err(|_| "Invalid HTTP status.")?)?
                }
                Entry::Raw(_) => super::response::summary(response),
                Entry::Semantic(search) => {
                    search.check_engine(engine).map_err(|error| error.to_string())?;
                    let facets = if search.facets.is_some() { Some(responses.next().ok_or(mismatch)?) } else { None };
                    let status = u16::try_from(response["status"].as_u64().unwrap_or(200)).map_err(|_| "Invalid HTTP status.")?;
                    search.format(response, facets, status)?
                }
                Entry::Analytics(dashboard) => {
                    raw_hits.insert(results.len(), result_hits(response).to_vec());
                    dashboard.format_response(response)?
                }
                Entry::Custom(..) => unreachable!(),
            };
            results.push((name.clone(), value));
        }
        if responses.next().is_some() { return Err(mismatch.into()); }
        Ok(MultiSearchResults { results, raw_hits })
    }

    pub async fn execute(&self, client: &Client) -> Result<MultiSearchResults, Error> {
        let mut requests = vec![];
        let mut plans = vec![];
        for (name, index, entry) in &self.entries {
            if let Entry::Custom(raw, _) = entry {
                requests.extend(raw.iter().cloned());
                plans.push((name, entry, None));
                continue;
            }
            let (body, plan) = match entry {
                Entry::Search(search) => {
                    let search = search.bound_to(client.engine());
                    let plan = search.compile(false).map_err(Error::Validation)?;
                    (plan.request.value.clone(), Some((search, plan)))
                }
                Entry::Raw(raw) => (raw.clone(), None),
                Entry::Semantic(search) => {
                    search.check_engine(client.engine())?;
                    (search.body().clone(), None)
                }
                Entry::Analytics(dashboard) => (dashboard.request().map_err(Error::Validation)?, None),
                Entry::Custom(..) => unreachable!(),
            };
            plans.push((name, entry, plan));
            requests.push(MultiSearchRequest::new(index, body));
            if let Entry::Semantic(search) = entry && let Some(facets) = &search.facets {
                requests.push(MultiSearchRequest::new(index, facets.clone()));
            }
        }
        let responses = client.multi_search(&requests).await?;
        let mut results = Vec::with_capacity(responses.len());
        let mut raw_hits = std::collections::BTreeMap::new();
        let mut responses = responses.into_iter();
        for (name, entry, plan) in plans {
            if let Entry::Custom(requests, format) = entry {
                let slices = (0..requests.len()).map(|_| {
                    responses.next().ok_or(Error::InvalidResponse("missing multi-search result"))
                }).collect::<Result<Vec<_>, _>>()?;
                let slices: Vec<_> = slices.iter().map(|response| response.raw()).collect();
                raw_hits.insert(results.len(), slices.iter().flat_map(|slice| result_hits(slice).iter().cloned()).collect());
                results.push((name.clone(), format(&slices).map_err(Error::Validation)?));
                continue;
            }
            let response = responses.next().ok_or(Error::InvalidResponse("missing multi-search result"))?;
            let raw = response.raw();
            let formatted = if let Some((search, plan)) = plan {
                search
                    .format_compiled_response(raw, None, response.status(), &plan)
                    .map_err(Error::Validation)?
            } else if let Entry::Semantic(search) = entry {
                let facets = if search.facets.is_some() {
                    Some(responses.next().ok_or(Error::InvalidResponse("missing semantic facet result"))?)
                } else { None };
                search.format(raw, facets.as_ref().map(|r| r.raw()), response.status()).map_err(Error::Validation)?
            } else if let Entry::Analytics(dashboard) = entry {
                raw_hits.insert(results.len(), result_hits(raw).to_vec());
                dashboard.format_response(raw).map_err(Error::Validation)?
            } else {
                raw.clone()
            };
            results.push((name.clone(), formatted));
        }
        Ok(MultiSearchResults { results, raw_hits })
    }
}

/// A paged multi-search cursor. Await `close` to confirm snapshot release when stopping early.
pub struct MultiSearchHits<'b, 'a> {
    entries: std::slice::Iter<'b, (String, String, Entry<'a>)>,
    client: &'b Client,
    scan: Option<SearchHits>,
    finished: bool,
}

impl MultiSearchHits<'_, '_> {
    pub async fn close(&mut self) -> Result<(), Error> {
        self.finished = true;
        if let Some(mut scan) = self.scan.take() { scan.close().await?; }
        Ok(())
    }

    pub async fn next_hit(&mut self) -> Result<Option<Hit>, Error> {
        if self.finished { return Ok(None); }
        loop {
            if let Some(scan) = &mut self.scan {
                match scan.next_document().await {
                    Ok(Some(hit)) => return Ok(Some(hit)),
                    Ok(None) => self.scan = None,
                    Err(error) => { self.finished = true; return Err(error); }
                }
            }
            let Some((_, index, entry)) = self.entries.next() else { return Ok(None); };
            self.finished = true;
            let scan = match entry {
                Entry::Search(search) => search.lazy(self.client, index, 500).await?,
                Entry::Semantic(search) => search.lazy(self.client, index, 500).await?,
                Entry::Raw(raw) => {
                    let mut body = raw.clone();
                    body.as_object_mut().ok_or(Error::InvalidInput("expected a search body object"))?.remove("size");
                    SearchHits::raw(self.client.start_scan(index, &body, "1m").await?)
                }
                Entry::Analytics(_) | Entry::Custom(..) => { self.finished = false; continue; }
            };
            self.scan = Some(scan);
            self.finished = false;
        }
    }
}
