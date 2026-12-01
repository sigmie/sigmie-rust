//! Batch keyword searches and raw engine queries in a single NDJSON request.
use super::Search;
use crate::engine::{Client, Error, MultiSearchRequest};
use serde_json::{Value, json};

enum Entry<'a> {
    Search(Box<Search<'a>>),
    Raw(Value),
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
            };
            plans.push((name, plan));
            requests.push(MultiSearchRequest::new(index, body));
        }
        let responses = client.multi_search(&requests).await?;
        let mut results = Vec::with_capacity(responses.len());
        for ((name, plan), response) in plans.into_iter().zip(responses) {
            let raw = response.raw();
            let formatted = if let Some((search, plan)) = plan {
                search
                    .format_compiled_response(raw, None, response.status(), &plan)
                    .map_err(Error::Validation)?
            } else {
                raw.clone()
            };
            results.push((name.clone(), formatted));
        }
        Ok(MultiSearchResults { results })
    }
}
