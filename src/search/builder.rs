use super::{
    Field, InnerHits, Parsed, Properties, parse_facets, parse_filter, parse_sort, query::*,
};
use crate::engine::Engine;
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[derive(Clone, Debug)]
struct Input {
    text: String,
    weight: f64,
    fields: Option<Vec<String>>,
}
/// Builds hit and facet requests from the same immutable field definitions.
#[derive(Clone, Debug)]
pub struct Search<'a> {
    pub inner_hits: InnerHits,
    pub properties: &'a Properties,
    inputs: Vec<Input>,
    pub fields: Option<Vec<String>>,
    pub retrieve: Option<Vec<String>>,
    pub except: Vec<String>,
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
    pub from: usize,
    pub size: usize,
    pub min_score: f64,
    pub text_multiplier: f64,
    pub search_after: Option<Vec<Value>>,
    pub aggregations: BTreeMap<String, Value>,
    pub highlight: Option<Value>,
    pub collapse: Option<Value>,
    collapse_top: usize,
    pub engine: Engine,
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
            from: 0,
            size: 20,
            min_score: 0.,
            text_multiplier: 1.,
            search_after: None,
            aggregations: BTreeMap::new(),
            highlight: None,
            collapse: None,
            collapse_top: 0,
            engine: Engine::Elasticsearch,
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
    pub fn offset(&mut self, from: usize) -> &mut Self {
        self.from = from;
        self.search_after = None;
        self
    }
    pub fn after(&mut self, sort: Vec<Value>) -> &mut Self {
        self.from = 0;
        self.search_after = (!sort.is_empty()).then_some(sort);
        self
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
            let field = self.properties.resolve(name).map(|(f, _)| f);
            markup |= field.is_some_and(|f| f.kind() == "h_t_m_l");
            let options = json!({"type":"plain","pre_tags":[pre],"post_tags":[post],"fragment_size":150,"number_of_fragments":3,"no_match_size":150});
            fields[name] = options.clone();
            let prefix = field.and_then(|f| {
                (f.kind() == "name" && f.mapping["fields"][format!("{}_text", f.name)].is_object())
                    .then(|| format!("{name}.{}_text", f.name))
            });
            if let Some(p) = &prefix {
                fields[p] = options;
            }
            if field.is_some_and(|f| {
                f.ty() == "search_as_you_type" || f.mapping.get("index_prefixes").is_some()
            }) {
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
    pub fn scoped_query(
        &mut self,
        text: &str,
        weight: f64,
        fields: Option<Vec<String>>,
    ) -> &mut Self {
        self.inputs.push(Input {
            text: text.into(),
            weight,
            fields,
        });
        self
    }
    pub fn make_search(&self) -> Result<Value, String> {
        self.build(false)?.strict()
    }
    pub fn make_facet_search(&self) -> Result<Value, String> {
        self.build(true)?.strict()
    }
    pub fn build(&self, facet_only: bool) -> Result<Parsed, String> {
        Ok(self.compile(facet_only)?.request)
    }
    pub(super) fn bound_to(&self, engine: Engine) -> Self {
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
    pub async fn execute(
        &self,
        client: &crate::engine::Client,
        index: &str,
    ) -> Result<Value, crate::engine::Error> {
        let bound = self.bound_to(client.engine());
        let plan = bound
            .compile(false)
            .map_err(crate::engine::Error::Validation)?;
        let result = client.search(index, &plan.request.value).await?;
        bound
            .format_compiled_response(result.raw(), None, result.status(), &plan)
            .map_err(crate::engine::Error::Validation)
    }
    pub fn format_response(
        &self,
        hits: &Value,
        facet_response: Option<&Value>,
        status: u16,
    ) -> Result<Value, String> {
        self.format_compiled_response(hits, facet_response, status, &self.compile(false)?)
    }
    pub(super) fn format_compiled_response(
        &self,
        hits: &Value,
        facet_response: Option<&Value>,
        status: u16,
        plan: &Compiled,
    ) -> Result<Value, String> {
        super::response::check(hits)?;
        let facet_response = facet_response.unwrap_or(hits);
        super::response::check(facet_response)?;
        let mut found = hits["hits"]["hits"].as_array().cloned().unwrap_or_default();
        for hit in &mut found {
            if self.retrieve.is_none() && self.properties.0.is_empty() {
                super::response::hide_vectors(hit);
            }
            self.inner_hits.format(hit, &plan.inner_names);
            if let Some(options) = &self.highlight {
                super::response::format_highlights(hit, self.properties, options);
            }
        }
        let total = &hits["hits"]["total"];
        let count = total.as_u64().or_else(|| total["value"].as_u64());
        let size = self.size as u64;
        let pages = if self.collapse.is_some()
            || total["relation"] == "gte"
            || hits["terminated_early"] == true
        {
            None
        } else {
            count.map(|n| if size == 0 { 1 } else { n.div_ceil(size) })
        };
        let mut out = json!({"hits":found,"processing_time_ms":hits["took"].as_u64().unwrap_or(0),"total":count,"total_relation":total["relation"],"max_score":hits["hits"]["max_score"],"timed_out":hits["timed_out"].as_bool().unwrap_or(false),
            "code":status,"semantic":false,"query_strings":self.inputs.iter().map(|q|&q.text).collect::<Vec<_>>(),
            "filter_string":self.filters,"facets_string":self.facets,"sort_string":self.sort,"page":if self.search_after.is_some(){None}else{Some(self.from.checked_div(self.size).unwrap_or(0)+1)},
            "per_page":self.size,"total_pages":pages,"errors":plan.request.errors,"autocomplete":hits["suggest"].get("autocompletion").cloned().unwrap_or_else(||json!([])),
            "facets":super::response::facets(self.properties,&plan.facet_fields,&facet_response["aggregations"],&plan.aliases)?});
        for key in ["_shards", "terminated_early"] {
            if let Some(v) = hits.get(key) {
                out[key] = v.clone();
            }
        }
        Ok(out)
    }
    pub(super) fn field_queries(
        &self,
        name: &str,
        text: &str,
        weight: f64,
    ) -> Result<Vec<Value>, String> {
        let mut queries = vec![];
        let (f, scope) = self
            .properties
            .resolve(name)
            .ok_or_else(|| format!("Field {name} does not exist."))?;
        for mut clause in f
            .custom_queries(name, text)
            .unwrap_or_else(|| clauses(f, name, text))
        {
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
        let mut errors = filter.errors;
        let sort = parse_sort(self.properties, &self.sort);
        errors.extend(sort.errors);
        let facets = parse_facets(self.properties, &self.facets, &self.selection)?;
        errors.extend(facets.errors);
        errors.extend(facets.selection_errors);
        let names = self
            .properties
            .fields()
            .into_iter()
            .map(|(p, _)| p)
            .collect::<Vec<_>>();
        let mut queries = vec![];
        for input in self.inputs.iter().filter(|i| !i.text.trim().is_empty()) {
            if self.no_keyword_search {
                queries.push(should(vec![match_none()]));
                continue;
            }
            let mut field_queries = vec![match_none()];
            for name in input
                .fields
                .as_ref()
                .or(self.fields.as_ref())
                .unwrap_or(&names)
            {
                field_queries.extend(self.field_queries(name, &input.text, input.weight)?);
            }
            queries.push(should(vec![function_score(
                should(field_queries),
                "return _score * params.multiplier;",
                json!({"multiplier":number(self.text_multiplier)?}),
                "replace",
            )]));
        }
        if queries.is_empty()
            && (!self.inputs.is_empty() || self.no_results_on_empty || self.no_keyword_search)
        {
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
        if let Some((path, _)) = self
            .properties
            .fields()
            .into_iter()
            .find(|(_, f)| f.kind() == "boost")
        {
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
        let mut body = json!({"query":query,"from":if facet_only{0}else{self.from},"size":if facet_only{0}else{self.size},"min_score":number(self.min_score)?,"sort":sort.value,"aggs":aggs,"track_total_hits":true});
        let source = self.retrieve.as_ref().unwrap_or(&names);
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
        if let Some(v) = &self.search_after {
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
                    let bound = if after.as_i64()
                        == Some(if direction == "desc" {
                            i64::MIN
                        } else {
                            i64::MAX
                        }) {
                        json!({"match_none":{}})
                    } else {
                        json!({"range":{field:{if direction=="desc"{"lt"}else{"gt"}:after}}})
                    };
                    json!({"bool":{"should":[bound,{"bool":{"must_not":[exists]}}]}})
                };
                let mut filters = body
                    .get("post_filter")
                    .cloned()
                    .into_iter()
                    .collect::<Vec<_>>();
                filters.push(seek);
                body["post_filter"] = json!({"bool":{"filter":filters}});
            } else {
                body["search_after"] = json!(v);
            }
        }
        if let Some(prefix) = self
            .autocomplete_prefix
            .as_deref()
            .filter(|s| !s.is_empty())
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
        }
        if let Some(v) = &self.collapse {
            body["collapse"] = v.clone();
            if self.collapse_top > 0 {
                let mut inner =
                    json!({"name":"top","from":1,"size":self.collapse_top,"sort":body["sort"]});
                if let Some(h) = &self.highlight {
                    inner["highlight"] = h.clone();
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
            if self.engine == Engine::OpenSearch
                && let Some(field) = v["field"].as_str()
                && body["sort"]
                    .as_array()
                    .is_some_and(|s| s.len() == 1 && s[0].get(field).is_some())
            {
                body["fields"] = json!([field]);
            }
        }
        let inner_names = self.attach_inner_hits(&mut body);
        Ok(Compiled {
            request: Parsed {
                value: body,
                errors,
            },
            inner_names,
            aliases,
            facet_fields: facets.fields,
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
fn clauses(f: &Field, name: &str, input: &str) -> Vec<Value> {
    let analyzer = f.mapping["search_analyzer"]
        .as_str()
        .or(f.mapping["analyzer"].as_str())
        .or(Some("default"));
    let q = |ty| text(ty, name, input, analyzer);
    let prefix_for =
        |field: &str, s: &str| (s.encode_utf16().count() <= 1000).then(|| prefix(field, s));
    let term_for = |field: &str, s: &str| (s.len() <= 32766).then(|| term(field, s));
    match f.ty() {
        "search_as_you_type" => {
            let mut fields = vec![name.to_owned()];
            for i in 2..=f.mapping["max_shingle_size"].as_u64().unwrap_or(3).min(4) {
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
        "boolean" if input.trim().to_lowercase() == f.name.to_lowercase() => vec![term(name, true)],
        "keyword" => term_for(name, input)
            .into_iter()
            .chain(prefix_for(name, input))
            .collect(),
        "text" | "match_only_text" => match f.kind() {
            "image" => vec![],
            "category" => std::iter::once(q("match"))
                .chain(f.exact_name(name).and_then(|n| term_for(&n, input)))
                .chain([q("match_phrase_prefix"), q("match_bool_prefix")])
                .collect(),
            "name" => {
                let part = format!("{}_text", f.name);
                let mut result = vec![q("match")];
                if let Some(a) = f.mapping["fields"][&part]["analyzer"].as_str() {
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
                let lower = input.to_lowercase();
                prefix_for(name, &lower)
                    .into_iter()
                    .chain(term_for(name, &lower))
                    .collect()
            }
            "email" => std::iter::once(q("match"))
                .chain(prefix_for(name, &input.to_lowercase()))
                .chain(f.exact_name(name).and_then(|n| term_for(&n, input)))
                .collect(),
            _ => vec![q("match")],
        },
        _ => vec![],
    }
}

pub(super) struct Compiled {
    pub(super) request: Parsed,
    inner_names: BTreeMap<String, (String, bool)>,
    aliases: BTreeMap<String, String>,
    facet_fields: Vec<String>,
}
