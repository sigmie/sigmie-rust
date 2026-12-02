//! Composable query clauses. Every function returns engine JSON.
use super::{InnerHits, Properties};
use crate::engine::{Client, Error, Hit, MultiSearchRequest, Scan, SearchResponse, SourceFilter};
use serde_json::{Value, json};

pub fn match_all() -> Value {
    json!({"match_all":{"boost":1}})
}
pub fn match_none() -> Value {
    json!({"match_none":{"boost":1}})
}
pub fn boolean(must: Vec<Value>, should: Vec<Value>, must_not: Vec<Value>, filter: Vec<Value>) -> Value {
    let mut body = json!({"boost":1});
    for (name, items) in [
        ("must", must),
        ("should", should),
        ("must_not", must_not),
        ("filter", filter),
    ] {
        if !items.is_empty() {
            body[name] = json!(items);
        }
    }
    json!({"bool":body})
}
pub fn must(items: Vec<Value>) -> Value {
    boolean(items, vec![], vec![], vec![])
}
pub fn should(items: Vec<Value>) -> Value {
    boolean(vec![], items, vec![], vec![])
}
pub fn term(field: &str, value: impl Into<Value>) -> Value {
    value_query("term", field, value.into())
}
pub fn prefix(field: &str, value: impl Into<Value>) -> Value {
    value_query("prefix", field, value.into())
}
pub fn wildcard(field: &str, value: &str) -> Value {
    value_query("wildcard", field, json!(value))
}
pub fn fuzzy(field: &str, value: &str) -> Value {
    value_query("fuzzy", field, json!(value))
}
pub fn regexp(field: &str, value: &str) -> Value {
    value_query("regexp", field, json!(value))
}
fn value_query(kind: &str, field: &str, value: Value) -> Value {
    json!({kind:{field:{"value":value,"boost":1}}})
}
pub fn exists(field: &str) -> Value {
    json!({"exists":{"field":field,"boost":1}})
}
pub fn ids(values: Vec<Value>) -> Value {
    json!({"ids":{"values":values,"boost":1}})
}
pub fn terms(field: &str, values: &[Value]) -> Value {
    if values.len() > 65536 {
        let chunks: Vec<_> = values.chunks(65536).map(|c| terms(field, c)).collect();
        return json!({"constant_score":{"filter":{"bool":{"should":chunks}},"boost":1}});
    }
    let mut inner = json!({field:values});
    if field != "boost" {
        inner["boost"] = json!(1);
    }
    json!({"terms":inner})
}
pub fn terms_lookup(field: &str, index: &str, id: &str, path: &str) -> Value {
    let mut clause = terms(field, &[]);
    clause["terms"][field] = json!({"index":index, "id":id, "path":path});
    clause
}

pub fn terms_with_boost(field: &str, values: &[Value], weight: f64) -> Result<Value, String> {
    let clause = terms(field, values);
    if field == "boost" && clause.get("terms").is_some() {
        return boosted(clause, weight);
    }
    if !weight.is_finite() || weight < 0. {
        return Err("Query boost must be finite and non-negative.".into());
    }
    let mut clause = clause;
    let key = if clause.get("constant_score").is_some() {
        "constant_score"
    } else {
        "terms"
    };
    clause[key]["boost"] = json!(weight);
    Ok(clause)
}
pub fn range_operator(operator: &str) -> Result<&'static str, String> {
    match operator {
        ">" => Ok("gt"),
        ">=" => Ok("gte"),
        "<" => Ok("lt"),
        "<=" => Ok("lte"),
        other => Err(format!("Range operator `{other}` could not be parsed.")),
    }
}

pub fn range(field: &str, bounds: impl IntoIterator<Item = (impl AsRef<str>, Value)>) -> Value {
    let mut body = json!({"boost":1,"relation":"intersects"});
    for (op, val) in bounds {
        let name = range_operator(op.as_ref()).unwrap_or(op.as_ref());
        body[name] = val;
    }
    json!({"range":{field:body}})
}
pub fn date_range(
    field: &str,
    bounds: impl IntoIterator<Item = (impl AsRef<str>, super::aggregation::DateBound)>,
) -> Value {
    range(field, super::aggregation::date_bounds(bounds))
}

/// Build an engine-native vector query. Stored templates can supply the vector as a parameter.
pub fn knn(
    engine: crate::engine::Engine,
    field: &str,
    vector: Value,
    k: usize,
    candidates: usize,
    filter: &Value,
    boost: f64,
) -> Value {
    use crate::engine::Engine;
    let mut clause = match engine {
        Engine::Elasticsearch => {
            json!({"field":field,"query_vector":vector,"k":k,"num_candidates":candidates,"boost":boost})
        }
        Engine::OpenSearch => json!({"vector":vector,"k":k,"boost":boost}),
    };
    if !filter.is_null() && !filter.as_array().is_some_and(Vec::is_empty) {
        clause["filter"] = filter.clone();
    }
    match engine {
        Engine::Elasticsearch => json!({"knn":clause}),
        Engine::OpenSearch => json!({"knn":{field:clause}}),
    }
}
pub fn text(kind: &str, field: &str, value: &str, analyzer: Option<&str>) -> Value {
    let mut body = json!({"query":value,"boost":1});
    if let Some(a) = analyzer {
        body["analyzer"] = json!(a);
    }
    json!({kind:{field:body}})
}
pub fn multi_match(
    fields: &[&str],
    value: &str,
    mode: Option<&str>,
    analyzer: Option<&str>,
    fuzziness: Option<&str>,
) -> Value {
    let mut body = json!({"boost":1,"query":value});
    if !fields.is_empty() {
        body["fields"] = json!(fields);
    }
    if let Some(a) = analyzer {
        body["analyzer"] = json!(a);
    }
    if let Some(m) = mode {
        body["type"] = json!(m);
    }
    if matches!(mode, None | Some("best_fields" | "most_fields" | "bool_prefix"))
        && let Some(f) = fuzziness
    {
        body["fuzziness"] = json!(f);
    }
    json!({"multi_match":body})
}
pub fn nested(path: &str, query: Value) -> Value {
    json!({"nested":{"path":path,"score_mode":"avg","query":query,"boost":1,"ignore_unmapped":true}})
}
pub fn geo_distance(field: &str, distance: &str, latitude: Value, longitude: Value) -> Value {
    let mut body = json!({"distance":distance,"boost":1,"ignore_unmapped":true});
    if body.get(field).is_some() {
        body[format!("{field}.lat")] = latitude;
        body[format!("{field}.lon")] = longitude;
    } else {
        body[field] = json!({"lat":latitude,"lon":longitude});
    }
    json!({"geo_distance":body})
}
pub fn function_score(query: Value, source: &str, params: Value, mode: &str) -> Value {
    let script = json!({"source":source,"params":params});
    json!({"function_score":{"query":query,"boost":1,"script_score":{"script":script},"boost_mode":mode}})
}

/// Preserve numeric spellings such as 1.20 in queries whose operands can also be text.
pub fn raw(input: &str) -> Result<Value, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let wrapper = || json!({"wrapper":{"query":STANDARD.encode(input)}});
    let value = match serde_json::from_str::<Value>(input) {
        Ok(value) => value,
        Err(e)
            if e.to_string().contains("recursion limit exceeded") || e.to_string().contains("number out of range") =>
        {
            return Ok(wrapper());
        }
        Err(_) => return Ok(json!([input])),
    };
    if !value.is_object() && !value.is_array() {
        return Ok(json!([input]));
    }
    fn needs_wrapper(v: &Value) -> bool {
        match v {
            Value::Number(n) => !n.is_i64(),
            Value::Array(a) => a.iter().any(needs_wrapper),
            Value::Object(o) => o
                .iter()
                .any(|(key, value)| key.starts_with('\0') || needs_wrapper(value)),
            _ => false,
        }
    }
    // json_decode and arbitrary_precision both erase the sign on an integer zero.
    static NEGATIVE_ZERO: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[:,\[]\s*-0\s*[,}\]]").unwrap());
    Ok(
        if needs_wrapper(&value) || (input.contains("-0") && NEGATIVE_ZERO.is_match(input)) {
            wrapper()
        } else {
            value
        },
    )
}
pub fn boosted(mut clause: Value, weight: f64) -> Result<Value, String> {
    if !weight.is_finite() || weight < 0. {
        return Err("Query boost must be finite and non-negative.".into());
    }
    if weight == 1. {
        return Ok(clause);
    }
    if let Some((kind, body)) = clause.as_object_mut().and_then(|object| object.iter_mut().next()) {
        let target = match kind.as_str() {
            "term"
            | "prefix"
            | "wildcard"
            | "regexp"
            | "fuzzy"
            | "match"
            | "match_bool_prefix"
            | "match_phrase"
            | "match_phrase_prefix"
            | "range" => body
                .as_object_mut()
                .and_then(|fields| fields.values_mut().next())
                .and_then(|field| field.get_mut("boost")),
            "multi_match" | "geo_distance" | "function_score" | "bool" | "exists" | "constant_score" | "match_all"
            | "match_none" | "ids" | "nested" | "terms" => body.get_mut("boost"),
            _ => None,
        };
        if let Some(slot) = target.filter(|value| value.is_number()) {
            *slot = json!(weight);
            return Ok(clause);
        }
    }
    Ok(json!({"bool":{"must":clause,"boost":weight}}))
}
pub(super) fn normalize_highlight_fields(fields: &mut Value) {
    let empty_to_object = |value: &mut Value| {
        if value.as_array().is_some_and(Vec::is_empty) {
            *value = json!({});
        }
    };
    if let Some(map) = fields.as_object_mut() {
        for options in map.values_mut() {
            empty_to_object(options);
        }
        return;
    }
    let Some(entries) = fields.as_array_mut() else { return };
    let ordered = entries.iter().all(|entry| {
        let Some(map) = entry.as_object().filter(|map| map.len() == 1) else {
            return false;
        };
        let (name, options) = map.iter().next().unwrap();
        options.as_array().is_some_and(Vec::is_empty) || options.is_object() && name != "highlight_query"
    });
    if ordered {
        for entry in entries {
            for options in entry.as_object_mut().unwrap().values_mut() {
                empty_to_object(options);
            }
        }
    } else {
        *fields = Value::Object(
            std::mem::take(entries)
                .into_iter()
                .enumerate()
                .map(|(i, mut v)| {
                    empty_to_object(&mut v);
                    (i.to_string(), v)
                })
                .collect(),
        );
    }
}

/// A low-level request retains arbitrary engine options and owns each clause.
/// These search sections use field names as keys, including numeric field names.
pub(super) fn normalize_named_sections(body: &mut Value) {
    for name in ["aggs", "aggregations", "script_fields", "runtime_mappings", "suggest"] {
        if let Some(section) = body.get_mut(name)
            && let Some(entries) = section.as_array_mut()
        {
            *section = Value::Object(
                std::mem::take(entries)
                    .into_iter()
                    .enumerate()
                    .map(|(index, options)| (index.to_string(), options))
                    .collect(),
            );
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub options: serde_json::Map<String, Value>,
    inner_hits: Option<InnerHits>,
}
impl Request {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(&mut self, key: &str, value: Value) -> &mut Self {
        self.options.insert(key.into(), value);
        self
    }
    pub fn query(&mut self, query: Value) -> &mut Self {
        self.set("query", query)
    }
    pub fn post_filter(&mut self, filter: Value) -> &mut Self {
        self.set("post_filter", filter)
    }

    pub fn parse(&mut self, props: &super::Properties, expression: &str) -> Result<&mut Self, String> {
        Ok(self.query(super::parse_filter(props, expression)?.strict()?))
    }

    pub fn parse_post_filter(&mut self, props: &super::Properties, expression: &str) -> Result<&mut Self, String> {
        Ok(self.post_filter(super::parse_filter(props, expression)?.strict()?))
    }

    /// Keep field order in a sort list, including numeric field names.
    pub fn sort(&mut self, clauses: impl IntoIterator<Item = Value>) -> &mut Self {
        let clauses = clauses
            .into_iter()
            .map(|mut clause| {
                if let Some(fields) = clause.as_object_mut() {
                    for options in fields.values_mut() {
                        if options.as_array().is_some_and(Vec::is_empty) {
                            *options = json!({});
                        }
                    }
                }
                clause
            })
            .collect::<Vec<_>>();
        self.set("sort", json!(clauses))
    }

    pub fn highlight(&mut self, mut options: Value) -> &mut Self {
        if let Some(fields) = options.get_mut("fields") {
            normalize_highlight_fields(fields);
        }
        self.set("highlight", options)
    }

    pub fn sort_by(&mut self, props: &super::Properties, expression: &str) -> Result<&mut Self, String> {
        Ok(self.set("sort", super::parse_sort(props, expression).strict()?))
    }

    pub fn source(&mut self, filter: &SourceFilter) -> &mut Self {
        match filter.raw() {
            Some(source) => self.set("_source", source),
            None => {
                self.options.remove("_source");
                self
            }
        }
    }

    pub fn inner_hits(&mut self, props: &Properties, fields: &[&str], size: usize) -> Result<&mut Self, String> {
        self.inner_hits
            .get_or_insert_with(InnerHits::default)
            .request(props, fields, size)?;
        Ok(self)
    }

    pub fn multi_search_request(&self, index: &str) -> MultiSearchRequest {
        MultiSearchRequest::new(index, self.to_raw())
    }

    pub async fn execute(&self, client: &Client, index: &str) -> Result<SearchResponse, Error> {
        client.search(index, &self.to_raw()).await
    }

    pub async fn lazy(&self, client: &Client, index: &str, chunk: usize) -> Result<Scan, Error> {
        let mut body = self.to_raw();
        body["size"] = json!(chunk);
        client.start_scan(index, &body, "1m").await
    }

    pub async fn each(
        &self,
        client: &Client,
        index: &str,
        chunk: usize,
        mut visit: impl FnMut(Hit),
    ) -> Result<(), Error> {
        let mut scan = self.lazy(client, index, chunk).await?;
        while let Some(hit) = scan.next_hit().await? {
            visit(hit);
        }
        Ok(())
    }

    pub fn to_raw(&self) -> Value {
        let mut raw = json!({"from":0,"size":500,"min_score":0});
        if !self.options.contains_key("retriever") {
            raw["sort"] = json!([]);
            if !self.options.contains_key("knn") {
                raw["query"] = match_all();
            }
        }
        raw.as_object_mut().unwrap().extend(self.options.clone());
        normalize_named_sections(&mut raw);
        if let Some(hits) = &self.inner_hits {
            let except = raw["_source"]["excludes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|field| field.as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            let mut names = Default::default();
            for key in ["query", "post_filter"] {
                if let Some(clause) = raw.get_mut(key) {
                    hits.attach(clause, &except, &mut names);
                }
            }
        }
        raw
    }
}
pub fn match_query(
    field: &str,
    value: &str,
    analyzer: Option<&str>,
    operator: Option<&str>,
    fuzziness: Option<&str>,
) -> Value {
    let mut clause = text("match", field, value, analyzer);
    let body = &mut clause["match"][field];
    if let Some(op) = operator {
        body["operator"] = json!(op);
    }
    if let Some(f) = fuzziness {
        body["fuzziness"] = json!(f);
        body["fuzzy_transpositions"] = json!(true);
        body["prefix_length"] = json!(0);
    }
    clause
}
#[derive(Clone, Debug)]
pub enum Suggester {
    Term {
        mode: String,
        sort: String,
    },
    Phrase {
        gram_size: Option<u32>,
        highlight: Option<(String, String)>,
    },
    Completion {
        analyzer: Option<String>,
        fuzzy: Option<(u32, u32)>,
    },
}
impl Suggester {
    pub fn build(self, field: &str, size: u32, text: Option<&str>) -> Value {
        let settings = json!({"field":field,"size":size.to_string()});
        let mut result = json!({});
        match self {
            Self::Term { mode, sort } => {
                let mut b = settings;
                b["sort"] = json!(sort);
                b["suggest_mode"] = json!(mode);
                result["term"] = b;
            }
            Self::Phrase { gram_size, highlight } => {
                let mut b = settings;
                if let Some(size) = gram_size {
                    b["gram_size"] = json!(size);
                }
                if let Some((pre, post)) = highlight {
                    b["highlight"] = json!({"pre_tag":pre,"post_tag":post});
                }
                result["phrase"] = b;
            }
            Self::Completion { analyzer, fuzzy } => {
                let mut b = settings;
                b["skip_duplicates"] = json!(true);
                if let Some(a) = analyzer {
                    b["analyzer"] = json!(a);
                }
                if let Some((min, prefix)) = fuzzy {
                    b["fuzzy"] =
                        json!({"fuzziness":"AUTO","prefix_length":prefix,"min_length":min,"unicode_aware":true});
                }
                result["completion"] = b;
                if let Some(prefix) = text {
                    result["prefix"] = json!(prefix);
                }
                return result;
            }
        }
        if let Some(t) = text {
            result["text"] = json!(t);
        }
        result
    }
}
pub fn suggest(global: Option<&str>, suggesters: impl IntoIterator<Item = (String, Value)>) -> Value {
    let mut entries: serde_json::Map<_, _> = suggesters.into_iter().collect();
    let name_collision = entries.contains_key("text");
    for body in entries.values_mut() {
        if body.get("completion").is_some() && body.get("prefix").is_none() {
            body["prefix"] = json!(global.unwrap_or(""));
        } else if name_collision
            && body.get("completion").is_none()
            && body.get("text").is_none()
            && let Some(s) = global
        {
            body["text"] = json!(s);
        }
    }
    if !name_collision && let Some(s) = global {
        entries.insert("text".into(), json!(s));
    }
    Value::Object(entries)
}
