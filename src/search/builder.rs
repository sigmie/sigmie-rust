use super::{
    Field, InnerHits, KeywordQuery, Parsed, Properties, SearchContext, SearchResult,
    filter::reject_errors,
    input::{fold_text, lowercase_term, trim_text},
    parse_facets, parse_filter, parse_sort,
    query::*,
    response::{FormattedSearch, SearchOutput, SearchPagination},
};
use crate::engine::{Client, Engine, Error, SearchResponse};
use serde_json::{Value, json};
use std::collections::BTreeMap;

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
    pub fn page(&mut self, page: usize, per_page: usize) -> Result<&mut Self, String> {
        let from = page
            .checked_sub(1)
            .and_then(|page| page.checked_mul(per_page))
            .ok_or_else(|| format!("Page {page} of {per_page} results is out of range."))?;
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
    pub fn highlighting(&mut self, attributes: &[&str], pre: &str, post: &str) -> &mut Self {
        let mut fields = json!({});
        let mut markup = false;
        for &name in attributes {
            let qualified = self.properties.qualified(name);
            let name = qualified.as_ref();
            let field = self.properties.resolve(name).map(|(f, _)| f);
            markup |= field.is_some_and(|f| f.kind() == "h_t_m_l");
            let options = json!({"type":"plain","pre_tags":[pre],"post_tags":[post],"fragment_size":150,"number_of_fragments":3,"no_match_size":150});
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
    pub fn make_search(&self) -> Result<Value, String> {
        self.build(false)?.strict()
    }
    /// Keep building a compiled search using the low-level query API.
    pub fn make_request(&self) -> Result<Request, String> {
        let Value::Object(options) = self.make_search()? else {
            unreachable!()
        };
        let mut request = Request::new();
        request.options = options;
        Ok(request)
    }

    pub fn make_facet_search(&self) -> Result<Value, String> {
        self.build(true)?.strict()
    }
    pub fn build(&self, facet_only: bool) -> Result<Parsed, String> {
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
        let plan = bound.compile(false).map_err(Error::Validation)?;
        let raw = client.search(index, &plan.request.value).await?;
        let formatted = bound
            .format_compiled_response(raw.raw(), None, raw.status(), &plan)
            .map_err(Error::Validation)?;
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
        let plan = bound.compile(false).map_err(crate::engine::Error::Validation)?;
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
        let mut plan = search.compile(false).map_err(crate::engine::Error::Validation)?;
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
    pub fn format_response(&self, hits: &Value, facet_response: Option<&Value>, status: u16) -> Result<Value, String> {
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
    ) -> Result<FormattedSearch, String> {
        super::response::check(hits)?;
        let facet_response = facet_response.unwrap_or(hits);
        super::response::check(facet_response)?;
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
                super::response::format_highlights(hit, self.properties, options);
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
        )?;
        Ok(FormattedSearch {
            native: out,
            pagination,
        })
    }
    pub(super) fn field_queries(&self, name: &str, text: &str, weight: f64) -> Result<Vec<Value>, String> {
        let mut queries = vec![];
        let qualified = self.properties.qualified(name);
        let name = qualified.as_ref();
        let (f, scope) = self
            .properties
            .resolve(name)
            .ok_or_else(|| format!("Field {name} does not exist."))?;
        for mut clause in f.custom_queries(name, text).unwrap_or_else(|| clauses(f, name, text)) {
            if self.typo_fields.iter().any(|field| field == name) {
                let (one, two) = self.typo_limits;
                let fuzziness = format!("AUTO:{one},{}", two.max(one));
                if let Some(q) = clause.get_mut("multi_match") {
                    q["fuzziness"] = json!(fuzziness);
                } else {
                    for ty in ["match", "match_bool_prefix"] {
                        if let Some(inner) = clause
                            .get_mut(ty)
                            .and_then(Value::as_object_mut)
                            .and_then(|m| m.values_mut().next())
                        {
                            inner["fuzziness"] = json!(fuzziness);
                            inner["fuzzy_transpositions"] = json!(true);
                            inner["prefix_length"] = json!(0);
                        }
                    }
                }
            }
            let boost = weight * self.weights.get(name).copied().unwrap_or(1.);
            if boost != 1. {
                clause = must(vec![clause]);
                clause["bool"]["boost"] = number(boost)?;
            }
            queries.push(if let Some(scope) = scope {
                nested(scope, clause)
            } else {
                clause
            });
        }
        Ok(queries)
    }
    pub(super) fn compile(&self, facet_only: bool) -> Result<Compiled, String> {
        let filter = parse_filter(self.properties, &self.filters)?;
        if self.strict_filters {
            reject_errors(&filter.errors)?;
        }
        let mut errors = filter.errors;
        let sort = parse_sort(self.properties, &self.sort);
        if self.strict_sort {
            reject_errors(&sort.errors)?;
        }
        errors.extend(sort.errors);
        let facets = parse_facets(self.properties, &self.facets, &self.selection)?;
        if self.strict_facets {
            reject_errors(&facets.selection_errors)?;
            reject_errors(&facets.errors)?;
        }
        errors.extend(facets.selection_errors);
        errors.extend(facets.errors);
        let names = self.properties.field_names(false);
        let mut queries = vec![];
        for input in self.inputs.iter().filter(|i| !trim_text(&i.text).is_empty()) {
            if self.no_keyword_search {
                queries.push(should(vec![match_none()]));
                continue;
            }
            let mut field_queries = vec![match_none()];
            for name in input.fields.as_ref().or(self.fields.as_ref()).unwrap_or(&names) {
                field_queries.extend(self.field_queries(name, &input.text, input.weight)?);
            }
            queries.push(should(vec![function_score(
                should(field_queries),
                "return _score * params.multiplier;",
                json!({"multiplier":number(self.text_multiplier)?}),
                "replace",
            )]));
        }
        if queries.is_empty() && (!self.inputs.is_empty() || self.no_results_on_empty || self.no_keyword_search) {
            queries.push(if self.no_results_on_empty || self.no_keyword_search {
                match_none()
            } else {
                match_all()
            });
        }
        let global_filter = if self.filter_clauses.is_empty() {
            filter.value
        } else {
            let mut clauses = Vec::with_capacity(self.filter_clauses.len() + 1);
            clauses.push(filter.value);
            clauses.extend_from_slice(&self.filter_clauses);
            boolean(vec![], vec![], vec![], clauses)
        };
        let mut query = must(vec![
            boolean(vec![], vec![], vec![], vec![global_filter]),
            should(queries),
        ]);
        if let Some((path, _)) = self.properties.boost_field() {
            query = function_score(
                query,
                "doc.containsKey(params.field) && doc[params.field].size() > 0 ? doc[params.field].value : 1",
                json!({"field":path}),
                "multiply",
            );
        }
        let mut aggs = if facets.aggregations.is_object() {
            facets.aggregations
        } else if self.facets.is_empty() {
            json!({"all":{"global":{}}})
        } else {
            json!({})
        };
        let mut aliases = BTreeMap::new();
        for (name, custom) in &self.aggregations {
            if let Some(existing) = aggs.get(name) {
                let mut alias = format!("_facet_{name}");
                while aggs.get(&alias).is_some() || self.aggregations.contains_key(&alias) {
                    alias.insert(0, '_');
                }
                aliases.insert(name.clone(), alias.clone());
                aggs[alias] = existing.clone();
            }
            aggs[name] = custom.clone();
        }
        let mut body = json!({"query":query,"from":if facet_only{0}else{self.from()},"size":if facet_only{0}else{self.size},"min_score":number(self.min_score)?,"sort":sort.value,"aggs":aggs,"track_total_hits":true});
        let mut source = self.retrieve.clone().unwrap_or(names);
        if self.retrieve_embeddings && !source.is_empty() && !source.iter().any(|name| name == "_embeddings") {
            source.push("_embeddings".into());
        }
        if self.retrieve.as_ref().is_some_and(Vec::is_empty) {
            body["_source"] = json!(false);
        } else if !self.except.is_empty() {
            body["_source"] = json!({"includes":source,"excludes":self.except});
        } else if !source.is_empty() {
            body["_source"] = json!(source);
        }
        if !facets.selection.is_empty() {
            body["post_filter"] = if facet_only {
                must(vec![])
            } else {
                parse_filter(self.properties, &facets.selection)?.strict()?
            };
        }
        let mut has_collapse_seek = false;
        if let Some(v) = self.search_after() {
            if self.engine == Engine::OpenSearch
                && v.len() == 1
                && let Some(field) = self.collapse.as_ref().and_then(|c| c["field"].as_str())
                && body["sort"]
                    .as_array()
                    .is_some_and(|s| s.len() == 1 && s[0].get(field).is_some())
            {
                let direction = body["sort"][0][field].as_str().unwrap_or("asc");
                let after = &v[0];
                let exists = json!({"exists":{"field":field}});
                let seek = if after.is_null() {
                    json!({"match_none":{}})
                } else {
                    let bound = if after.as_i64() == Some(if direction == "desc" { i64::MIN } else { i64::MAX }) {
                        json!({"match_none":{}})
                    } else {
                        json!({"range":{field:{if direction=="desc"{"lt"}else{"gt"}:after}}})
                    };
                    json!({"bool":{"should":[bound,{"bool":{"must_not":[exists]}}]}})
                };
                let mut filters = body.get("post_filter").cloned().into_iter().collect::<Vec<_>>();
                filters.push(seek);
                body["post_filter"] = json!({"bool":{"filter":filters}});
                has_collapse_seek = true;
            } else {
                body["search_after"] = json!(v);
            }
        }
        if let Some(prefix) = self
            .autocomplete_prefix
            .as_deref()
            .filter(|s| self.autocompletion && !s.is_empty())
            && let Some((field, _)) = self
                .properties
                .fields()
                .into_iter()
                .find(|(_, f)| f.ty() == "completion")
        {
            body["suggest"] = json!({"autocompletion":Suggester::Completion{analyzer:None,fuzzy:Some(self.autocomplete_fuzzy)}.build(&field,self.autocomplete_size,Some(prefix))});
        }
        if let Some(v) = &self.highlight {
            body["highlight"] = v.clone();
            if let Some(fields) = body["highlight"].get_mut("fields") {
                super::query::normalize_highlight_fields(fields);
            }
        }
        if let Some(v) = &self.collapse {
            body["collapse"] = v.clone();
            if self.collapse_top > 0 {
                let mut inner = json!({"name":"top","from":1,"size":self.collapse_top,"sort":body["sort"]});
                if let Some(h) = &self.highlight {
                    let mut highlight = h.clone();
                    if let Some(fields) = highlight.get_mut("fields") {
                        super::query::normalize_highlight_fields(fields);
                    }
                    inner["highlight"] = highlight;
                }
                if body["_source"] == false {
                    inner["_source"] = json!(false);
                } else if let Some(src) = body.get("_source") {
                    inner["_source"] = if src.is_array() {
                        json!({"includes":src})
                    } else {
                        src.clone()
                    };
                }
                body["collapse"]["inner_hits"] = inner;
                if self.min_score > 0. {
                    body["query"] = json!({"function_score":{"query":body["query"],"boost":1,"boost_mode":"multiply","min_score":number(self.min_score)?}});
                }
            }
        }
        let inner_names = self.attach_inner_hits(&mut body);
        Ok(Compiled {
            request: Parsed { value: body, errors },
            has_collapse_seek,
            inner_names,
            aliases,
            facet_fields: facets.fields,
            facet_filter: facets.selection,
        })
    }
}
fn number(f: f64) -> Result<Value, String> {
    if !f.is_finite() {
        return Err("Expected a finite search weight or score.".into());
    }
    Ok(if f.fract() == 0. && f.abs() < 2f64.powi(53) {
        json!(f as i64)
    } else {
        json!(f)
    })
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

fn clauses(f: &Field, name: &str, input: &str) -> Vec<Value> {
    let analyzer = f.configured_search_analyzer().or(Some("default"));
    let q = |ty| text(ty, name, input, analyzer);
    let prefix_for = |field: &str, s: &str| (s.encode_utf16().count() <= 1000).then(|| prefix(field, s));
    let term_for = |field: &str, s: &str| (s.len() <= 32766).then(|| term(field, s));
    match f.ty() {
        "search_as_you_type" => {
            let mut fields = vec![name.to_owned()];
            for i in 2..=f.mapping_options()["max_shingle_size"].as_u64().unwrap_or(3).min(4) {
                fields.push(format!("{name}._{i}gram"));
            }
            vec![
                multi_match(
                    &fields.iter().map(String::as_str).collect::<Vec<_>>(),
                    input,
                    Some("bool_prefix"),
                    None,
                    None,
                ),
                text("match", name, input, None),
            ]
        }
        "boolean" => {
            if fold_text(input) == fold_text(&f.name) {
                vec![term(name, true)]
            } else {
                vec![]
            }
        }
        "keyword" => term_for(name, input)
            .into_iter()
            .chain(prefix_for(name, input))
            .collect(),
        "text" | "match_only_text" => match f.kind() {
            "image" | "combo" => vec![],
            "category" => std::iter::once(q("match"))
                .chain(f.exact_name(name).and_then(|n| term_for(&n, input)))
                .chain([q("match_phrase_prefix"), q("match_bool_prefix")])
                .collect(),
            "name" => {
                let part = f.name_prefix_subfield();
                let mut result = vec![q("match")];
                if let Some(prefix) = f.subfield(&part) {
                    let a = prefix.mapping_options()["analyzer"].as_str().unwrap_or("default");
                    for ty in ["match_phrase_prefix", "match_bool_prefix", "match"] {
                        result.push(text(ty, &format!("{name}.{part}"), input, Some(a)));
                    }
                }
                result
            }
            "tags" | "searchable_number" => {
                vec![q("match"), q("match_phrase_prefix"), q("match_bool_prefix")]
            }
            "title" => vec![q("match_phrase_prefix"), q("match_bool_prefix"), q("match")],
            "address" => vec![q("match_bool_prefix"), q("match")],
            "path" => {
                let lower = lowercase_term(input);
                prefix_for(name, &lower)
                    .into_iter()
                    .chain(term_for(name, &lower))
                    .collect()
            }
            "email" => std::iter::once(q("match"))
                .chain(prefix_for(name, &lowercase_term(input)))
                .chain(f.exact_name(name).and_then(|n| term_for(&n, input)))
                .collect(),
            _ => vec![q("match")],
        },
        _ => vec![],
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
