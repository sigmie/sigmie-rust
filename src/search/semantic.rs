use super::{
    Parsed, Search, SearchError,
    builder::Compiled,
    response::{FormattedSearch, SearchContext, SearchOutput},
};
use crate::engine::{Client, Error, MultiSearchRequest};
use crate::semantic::{EmbeddingProvider, SemanticError, SemanticField, SemanticQuery, SemanticSearch, VectorPool};
use serde_json::Value;
use std::collections::HashMap;

/// A semantic request and its formatter, ready for individual or batched execution.
pub struct PreparedSemanticSearch<'a> {
    search: Search<'a>,
    inputs: Vec<SemanticQuery>,
    plan: Compiled,
    scan_plan: Option<Compiled>,
    enabled: bool,
    window: crate::semantic::VectorWindow,
    pub(super) facets: Option<Value>,
}

impl SemanticSearch {
    pub async fn prepare_search<'a>(
        &self,
        keywords: &Search<'a>,
        fields: &[SemanticField],
        inputs: &[SemanticQuery],
        providers: &HashMap<String, &dyn EmbeddingProvider>,
        pools: &mut HashMap<String, VectorPool>,
    ) -> Result<PreparedSemanticSearch<'a>, SemanticError> {
        let search = keywords.bound_to(self.engine);
        let (plan, window) = self
            .prepare_plan(&search, fields, inputs, providers, pools, false)
            .await?;
        // OpenSearch puts the collapse seek in the post-filter before building the kNN filters.
        let scan_plan = if plan.has_collapse_seek {
            let mut first_page = search.clone();
            first_page.offset(0);
            let (plan, _) = self
                .prepare_plan(&first_page, fields, inputs, providers, pools, false)
                .await?;
            Some(plan)
        } else {
            None
        };
        // A selected facet is a kNN pre-filter for hits. Its own counts need the other candidates.
        let facets = if window.has_knn && !search.selection.trim().is_empty() && !search.facets.trim().is_empty() {
            let (plan, _) = self
                .prepare_plan(&search, fields, inputs, providers, pools, true)
                .await?;
            Some(plan.request.value)
        } else {
            None
        };
        Ok(PreparedSemanticSearch {
            search,
            inputs: inputs.to_vec(),
            plan,
            scan_plan,
            enabled: self.enabled,
            window,
            facets,
        })
    }

    async fn prepare_plan(
        &self,
        search: &Search<'_>,
        fields: &[SemanticField],
        inputs: &[SemanticQuery],
        providers: &HashMap<String, &dyn EmbeddingProvider>,
        pools: &mut HashMap<String, VectorPool>,
        facet_only: bool,
    ) -> Result<(Compiled, crate::semantic::VectorWindow), SemanticError> {
        let mut plan = search
            .compile(facet_only)
            .map_err(|error| SemanticError::Configuration(error.to_string()))?;
        let (body, window) = self
            .extend_request(
                plan.request.value.take(),
                search,
                fields,
                inputs,
                providers,
                pools,
                facet_only,
            )
            .await?;
        plan.request.value = body;
        Ok((plan, window))
    }
}

impl PreparedSemanticSearch<'_> {
    pub fn body(&self) -> &Value {
        &self.plan.request.value
    }

    pub(crate) fn into_request(self) -> Parsed {
        self.plan.request
    }

    pub(super) fn check_engine(&self, engine: crate::engine::Engine) -> Result<(), Error> {
        if self.search.engine != engine {
            return Err(Error::InvalidInput("semantic request was prepared for another engine"));
        }
        Ok(())
    }

    pub async fn lazy(&self, client: &Client, index: &str, chunk: usize) -> Result<super::SearchHits, Error> {
        self.check_engine(client.engine())?;
        let plan = self.scan_plan.as_ref().unwrap_or(&self.plan);
        let mut body = plan.request.value.clone();
        body["size"] = serde_json::json!(chunk);
        self.window.for_scan(&mut body, client.engine(), chunk);
        if self.search.sort.is_empty() && self.search.collapse.is_none() {
            body.as_object_mut()
                .expect("compiled search is an object")
                .remove("sort");
        }
        let scan = client.start_scan(index, &body, "1m").await?;
        Ok(self.search.format_scan(scan, plan))
    }

    pub(super) fn format(
        &self,
        hits: &Value,
        facets: Option<&Value>,
        status: u16,
    ) -> Result<FormattedSearch, SearchError> {
        let mut response = self.search.format_compiled_response(hits, facets, status, &self.plan)?;
        response.native["semantic"] = Value::Bool(self.enabled);
        Ok(response)
    }

    pub(super) fn context(&self) -> SearchContext {
        let mut context = self.search.context(&self.plan);
        context.semantic_queries.clone_from(&self.inputs);
        context
    }

    pub async fn execute(&self, client: &Client, index: &str) -> Result<Value, Error> {
        Ok(self.run(client, index).await?.formatted.into_php())
    }

    pub(crate) async fn run(&self, client: &Client, index: &str) -> Result<SearchOutput, Error> {
        self.check_engine(client.engine())?;
        let (raw, raw_facets) = if let Some(facets) = &self.facets {
            let mut responses = client
                .multi_search(&[
                    MultiSearchRequest::new(index, self.body().clone()),
                    MultiSearchRequest::new(index, facets.clone()),
                ])
                .await?;
            let facets = responses.pop().expect("facet response");
            let hits = responses.pop().expect("hit response");
            (hits, Some(facets))
        } else {
            (client.search(index, self.body()).await?, None)
        };
        let formatted = self.format(
            raw.raw(),
            raw_facets.as_ref().map(|response| response.raw()),
            raw.status(),
        )?;
        Ok(SearchOutput {
            raw,
            raw_facets,
            formatted,
            context: self.context(),
        })
    }
}
