use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{Compiled, Search};
use crate::engine::Engine;
use crate::search::{
    Field, Parsed, SearchError,
    filter::reject_errors,
    input::{fold_text, lowercase_term, trim_text},
    parse_facets, parse_filter, parse_sort,
    query::*,
};

impl Search<'_> {
    pub(in crate::search) fn field_queries(&self, name: &str, text: &str, weight: f64) -> Result<Vec<Value>, String> {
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
    pub(in crate::search) fn compile(&self, facet_only: bool) -> Result<Compiled, SearchError> {
        let filter = parse_filter(self.properties, &self.filters).map_err(SearchError::Filter)?;
        if self.strict_filters {
            reject_errors(&filter.errors)?;
        }
        let mut errors = filter.errors;
        let sort = parse_sort(self.properties, &self.sort);
        if self.strict_sort {
            reject_errors(&sort.errors)?;
        }
        errors.extend(sort.errors);
        let facets = parse_facets(self.properties, &self.facets, &self.selection).map_err(SearchError::Facet)?;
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
                field_queries.extend(
                    self.field_queries(name, &input.text, input.weight)
                        .map_err(SearchError::Query)?,
                );
            }
            queries.push(should(vec![function_score(
                should(field_queries),
                "return _score * params.multiplier;",
                json!({"multiplier":number(self.text_multiplier).map_err(SearchError::Query)?}),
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
        let min_score = number(self.min_score).map_err(SearchError::Query)?;
        let mut body = json!({"query":query,"from":if facet_only{0}else{self.from()},"size":if facet_only{0}else{self.size},"min_score":min_score,"sort":sort.value,"aggs":aggs,"track_total_hits":true});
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
                parse_filter(self.properties, &facets.selection)
                    .map_err(SearchError::Facet)?
                    .into_strict_value()?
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
                normalize_highlight_fields(fields);
            }
        }
        if let Some(v) = &self.collapse {
            body["collapse"] = v.clone();
            if self.collapse_top > 0 {
                let mut inner = json!({"name":"top","from":1,"size":self.collapse_top,"sort":body["sort"]});
                if let Some(h) = &self.highlight {
                    let mut highlight = h.clone();
                    if let Some(fields) = highlight.get_mut("fields") {
                        normalize_highlight_fields(fields);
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
                    body["query"] = json!({"function_score":{"query":body["query"],"boost":1,"boost_mode":"multiply","min_score":min_score}});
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
