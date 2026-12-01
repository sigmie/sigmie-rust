use std::collections::HashMap;
use serde_json::Value;
use crate::engine::{Client, Error, MultiSearchRequest};
use crate::semantic::{EmbeddingProvider, SemanticError, SemanticField, SemanticQuery, SemanticSearch, VectorPool};
use super::{Search, builder::Compiled};

/// A semantic request and its formatter, ready for individual or batched execution.
pub struct PreparedSemanticSearch<'a> {
    search: Search<'a>,
    plan: Compiled,
    enabled: bool,
    window: crate::semantic::VectorWindow,
    pub(super) facets: Option<Value>,
}

impl SemanticSearch {
    pub async fn prepare_search<'a>(
        &self, keywords: &Search<'a>, fields: &[SemanticField], inputs: &[SemanticQuery],
        providers: &HashMap<String, &dyn EmbeddingProvider>, pools: &mut HashMap<String, VectorPool>,
    ) -> Result<PreparedSemanticSearch<'a>, SemanticError> {
        let search = keywords.bound_to(self.engine);
        let mut plan = search.compile(false).map_err(SemanticError::Configuration)?;
        let (body, window) = self.extend_request(plan.request.value.take(), &search, fields, inputs, providers, pools, false).await?;
        plan.request.value = body;
        // A selected facet is a kNN pre-filter for hits. Its own counts need the other candidates.
        let facets = if window.has_knn && !search.selection.trim().is_empty() && !search.facets.trim().is_empty() {
            Some(self.make_request(&search, fields, inputs, providers, pools, true).await?)
        } else { None };
        Ok(PreparedSemanticSearch { search, plan, enabled: self.enabled, window, facets })
    }
}

impl PreparedSemanticSearch<'_> {
    pub fn body(&self) -> &Value { &self.plan.request.value }

    pub(super) fn check_engine(&self, engine: crate::engine::Engine) -> Result<(), Error> {
        if self.search.engine != engine {
            return Err(Error::InvalidInput("semantic request was prepared for another engine"));
        }
        Ok(())
    }

    pub async fn lazy(&self, client: &Client, index: &str, chunk: usize) -> Result<super::SearchHits, Error> {
        self.check_engine(client.engine())?;
        let mut body = self.body().clone();
        body["size"] = serde_json::json!(chunk);
        self.window.for_scan(&mut body, client.engine(), chunk);
        if self.search.sort.is_empty() && self.search.collapse.is_none() {
            body.as_object_mut().expect("compiled search is an object").remove("sort");
        }
        let scan = client.start_scan(index, &body, "1m").await?;
        Ok(self.search.format_scan(scan, &self.plan))
    }

    pub(super) fn format(&self, hits: &Value, facets: Option<&Value>, status: u16) -> Result<Value, String> {
        let mut response = self.search.format_compiled_response(hits, facets, status, &self.plan)?;
        response["semantic"] = Value::Bool(self.enabled);
        Ok(response)
    }

    pub async fn execute(&self, client: &Client, index: &str) -> Result<Value, Error> {
        self.check_engine(client.engine())?;
        if let Some(facets) = &self.facets {
            let responses = client.multi_search(&[
                MultiSearchRequest::new(index, self.body().clone()), MultiSearchRequest::new(index, facets.clone()),
            ]).await?;
            self.format(responses[0].raw(), Some(responses[1].raw()), responses[0].status())
        } else {
            let hits = client.search(index, self.body()).await?;
            self.format(hits.raw(), None, hits.status())
        }.map_err(Error::Validation)
    }
}
