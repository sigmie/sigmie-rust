//! Composable query clauses. Every function returns engine JSON.
use serde_json::{Value, json};

pub fn match_all() -> Value {
    json!({"match_all":{"boost":1}})
}
pub fn match_none() -> Value {
    json!({"match_none":{"boost":1}})
}
pub fn boolean(
    must: Vec<Value>,
    should: Vec<Value>,
    must_not: Vec<Value>,
    filter: Vec<Value>,
) -> Value {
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
pub fn range(field: &str, bounds: impl IntoIterator<Item = (impl AsRef<str>, Value)>) -> Value {
    let mut body = json!({"boost":1,"relation":"intersects"});
    for (op, val) in bounds {
        let name = match op.as_ref() {
            ">" => "gt",
            ">=" => "gte",
            "<" => "lt",
            "<=" => "lte",
            other => other,
        };
        body[name] = val;
    }
    json!({"range":{field:body}})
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
    if matches!(
        mode,
        None | Some("best_fields" | "most_fields" | "bool_prefix")
    ) && let Some(f) = fuzziness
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
            if e.to_string().contains("recursion limit exceeded")
                || e.to_string().contains("number out of range") =>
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
            Value::Number(n) => n.is_f64() || n.as_u64().is_some_and(|v| v > i64::MAX as u64),
            Value::Array(a) => a.iter().any(needs_wrapper),
            Value::Object(o) => o
                .iter()
                .any(|(key, value)| key.starts_with('\0') || needs_wrapper(value)),
            _ => false,
        }
    }
    Ok(if needs_wrapper(&value) {
        wrapper()
    } else {
        value
    })
}
pub fn boosted(clause: Value, weight: f64) -> Result<Value, String> {
    if !weight.is_finite() || weight < 0. {
        return Err("Query boost must be finite and non-negative.".into());
    }
    Ok(if weight == 1. {
        clause
    } else {
        json!({"bool":{"must":clause,"boost":weight}})
    })
}
/// A low-level request retains arbitrary engine options and owns each clause.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub options: serde_json::Map<String, Value>,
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
    pub fn to_raw(&self) -> Value {
        let mut raw = json!({"from":0,"size":500,"min_score":0});
        if !self.options.contains_key("retriever") {
            raw["sort"] = json!([]);
            if !self.options.contains_key("knn") {
                raw["query"] = match_all();
            }
        }
        raw.as_object_mut().unwrap().extend(self.options.clone());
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
            Self::Phrase {
                gram_size,
                highlight,
            } => {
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
                    b["fuzzy"] = json!({"fuzziness":"AUTO","prefix_length":prefix,"min_length":min,"unicode_aware":true});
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
pub fn suggest(
    global: Option<&str>,
    suggesters: impl IntoIterator<Item = (String, Value)>,
) -> Value {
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
