//! Stored keyword and hybrid search templates and their runtime parameters.
use super::{
    Search,
    input::{fold_text, lowercase_term, trim_text},
    query,
};
use crate::engine::{Client, Engine, Error, SearchResponse};
use crate::semantic::{SemanticField, SemanticSearch};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone)]
pub struct SearchTemplate<'a> {
    pub search: Search<'a>,
    pub filterable: bool,
    pub sortable: bool,
    /// Use the same vector definitions as the index mapping. Search.fields limits their scope.
    pub semantic_fields: Vec<SemanticField>,
    /// A semantic score must exceed this value. Search.min_score applies to the combined score.
    pub semantic_threshold: f64,
}

impl<'a> SearchTemplate<'a> {
    pub fn new(search: Search<'a>) -> Self {
        Self {
            search,
            filterable: true,
            sortable: true,
            semantic_fields: Vec::new(),
            semantic_threshold: 0.01,
        }
    }

    pub async fn save<'b>(&self, client: &'b Client, id: &'b str) -> Result<StoredTemplate<'b>, Error> {
        let template = Self {
            search: self.search.bound_to(client.engine()),
            ..self.clone()
        };
        client
            .put_search_script(id, &template.stored_script().map_err(Error::Validation)?)
            .await?;
        Ok(client.stored_template(id))
    }

    /// The stored script body accepted by PUT /_scripts/{id}.
    pub fn stored_script(&self) -> Result<Value, String> {
        Ok(json!({"script":{"lang":"mustache","source":self.source()?}}))
    }

    /// Render a caller-authored template body containing Sigmie parameter markers.
    pub fn source_from_raw(body: &Value) -> Result<String, String> {
        if !body.is_object() {
            return Err("Expected a template body object.".into());
        }
        Ok(render(body, "", &|path, value| {
            if matches!(path.split('/').nth(1), Some("highlight" | "_source")) {
                return Some(literal(value));
            }
            let (name, marker) = value.as_str()?.strip_prefix('@')?.split_once('(')?;
            let default = marker.strip_suffix(&format!(")@end{name}"))?;
            let default = default.replace("{{", r"\u007b\u007b");
            match name {
                "query_string" => Some(conditional(name, &default, &literal(&query::match_all()))),
                "fixed_filter" => Some(default),
                "size" | "from" | "filters" | "sort" | "facets" | "minscore" => Some(parameter(name, &default)),
                _ => None,
            }
        }))
    }

    /// Prepare parameters for both rendering and execution. Supply text or a numeric vector
    /// under `_embeddings_<field path>`, escaping percent signs as `%25` and dots as `%2E`.
    pub fn params(mut parameters: Value) -> Result<Value, String> {
        let params = parameters
            .as_object_mut()
            .ok_or("Expected a template parameter object.")?;
        let mut dimensions = json!({});
        let mut lowercase = json!({});
        for (name, value) in params.iter_mut() {
            if name != "query_string" && !name.starts_with("_embeddings_") {
                continue;
            }
            if let Value::String(text) = value {
                if trim_text(text).is_empty() {
                    text.clear();
                }
                lowercase[name] = json!(lowercase_term(text));
            } else if name.starts_with("_embeddings_")
                && let Some(values) = value.as_array()
            {
                dimensions[name] = json!({values.len().to_string(): true});
            }
        }
        if !params.get("query_string").is_some_and(Value::is_string) {
            params.insert("query_string".into(), json!(""));
        }
        let boolean = fold_text(params["query_string"].as_str().unwrap_or_default());
        params.insert("_sigmie_boolean_field".into(), json!({hex(&boolean):true}));
        params.insert("_sigmie_embedding_dimensions".into(), dimensions);
        params.insert("_sigmie_lowercase".into(), lowercase);
        if let Some(sort) = params.get("sort").and_then(Value::as_str).map(str::to_owned) {
            params.insert("sort".into(), json!([sort]));
        }
        if let Some(Value::Array(entries)) = params.get_mut("facets") {
            let facets = std::mem::take(entries)
                .into_iter()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value))
                .collect();
            params.insert("facets".into(), Value::Object(facets));
        }
        let mut flags = json!({});
        for name in ["sort", "facets", "filters", "size", "from", "minscore"] {
            flags[name] = json!(params.contains_key(name));
        }
        params.insert("_sigmie_supplied".into(), flags);
        Ok(parameters)
    }

    pub fn source(&self) -> Result<String, String> {
        let mut defaults = self.search.clone();
        if defaults.autocompletion {
            defaults.autocomplete_prefix = Some(INPUT.into());
        }
        let fixed_filters = std::mem::take(&mut defaults.filter_clauses);
        let mut body = defaults.make_search().map_err(|error| error.to_string())?;
        let fields = self
            .search
            .properties
            .fields()
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        let fields = self.search.fields.as_ref().unwrap_or(&fields);
        let mut keyword = Vec::new();
        if !self.search.no_keyword_search {
            for name in fields {
                let (field, _) = self
                    .search
                    .properties
                    .resolve(name)
                    .ok_or_else(|| format!("Field {name} does not exist."))?;
                if field.ty() == "boolean" && !field.has_custom_queries() {
                    let flag = format!("_sigmie_boolean_field.{}", hex(&fold_text(&field.name)));
                    for q in self.search.field_queries(name, &field.name, 1.0)? {
                        keyword.push(conditional(&flag, &literal(&q), &literal(&query::match_none())));
                    }
                } else {
                    keyword.extend(self.text_queries(name, "query_string")?);
                }
            }
        }
        let mut paths = BTreeMap::new();
        let base = if body["query"].get("function_score").is_some() {
            "/query/function_score/query"
        } else {
            "/query"
        };
        let filter_path = format!("{base}/bool/must/0/bool/filter");
        let filters = body.pointer(&filter_path).ok_or("Missing template filter.")?;
        if self.filterable {
            paths.insert(filter_path, parameter("filters", &literal(filters)));
        }
        let must_path = format!("{base}/bool/must");
        let must = body
            .pointer_mut(&must_path)
            .and_then(Value::as_array_mut)
            .ok_or("Missing template query.")?;
        must[1] = json!({"bool":{"boost":1,"should":[]}});
        for filter in &fixed_filters {
            must.push(query::boolean(vec![], vec![], vec![], vec![filter.clone()]));
        }
        let match_none = literal(&query::match_none());
        let allow_empty = !self.search.no_keyword_search && !self.search.no_results_on_empty;
        let keyword = if keyword.is_empty() {
            match_none.clone()
        } else {
            keyword.join(",")
        };
        let semantic_fields: Vec<_> = self
            .semantic_fields
            .iter()
            .filter(|f| !f.vectors.is_empty() && fields.contains(&f.path))
            .collect();
        let should = if semantic_fields.is_empty() {
            let empty = if allow_empty {
                literal(&query::match_all())
            } else {
                match_none.clone()
            };
            conditional("query_string", &format!("[{keyword}]"), &empty)
        } else {
            let filters = must
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != 1)
                .map(|(index, clause)| render(clause, &format!("{must_path}/{index}"), &|p, _| paths.get(p).cloned()))
                .collect::<Vec<_>>()
                .join(",");
            let candidate = format!(r#"{{"bool":{{"must":[{filters}]}}}}"#);
            let semantic = self.semantic_clause(&semantic_fields, &candidate)?;
            let mut fallback = String::new();
            if allow_empty {
                fallback = format!("{},", literal(&query::match_all()));
                for field in &semantic_fields {
                    let tag = embedding_tag(&field.path);
                    fallback = format!("{{{{^{tag}}}}}{fallback}{{{{/{tag}}}}}");
                }
            }
            let tail = conditional("query_string", &keyword, &format!("{fallback}{match_none}"));
            format!("[{semantic},{tail}]")
        };
        paths.insert(format!("{must_path}/1/bool/should"), should);
        if !semantic_fields.is_empty()
            && self.search.engine == Engine::Elasticsearch
            && let Some(fields) = body.pointer_mut("/highlight/fields").and_then(Value::as_object_mut)
        {
            // Elasticsearch's plain highlighter cannot always rewrite a kNN query.
            for options in fields.values_mut().filter(|options| options["type"] == "plain") {
                options["type"] = json!("unified");
            }
        }
        // A template with no facet configuration renders an empty aggregation object.
        if self.search.facets.is_empty() && self.search.aggregations.is_empty() {
            body["aggs"] = json!({});
        }
        for (key, param) in [
            ("size", "size"),
            ("from", "from"),
            ("min_score", "minscore"),
            ("aggs", "facets"),
            ("sort", "sort"),
        ] {
            if key != "sort" || self.sortable {
                paths.insert(format!("/{key}"), parameter(param, &literal(&body[key])));
            }
        }
        if body.pointer("/suggest/autocompletion/prefix").is_some() {
            paths.insert("/suggest/autocompletion/prefix".into(), r#""{{query_string}}""#.into());
        }
        Ok(render(&body, "", &|p, _| paths.get(p).cloned()))
    }

    fn text_queries(&self, name: &str, tag: &str) -> Result<Vec<String>, String> {
        let clauses = self.search.field_queries(name, INPUT, 1.0)?;
        let custom = self
            .search
            .properties
            .resolve(name)
            .is_some_and(|(field, _)| field.has_custom_queries());
        let raw = format!("{{{{{tag}}}}}");
        let lower = conditional(&format!("_sigmie_lowercase.{tag}"), "{{.}}", &raw);
        let lowercase_input = INPUT.to_ascii_lowercase();
        Ok(clauses
            .iter()
            .map(|clause| {
                render(clause, "", &|path, node| {
                    let text = node.as_str()?;
                    // Built-in queries have named operands. A custom query may embed its input anywhere.
                    if !custom && !matches!(path.rsplit('/').next(), Some("value" | "query")) {
                        return None;
                    }
                    if !text.contains(INPUT) && !text.contains(&lowercase_input) {
                        return None;
                    }
                    Some(
                        literal(node)
                            .split(INPUT)
                            .map(|part| part.replace(&lowercase_input, &lower))
                            .collect::<Vec<_>>()
                            .join(&raw),
                    )
                })
            })
            .collect())
    }

    fn semantic_clause(&self, fields: &[&SemanticField], candidate_filter: &str) -> Result<String, String> {
        if !self.semantic_threshold.is_finite() {
            return Err("Semantic threshold must be finite.".into());
        }
        let search = SemanticSearch {
            engine: self.search.engine,
            ..Default::default()
        };
        let vector_slot = json!(["$template_vector"]);
        let filter_slot = json!(["$template_filter"]);
        let mut alternatives = Vec::new();
        for field in fields {
            let tag = embedding_tag(&field.path);
            let boost = field.weight * self.search.weights.get(&field.path).copied().unwrap_or(1.0);
            if !boost.is_finite() {
                return Err("Semantic weight must be finite.".into());
            }
            let mut clauses = String::new();
            for (vector, name) in field.named_vectors() {
                let path = format!("_embeddings.{}.{name}", field.path);
                let clause = search
                    .vector_clause(field, vector, &path, vector_slot.clone(), &filter_slot, boost)
                    .map_err(|error| error.to_string())?;
                let source = render(&clause, "", &|_, node| {
                    if node == &vector_slot {
                        Some(to_json(&tag))
                    } else if node == &filter_slot {
                        Some(candidate_filter.to_owned())
                    } else {
                        None
                    }
                });
                let flag = format!("_sigmie_embedding_dimensions.{tag}.{}", vector.dimensions);
                clauses.push_str(&format!("{{{{#{flag}}}}}{source},{{{{/{flag}}}}}"));
            }
            let text = self.text_queries(&field.path, &tag)?.join(",");
            if !text.is_empty() {
                clauses.push_str(&format!(
                    "{{{{^{tag}.size}}}}{{{{#{tag}}}}}{text},{{{{/{tag}}}}}{{{{/{tag}.size}}}}"
                ));
            }
            clauses.push_str(&literal(&query::match_none()));
            alternatives.push(format!(r#"{{"bool":{{"should":[{clauses}]}}}}"#));
        }
        let mut score = query::function_score(
            query::should(vec![Value::Null]),
            "return _score > params.threshold ? _score : 0;",
            json!({"threshold":self.semantic_threshold}),
            "replace",
        );
        if self.semantic_threshold >= 0.0 {
            // The engine scores in f32. Drop rejected hits without shifting positive scores.
            score["function_score"]["min_score"] = json!(f32::from_bits(1) as f64);
        }
        Ok(render(&score, "", &|path, _| {
            (path == "/function_score/query/bool/should").then(|| format!("[{}]", alternatives.join(",")))
        }))
    }
}

fn embedding_tag(path: &str) -> String {
    format!("_embeddings_{}", path.replace('%', "%25").replace('.', "%2E"))
}

const INPUT: &str = "@SIGMIE_TEMPLATE_TEXT_INPUT";
fn hex(input: &str) -> String {
    input.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}
fn literal(v: &Value) -> String {
    v.to_string().replace("{{", r"\u007b\u007b")
}
fn conditional(flag: &str, yes: &str, no: &str) -> String {
    format!("{{{{#{flag}}}}}{yes}{{{{/{flag}}}}}{{{{^{flag}}}}}{no}{{{{/{flag}}}}}")
}
fn to_json(name: &str) -> String {
    format!("{{{{#toJson}}}}{name}{{{{/toJson}}}}")
}
fn parameter(name: &str, default: &str) -> String {
    let value = to_json(name);
    // Empty lists, empty objects and zero are valid overrides.
    let supplied = format!("_sigmie_supplied.{name}");
    let direct = format!("{value}{{{{^{name}.size}}}}{{{{^{name}}}}}{default}{{{{/{name}}}}}{{{{/{name}.size}}}}");
    conditional(&supplied, &value, &direct)
}
fn render(v: &Value, path: &str, replace: &impl Fn(&str, &Value) -> Option<String>) -> String {
    if let Some(raw) = replace(path, v) {
        return raw;
    }
    match v {
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!(
                    "{}:{}",
                    literal(&json!(k)),
                    render(
                        v,
                        &format!("{path}/{}", k.replace('~', "~0").replace('/', "~1")),
                        replace
                    )
                ))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .enumerate()
                .map(|(i, v)| render(v, &format!("{path}/{i}"), replace))
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => literal(v),
    }
}

/// A stored Sigmie search template on a particular engine.
pub struct StoredTemplate<'a> {
    client: &'a Client,
    id: &'a str,
}

impl Client {
    pub fn stored_template<'a>(&'a self, id: &'a str) -> StoredTemplate<'a> {
        StoredTemplate { client: self, id }
    }
}

impl StoredTemplate<'_> {
    fn request(&self, params: Value) -> Result<Value, Error> {
        Ok(json!({"id":self.id,"params":SearchTemplate::params(params).map_err(Error::Validation)?}))
    }

    pub async fn run(&self, index: &str, params: Value) -> Result<SearchResponse, Error> {
        self.client.search_template(index, &self.request(params)?).await
    }

    pub async fn render(&self, params: Value) -> Result<Option<Value>, Error> {
        match self.client.render_template(&self.request(params)?).await {
            Ok(mut value) => value
                .get_mut("template_output")
                .map(Value::take)
                .map(Some)
                .ok_or(Error::InvalidResponse("template render has no output")),
            Err(error) if error.kind() == Some("resource_not_found_exception") => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn source(&self) -> Result<Option<String>, Error> {
        self.client
            .get_search_script(self.id)
            .await?
            .map(|raw| {
                raw["script"]["source"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(Error::InvalidResponse("stored script has no source"))
            })
            .transpose()
    }

    pub async fn delete(&self) -> Result<bool, Error> {
        match self.client.delete_search_script(self.id).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == Some("resource_not_found_exception") => Ok(false),
            Err(error) => Err(error),
        }
    }
}
