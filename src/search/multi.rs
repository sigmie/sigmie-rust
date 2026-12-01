//! Batch keyword searches and raw engine queries in a single NDJSON request.
use super::Search;
use crate::analytics::Dashboard;
use crate::engine::{Client, Error, Hit, MultiSearchRequest, Scan};
use serde_json::{Value, json};

enum Entry<'a> {
    Search(Box<Search<'a>>),
    Raw(Value),
    Analytics(Box<Dashboard<'a>>),
}
#[derive(Default)]
pub struct MultiSearch<'a> {
    entries: Vec<(String, String, Entry<'a>)>,
}

pub struct MultiSearchResults {
    pub results: Vec<(String, Value)>,
}
fn result_hits(result: &Value) -> &[Value] {
    result["hits"]
        .as_array()
        .or_else(|| result["hits"]["hits"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default()
}
impl MultiSearchResults {
    pub fn hits(&self) -> Vec<&Value> {
        self.results
            .iter()
            .flat_map(|(_, r)| result_hits(r))
            .collect()
    }
    pub fn grouped_hits(&self) -> Value {
        let mut groups = json!({});
        for (name, result) in &self.results {
            groups
                .as_object_mut()
                .unwrap()
                .entry(name)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .extend(result_hits(result).iter().cloned());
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
    pub fn raw(&mut self, index: &str, name: &str, query: Value) -> &mut Self {
        self.entries
            .push((name.into(), index.into(), Entry::Raw(query)));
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
        if responses.len() != self.entries.len() {
            return Err("Multi-search response count differs from request.".into());
        }
        let mut results = Vec::with_capacity(responses.len());
        for ((name, _, entry), response) in self.entries.iter().zip(responses) {
            if !response.is_object() { return Err("Expected a search response object.".into()); }
            super::response::check(response)?;
            let value = match entry {
                Entry::Search(search) => {
                    let status = response["status"].as_u64().unwrap_or(200);
                    search.bound_to(engine).format_response(response, None,
                        u16::try_from(status).map_err(|_| "Invalid HTTP status.")?)?
                }
                Entry::Raw(_) => super::response::summary(response),
                Entry::Analytics(dashboard) => dashboard.format_response(response)?,
            };
            results.push((name.clone(), value));
        }
        Ok(MultiSearchResults { results })
    }

    pub async fn execute(&self, client: &Client) -> Result<MultiSearchResults, Error> {
        let mut requests = vec![];
        let mut plans = vec![];
        for (name, index, entry) in &self.entries {
            let (body, plan) = match entry {
                Entry::Search(search) => {
                    let search = search.bound_to(client.engine());
                    let plan = search.compile(false).map_err(Error::Validation)?;
                    (plan.request.value.clone(), Some((search, plan)))
                }
                Entry::Raw(raw) => (raw.clone(), None),
                Entry::Analytics(dashboard) => (dashboard.request().map_err(Error::Validation)?, None),
            };
            plans.push((name, entry, plan));
            requests.push(MultiSearchRequest::new(index, body));
        }
        let responses = client.multi_search(&requests).await?;
        let mut results = Vec::with_capacity(responses.len());
        for ((name, entry, plan), response) in plans.into_iter().zip(responses) {
            let raw = response.raw();
            let formatted = if let Some((search, plan)) = plan {
                search
                    .format_compiled_response(raw, None, response.status(), &plan)
                    .map_err(Error::Validation)?
            } else if let Entry::Analytics(dashboard) = entry {
                dashboard.format_response(raw).map_err(Error::Validation)?
            } else {
                raw.clone()
            };
            results.push((name.clone(), formatted));
        }
        Ok(MultiSearchResults { results })
    }
}

/// A paged multi-search cursor. Await `close` to confirm snapshot release when stopping early.
pub struct MultiSearchHits<'b, 'a> {
    entries: std::slice::Iter<'b, (String, String, Entry<'a>)>,
    client: &'b Client,
    scan: Option<Scan>,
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
                match scan.next_hit().await {
                    Ok(Some(hit)) => return Ok(Some(hit)),
                    Ok(None) => self.scan = None,
                    Err(error) => { self.finished = true; return Err(error); }
                }
            }
            let Some((_, index, entry)) = self.entries.next() else { return Ok(None); };
            self.finished = true;
            let mut body = match entry {
                Entry::Search(search) => search.bound_to(self.client.engine()).compile(false)
                    .map_err(Error::Validation)?.request.value,
                Entry::Raw(raw) => raw.clone(),
                Entry::Analytics(_) => { self.finished = false; continue; },
            };
            let options = body.as_object_mut().ok_or(Error::InvalidInput("expected a search body object"))?;
            options.remove("size");
            self.scan = Some(self.client.start_scan(index, &body, "1m").await?);
            self.finished = false;
        }
    }
}
