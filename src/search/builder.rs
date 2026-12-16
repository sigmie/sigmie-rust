mod compile;

use super::{
    InnerHits, KeywordQuery, PaginationError, Parsed, Properties, SearchContext, SearchError, SearchResult,
    query::*,
    response::{FormattedSearch, SearchOutput, SearchPagination},
};
use crate::engine::{Client, Engine, Error, SearchResponse};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Clone, Debug)]
pub(super) struct PlainHighlightTags {
    pub(super) marker_pre: String,
    pub(super) marker_post: String,
    pub(super) out_pre: String,
    pub(super) out_post: String,
}

fn plain_highlight_markers() -> (String, String) {
    let mut bytes = [0u8; 16];
    let _ = SystemRandom::new().fill(&mut bytes);
    let mut token = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(&mut token, "{byte:02x}");
    }
    (
        format!("\u{e000}sigmie_hl_pre_{token}\u{e001}"),
        format!("\u{e000}sigmie_hl_post_{token}\u{e001}"),
    )
}

#[derive(Clone, Debug)]
enum Pagination {
    Offset(usize),
    After(Vec<Value>),
}

/// Builds hit and facet requests from the same immutable field definitions.
#[derive(Clone, Debug)]
pub struct Search<'a> {
    pub inner_hits: InnerHits,
    pub properties: &'a Properties,
    inputs: Vec<KeywordQuery>,
    pub fields: Option<Vec<String>>,
    pub retrieve: Option<Vec<String>>,
    pub except: Vec<String>,
    pub retrieve_embeddings: bool,
    pub weights: BTreeMap<String, f64>,
    pub typo_fields: Vec<String>,
    pub typo_limits: (usize, usize),
    pub no_results_on_empty: bool,
    pub no_keyword_search: bool,
    pub filters: String,
    pub filter_clauses: Vec<Value>,
    pub sort: String,
    pub facets: String,
    pub selection: String,
    /// Abort the search if a filter clause produces a diagnostic.
    pub strict_filters: bool,
    /// Abort the search if a sort clause produces a diagnostic.
    pub strict_sort: bool,
    /// Abort the search if a facet or a facet selection produces a diagnostic.
    pub strict_facets: bool,
    pagination: Pagination,
    pub size: usize,
    pub min_score: f64,
    pub text_multiplier: f64,
    pub aggregations: BTreeMap<String, Value>,
    pub highlight: Option<Value>,
    highlight_plain_tags: Option<PlainHighlightTags>,
    pub collapse: Option<Value>,
    collapse_top: usize,
    pub engine: Engine,
    pub autocompletion: bool,
    pub autocomplete_prefix: Option<String>,
    pub autocomplete_size: u32,
    pub autocomplete_fuzzy: (u32, u32),
}
impl<'a> Search<'a> {
    pub fn new(properties: &'a Properties) -> Self {
        Self {
            inner_hits: InnerHits::default(),
            properties,
            inputs: vec![],
            fields: None,
            retrieve: None,
            except: vec![],
            retrieve_embeddings: false,
            weights: BTreeMap::new(),
            typo_fields: vec![],
            typo_limits: (3, 6),
            no_results_on_empty: false,
            no_keyword_search: false,
            filters: String::new(),
            filter_clauses: vec![],
            sort: String::new(),
            facets: String::new(),
            selection: String::new(),
            strict_filters: false,
            strict_sort: false,
            strict_facets: false,
            pagination: Pagination::Offset(0),
            size: 20,
            min_score: 0.,
            text_multiplier: 1.,
            aggregations: BTreeMap::new(),
            highlight: None,
            highlight_plain_tags: None,
            collapse: None,
            collapse_top: 0,
            engine: Engine::Elasticsearch,
            autocompletion: true,
            autocomplete_prefix: None,
            autocomplete_size: 5,
            autocomplete_fuzzy: (3, 1),
        }
    }
    fn attach_inner_hits(&self, body: &mut Value) -> BTreeMap<String, (String, bool)> {
        let mut names = BTreeMap::new();
        for key in ["query", "post_filter"] {
            if let Some(query) = body.get_mut(key) {
                self.inner_hits.attach(query, &self.except, &mut names);
            }
        }
        names
    }
    /// Start at a zero-based offset and clear any cursor.
    pub fn offset(&mut self, from: usize) -> &mut Self {
        self.pagination = Pagination::Offset(from);
        self
    }

    /// Select a one-based page and clear any cursor.
    ///
    /// # Errors
    ///
    /// Returns [`PaginationError`] if the page is zero or its offset overflows.
    pub fn page(&mut self, page: usize, per_page: usize) -> Result<&mut Self, PaginationError> {
        let from = page
            .checked_sub(1)
            .and_then(|page| page.checked_mul(per_page))
            .ok_or(PaginationError { page, per_page })?;
        self.size = per_page;
        Ok(self.offset(from))
    }

    /// Continue after the previous hit's sort values. An empty cursor starts at the first page.
    pub fn after(&mut self, sort: Vec<Value>) -> &mut Self {
        self.pagination = if sort.is_empty() {
            Pagination::Offset(0)
        } else {
            Pagination::After(sort)
        };
        self
    }

    pub fn from(&self) -> usize {
        match self.pagination {
            Pagination::Offset(from) => from,
            Pagination::After(_) => 0,
        }
    }

    pub fn search_after(&self) -> Option<&[Value]> {
        match &self.pagination {
            Pagination::Offset(_) => None,
            Pagination::After(sort) => Some(sort),
        }
    }

    /// Collapse hits by field and include up to `top` additional hits per group.
    pub fn unique_by(&mut self, name: &str, top: usize) -> &mut Self {
        let field = self
            .properties
            .resolve(name)
            .and_then(|(f, _)| f.sort_name(name).or_else(|| f.exact_name(name)))
            .unwrap_or_else(|| name.into());
        self.collapse = Some(json!({"field":field}));
        self.collapse_top = top;
        self
    }
    /// Highlight matching text with the supplied tags. An empty field list clears highlighting.
    pub fn highlighting(&mut self, attributes: &[&str], pre: &str, post: &str) -> &mut Self {
        let mut fields = json!({});
        let markup = attributes.iter().any(|&name| {
            let qualified = self.properties.qualified(name);
            self.properties
                .resolve(qualified.as_ref())
                .is_some_and(|(f, _)| f.kind() == "h_t_m_l")
        });
        let plain_markers = markup.then(plain_highlight_markers);
        let mut has_plain_with_markup = false;
        for &name in attributes {
            let qualified = self.properties.qualified(name);
            let name = qualified.as_ref();
            let field = self.properties.resolve(name).map(|(f, _)| f);
            let is_html = field.is_some_and(|f| f.kind() == "h_t_m_l");
            let (field_pre, field_post) = if let Some((marker_pre, marker_post)) = plain_markers.as_ref()
                && !is_html
            {
                has_plain_with_markup = true;
                (marker_pre.as_str(), marker_post.as_str())
            } else {
                (pre, post)
            };
            let options = json!({"type":"plain","pre_tags":[field_pre],"post_tags":[field_post],"fragment_size":150,"number_of_fragments":3,"no_match_size":150});
            fields[name] = options.clone();
            let prefix = field.and_then(|f| {
                if f.kind() != "name" {
                    return None;
                }
                f.subfield(&f.name_prefix_subfield())
                    .map(|field| format!("{name}.{}", field.name))
            });
            if let Some(p) = &prefix {
                fields[p] = options;
            }
            if field
                .is_some_and(|f| f.ty() == "search_as_you_type" || f.mapping_options().get("index_prefixes").is_some())
            {
                let mut matched = vec![format!("{name}._index_prefix")];
                matched.extend(prefix);
                fields[name]["type"] = json!("unified");
                fields[name]["matched_fields"] = json!(matched);
                fields[name]["require_field_match"] = json!(true);
            }
        }
        let offset_key = if self.engine == Engine::OpenSearch {
            "max_analyzer_offset"
        } else {
            "max_analyzed_offset"
        };
        self.highlight_plain_tags = if has_plain_with_markup {
            plain_markers.map(|(marker_pre, marker_post)| PlainHighlightTags {
                marker_pre,
                marker_post,
                out_pre: pre.into(),
                out_post: post.into(),
            })
        } else {
            None
        };
        self.highlight=(!attributes.is_empty()).then(||json!({"require_field_match":false,"no_match_size":100,"encoder":if markup{"default"}else{"html"},offset_key:1000000,"fields":fields}));
        self
    }
    pub fn query(&mut self, text: &str) -> &mut Self {
        self.scoped_query(text, 1., None)
    }
    pub fn scoped_query(&mut self, text: &str, weight: f64, fields: Option<Vec<String>>) -> &mut Self {
        self.inputs.push(KeywordQuery {
            text: text.into(),
            weight,
            fields,
        });
        self
    }
    /// Build a hit request, rejecting any parser diagnostic.
    pub fn make_search(&self) -> Result<Value, SearchError> {
        self.build(false)?.into_strict_value()
    }
    /// Keep building a compiled search using the low-level query API.
    pub fn make_request(&self) -> Result<Request, SearchError> {
        let Value::Object(options) = self.make_search()? else {
            unreachable!()
        };
        let mut request = Request::new();
        request.options = options;
        Ok(request)
    }

    /// Build a facet-only request, rejecting any parser diagnostic.
    pub fn make_facet_search(&self) -> Result<Value, SearchError> {
        self.build(true)?.into_strict_value()
    }

    /// Build a request and retain recoverable parser diagnostics.
    ///
    /// Set `facet_only` to request aggregations with zero hits. The strict filter,
    /// sort, and facet options turn their diagnostics into errors.
    pub fn build(&self, facet_only: bool) -> Result<Parsed, SearchError> {
        Ok(self.compile(facet_only)?.request)
    }
    pub(crate) fn bound_to(&self, engine: Engine) -> Self {
        let mut bound = self.clone();
        bound.engine = engine;
        if let Some(options) = bound.highlight.as_mut().and_then(Value::as_object_mut) {
            let (old, new) = if bound.engine == Engine::OpenSearch {
                ("max_analyzed_offset", "max_analyzer_offset")
            } else {
                ("max_analyzer_offset", "max_analyzed_offset")
            };
            if let Some(limit) = options.remove(old) {
                options.entry(new).or_insert(limit);
            }
        }
        bound
    }
    /// Execute a search and return its PHP-compatible result.
    pub async fn execute(&self, client: &crate::engine::Client, index: &str) -> Result<Value, crate::engine::Error> {
        self.execute_with_raw(client, index)
            .await
            .map(|(_, formatted)| formatted)
    }

    /// Retain the engine response for custom aggregations alongside the formatted hits.
    pub async fn execute_with_raw(&self, client: &Client, index: &str) -> Result<(SearchResponse, Value), Error> {
        let output = self.run(client, index).await?;
        Ok((output.raw, output.formatted.into_php()))
    }

    /// Execute a search and retain the settings used for this response.
    pub async fn execute_result(&self, client: &Client, index: &str) -> Result<SearchResult, Error> {
        self.run(client, index).await?.typed()
    }

    /// Give a custom formatter the same result and context as the default formatter.
    pub async fn execute_with_context<T>(
        &self,
        client: &Client,
        index: &str,
        formatter: impl FnOnce(SearchResult) -> T,
    ) -> Result<T, Error> {
        self.execute_result(client, index).await.map(formatter)
    }

    pub(crate) async fn run(&self, client: &Client, index: &str) -> Result<SearchOutput, Error> {
        let bound = self.bound_to(client.engine());
        let plan = bound.compile(false)?;
        let raw = client.search(index, &plan.request.value).await?;
        let formatted = bound.format_compiled_response(raw.raw(), None, raw.status(), &plan)?;
        Ok(SearchOutput {
            raw,
            raw_facets: None,
            formatted,
            context: bound.context(&plan),
        })
    }

    pub(super) fn context(&self, plan: &Compiled) -> SearchContext {
        SearchContext {
            queries: self.inputs.clone(),
            semantic_queries: Vec::new(),
            fields: self.fields.clone(),
            filters: self.filters.clone(),
            sort: self.sort.clone(),
            facets: self.facets.clone(),
            facet_filter: plan.facet_filter.clone(),
            facet_fields: plan.facet_fields.clone(),
            size: self.size,
            from: self.from(),
            search_after: self.search_after().map(|sort| sort.to_vec()),
            autocomplete_prefix: self.autocomplete_prefix.clone(),
            inner_hits: self.inner_hits.clone(),
            except: self.except.clone(),
            collapse: self.collapse.clone(),
            highlight: self.highlight.clone(),
        }
    }

    /// Fetch and validate the engine response, then pass it to a custom formatter.
    pub async fn execute_with<T>(
        &self,
        client: &crate::engine::Client,
        index: &str,
        formatter: impl FnOnce(&crate::engine::SearchResponse) -> T,
    ) -> Result<T, crate::engine::Error> {
        let bound = self.bound_to(client.engine());
        let plan = bound.compile(false)?;
        let response = client.search(index, &plan.request.value).await?;
        Ok(formatter(&response))
    }

    /// Scan a stable index snapshot from its first hit, independently of display pagination.
    pub async fn lazy(
        &self,
        client: &crate::engine::Client,
        index: &str,
        chunk: usize,
    ) -> Result<SearchHits, crate::engine::Error> {
        let mut search = self.bound_to(client.engine());
        search.offset(0);
        let mut plan = search.compile(false)?;
        let mut body = std::mem::take(&mut plan.request.value);
        body["size"] = json!(chunk);
        if search.sort.is_empty() && search.collapse.is_none() {
            body.as_object_mut().unwrap().remove("sort");
        }
        let scan = client.start_scan(index, &body, "1m").await?;
        Ok(search.format_scan(scan, &plan))
    }

    pub(super) fn format_scan(&self, scan: crate::engine::Scan, plan: &Compiled) -> SearchHits {
        SearchHits {
            scan,
            inner_hits: self.inner_hits.clone(),
            inner_names: plan.inner_names.clone(),
            hide_vectors: self.hides_stored_vectors(),
        }
    }

    fn hides_stored_vectors(&self) -> bool {
        self.retrieve.is_none() && !self.retrieve_embeddings && self.properties.field_names(false).is_empty()
    }

    pub async fn each(
        &self,
        client: &crate::engine::Client,
        index: &str,
        chunk: usize,
        mut visit: impl FnMut(Value),
    ) -> Result<(), crate::engine::Error> {
        let mut hits = self.lazy(client, index, chunk).await?;
        while let Some(hit) = hits.next_hit().await? {
            visit(hit);
        }
        Ok(())
    }

    /// Format captured engine responses using the PHP search result representation.
    /// Use the hit response for facets when `facet_response` is absent.
    ///
    /// Returns an error if the request cannot compile or either response cannot be formatted.
    pub fn format_response(
        &self,
        hits: &Value,
        facet_response: Option<&Value>,
        status: u16,
    ) -> Result<Value, SearchError> {
        Ok(self
            .format_compiled_response(hits, facet_response, status, &self.compile(false)?)?
            .into_php())
    }
    pub(super) fn format_compiled_response(
        &self,
        hits: &Value,
        facet_response: Option<&Value>,
        status: u16,
        plan: &Compiled,
    ) -> Result<FormattedSearch, SearchError> {
        super::response::check(hits).map_err(SearchError::Response)?;
        if let Some(response) = facet_response {
            super::response::check(response).map_err(SearchError::FacetResponse)?;
        }
        let facet_response = facet_response.unwrap_or(hits);
        let mut out = super::response::summary(hits);
        let hide_vectors = self.hides_stored_vectors();
        for hit in out["hits"].as_array_mut().expect("search summary contains a hit list") {
            if hide_vectors {
                super::response::hide_vectors(hit);
            }
            if self.engine == Engine::OpenSearch
                && let Some(field) = plan.request.value["collapse"]["field"].as_str()
                && plan.request.value["sort"]
                    .as_array()
                    .is_some_and(|s| s.len() == 1 && s[0].get(field).is_some())
                && hit["sort"].as_array().is_some_and(|sort| !sort.is_empty())
                && hit["fields"].get(field).is_none()
            {
                hit["sort"][0] = Value::Null;
            }
            self.inner_hits.format(hit, &plan.inner_names);
            if let Some(options) = &self.highlight {
                super::response::format_highlights(hit, self.properties, options, self.highlight_plain_tags.as_ref());
            }
        }
        let count = out["total"].as_u64();
        let size = self.size as u64;
        let total_pages =
            if self.collapse.is_some() || out["total_relation"] == "gte" || hits["terminated_early"] == true {
                None
            } else {
                count.map(|n| if size == 0 { 1 } else { n.div_ceil(size) })
            };
        let pagination = SearchPagination {
            page: match self.pagination {
                Pagination::Offset(from) => Some(from.checked_div(self.size).unwrap_or(0).saturating_add(1)),
                Pagination::After(_) => None,
            },
            per_page: self.size,
            total_pages,
        };
        out["code"] = json!(status);
        out["semantic"] = json!(false);
        out["query_strings"] = self.inputs.iter().map(|q| json!(q.text)).collect();
        out["filter_string"] = json!(self.filters);
        out["facets_string"] = json!(self.facets);
        out["sort_string"] = json!(self.sort);
        out["page"] = json!(pagination.page);
        out["per_page"] = json!(pagination.per_page);
        out["total_pages"] = json!(pagination.total_pages);
        out["errors"] = json!(plan.request.errors);
        out["autocomplete"] = hits["suggest"]
            .get("autocompletion")
            .cloned()
            .unwrap_or_else(|| json!([]));
        out["facets"] = super::response::facets(
            self.properties,
            &plan.facet_fields,
            &facet_response["aggregations"],
            &plan.aliases,
        )
        .map_err(SearchError::FacetResponse)?;
        Ok(FormattedSearch {
            native: out,
            pagination,
        })
    }
}

/// A point-in-time scan retains the formatting options of the search that opened it.
pub struct SearchHits {
    scan: crate::engine::Scan,
    inner_hits: InnerHits,
    inner_names: BTreeMap<String, (String, bool)>,
    hide_vectors: bool,
}

impl SearchHits {
    pub(super) fn raw(scan: crate::engine::Scan) -> Self {
        Self {
            scan,
            inner_hits: InnerHits::default(),
            inner_names: BTreeMap::new(),
            hide_vectors: false,
        }
    }

    pub(super) async fn next_document(&mut self) -> Result<Option<crate::engine::Hit>, crate::engine::Error> {
        let Some(mut hit) = self.scan.next_hit().await? else {
            return Ok(None);
        };
        if self.hide_vectors {
            super::response::hide_vectors(&mut hit.raw);
            if let Some(fields) = hit.document.source.as_object_mut() {
                fields.remove("_embeddings");
            }
        }
        self.inner_hits.format(&mut hit.raw, &self.inner_names);
        hit.inner_hits = hit.raw["inner_hits"].clone();
        Ok(Some(hit))
    }

    pub async fn next_hit(&mut self) -> Result<Option<Value>, crate::engine::Error> {
        Ok(self.next_document().await?.map(|hit| hit.raw))
    }

    pub async fn close(&mut self) -> Result<(), crate::engine::Error> {
        self.scan.close().await
    }
}

pub(super) struct Compiled {
    pub(super) request: Parsed,
    pub(super) has_collapse_seek: bool,
    inner_names: BTreeMap<String, (String, bool)>,
    aliases: BTreeMap<String, String>,
    facet_fields: Vec<String>,
    facet_filter: String,
}
