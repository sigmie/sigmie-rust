//! Stored keyword search templates and their runtime parameters.
use super::{Search, query};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub struct SearchTemplate<'a> {
    pub search: Search<'a>,
    pub filterable: bool,
    pub sortable: bool,
}

impl<'a> SearchTemplate<'a> {
    pub fn new(search: Search<'a>) -> Self {
        Self {
            search,
            filterable: true,
            sortable: true,
        }
    }

    /// The stored script body accepted by PUT /_scripts/{id}.
    pub fn stored_script(&self) -> Result<Value, String> {
        Ok(json!({"script":{"lang":"mustache","source":self.source()?}}))
    }

    /// Request parameters for a saved or inline template.
    pub fn params(mut parameters: Value) -> Result<Value, String> {
        let params = parameters
            .as_object_mut()
            .ok_or("Expected a template parameter object.")?;
        let text = params
            .get("query_string")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if let Some(sort) = params
            .get("sort")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            params.insert("sort".into(), json!([sort]));
        }
        let mut flags = json!({});
        for name in ["sort", "facets", "filters", "size", "from", "minscore"] {
            flags[name] = json!(params.contains_key(name));
        }
        params.insert("_sigmie_supplied".into(), flags);
        params.insert(
            "_sigmie_lowercase".into(),
            json!({"query_string":text.to_lowercase()}),
        );
        params.insert(
            "_sigmie_boolean_field".into(),
            json!({hex(&text.to_lowercase()):true}),
        );
        params.insert("query_string".into(), json!(text));
        Ok(parameters)
    }

    pub fn source(&self) -> Result<String, String> {
        let mut defaults = self.search.clone();
        let fixed_filters = std::mem::take(&mut defaults.filter_clauses);
        let mut body = defaults.make_search()?;
        let fields = self
            .search
            .properties
            .fields()
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        let mut keyword = Vec::new();
        if !self.search.no_keyword_search {
            for name in self.search.fields.as_ref().unwrap_or(&fields) {
                let (field, _) = self
                    .search
                    .properties
                    .resolve(name)
                    .ok_or_else(|| format!("Field {name} does not exist."))?;
                if field.ty() == "boolean" && !field.has_custom_queries() {
                    let flag = format!("_sigmie_boolean_field.{}", hex(&field.name.to_lowercase()));
                    for q in self.search.field_queries(name, &field.name, 1.0)? {
                        keyword.push(conditional(
                            &flag,
                            &literal(&q),
                            &literal(&query::match_none()),
                        ));
                    }
                } else {
                    for q in self.search.field_queries(name, INPUT, 1.0)? {
                        keyword.push(query_text(&q));
                    }
                }
            }
        }
        if keyword.is_empty() {
            keyword.push(literal(&query::match_none()));
        }
        let mut paths = BTreeMap::new();
        let base = if body["query"].get("function_score").is_some() {
            "/query/function_score/query"
        } else {
            "/query"
        };
        let filter_path = format!("{base}/bool/must/0/bool/filter");
        let filters = body
            .pointer(&filter_path)
            .ok_or("Missing template filter.")?;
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
        let empty = if self.search.no_keyword_search || self.search.no_results_on_empty {
            query::match_none()
        } else {
            query::match_all()
        };
        paths.insert(
            format!("{must_path}/1/bool/should"),
            conditional(
                "query_string",
                &format!("[{}]", keyword.join(",")),
                &literal(&empty),
            ),
        );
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
            paths.insert(
                "/suggest/autocompletion/prefix".into(),
                r#""{{query_string}}""#.into(),
            );
        }
        Ok(render(&body, "", &paths))
    }
}
const INPUT: &str = "@SIGMIE_TEMPLATE_TEXT_INPUT";
fn hex(input: &str) -> String {
    input
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn literal(v: &Value) -> String {
    v.to_string().replace("{{", r"\u007b\u007b")
}
fn conditional(flag: &str, yes: &str, no: &str) -> String {
    format!("{{{{#{flag}}}}}{yes}{{{{/{flag}}}}}{{{{^{flag}}}}}{no}{{{{/{flag}}}}}")
}
fn parameter(name: &str, default: &str) -> String {
    let value = format!("{{{{#toJson}}}}{name}{{{{/toJson}}}}");
    // Empty lists, empty objects and zero are valid overrides.
    let supplied = format!("_sigmie_supplied.{name}");
    let direct = format!(
        "{value}{{{{^{name}.size}}}}{{{{^{name}}}}}{default}{{{{/{name}}}}}{{{{/{name}.size}}}}"
    );
    conditional(&supplied, &value, &direct)
}
fn query_text(v: &Value) -> String {
    // Only operands of generated field queries carry the input. Field names and analyzer names stay literal.
    match v {
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| {
                    let value =
                        if matches!(k.as_str(), "query" | "value") && v.as_str() == Some(INPUT) {
                            r#""{{query_string}}""#.into()
                        } else if matches!(k.as_str(), "query" | "value")
                            && v.as_str().is_some_and(|s| s == INPUT.to_ascii_lowercase())
                        {
                            format!(
                                "\"{}\"",
                                conditional(
                                    "_sigmie_lowercase.query_string",
                                    "{{.}}",
                                    "{{query_string}}"
                                )
                            )
                        } else {
                            query_text(v)
                        };
                    format!("{}:{value}", literal(&json!(k)))
                })
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(query_text).collect::<Vec<_>>().join(",")
        ),
        _ => literal(v),
    }
}
fn render(v: &Value, path: &str, paths: &BTreeMap<String, String>) -> String {
    if let Some(raw) = paths.get(path) {
        return raw.clone();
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
                        paths
                    )
                ))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .enumerate()
                .map(|(i, v)| render(v, &format!("{path}/{i}"), paths))
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => literal(v),
    }
}
