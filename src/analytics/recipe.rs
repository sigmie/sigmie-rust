//! Saved, typed parameters for a canonical analytics request.
use std::collections::{BTreeMap, BTreeSet};

use ring::digest::{SHA256, digest};
use serde_json::{Map, Value, json};

use super::{
    AnalyticsRequest,
    request::{csv_values, integer, iso_date, trim, valid_period},
};
use crate::php_json;
use crate::search::{Field, Properties, parse_filter, parse_sort};

type Object = Map<String, Value>;
type Result<T> = std::result::Result<T, String>;
const RANKED: &[&str] = &["breakdown", "multi_breakdown", "union_breakdown", "grouped_metrics"];
const TYPES: &[&str] = &["integer", "number", "string", "period", "date", "timezone_offset"];
const TERMS: &[&str] = &["keyword", "text", "number", "boolean", "date"];
const SLOT_KEYS: &[&str] = &["name", "target", "type", "required", "minimum", "maximum", "default"];
const FILTER_KEYS: &[&str] = &["field", "operator", "slot"];

#[derive(Debug, Clone)]
pub struct QueryRecipe {
    definition: Value,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().map(trim).unwrap_or("")
}
fn present(value: &Value) -> bool {
    !value.is_null() && value.as_str() != Some("")
}
fn unknown(object: &Object, allowed: &[&str], label: &str) -> Result<()> {
    let extra: Vec<_> = object
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect();
    if extra.is_empty() {
        Ok(())
    } else {
        Err(format!("Unknown query recipe {label}: {}.", extra.join(", ")))
    }
}
fn list<'a>(value: &'a Value, key: &str, allowed: &[&str]) -> Result<&'a [Value]> {
    let Some(items) = value.get(key) else { return Ok(&[]) };
    let items = items
        .as_array()
        .ok_or_else(|| format!("Query recipe {key} must be a list of arrays."))?;
    for item in items {
        let map = item
            .as_object()
            .filter(|o| !o.is_empty())
            .ok_or_else(|| format!("Each query recipe {key} item must be an object."))?;
        unknown(map, allowed, &format!("{key} keys"))?;
    }
    Ok(items)
}
fn request(input: Object) -> Result<AnalyticsRequest> {
    AnalyticsRequest::from_array(input).map_err(|e| e.to_string())
}

impl QueryRecipe {
    /// Normalize a recipe definition and verify the template and its declared slots.
    pub fn from_array(input: &Value) -> Result<Self> {
        let object = input.as_object().ok_or("Query recipe definition must be an object.")?;
        unknown(
            object,
            &["version", "dataset", "template", "slots", "filter_templates"],
            "definition keys",
        )?;
        if object.get("version").is_some_and(|v| v.as_i64() != Some(1)) {
            return Err("Unsupported query recipe version.".into());
        }
        if object.get("dataset").is_some_and(|v| !v.is_string()) {
            return Err("Query recipe dataset must be a string.".into());
        }
        if object.get("template").is_some_and(|v| !v.is_object() && !v.is_array()) {
            return Err("Query recipe template must be an array.".into());
        }
        let input_slots = list(input, "slots", SLOT_KEYS)?;
        let input_filters = list(input, "filter_templates", FILTER_KEYS)?;
        for slot in input_slots {
            for key in ["name", "type"] {
                if slot.get(key).is_some_and(|v| !v.is_string()) {
                    return Err(format!("Query recipe slot {key} must be a string."));
                }
            }
            if slot.get("target").is_some_and(|v| !v.is_string() && !v.is_null()) {
                return Err("Query recipe slot target must be a string or null.".into());
            }
            if slot.get("required").is_some_and(|v| !v.is_boolean()) {
                return Err("Query recipe slot required must be a boolean.".into());
            }
        }
        for f in input_filters {
            for key in FILTER_KEYS {
                if f.get(key).is_some_and(|v| !v.is_string()) {
                    return Err(format!("Query recipe filter template {key} must be a string."));
                }
            }
        }
        let dataset = text(input, "dataset");
        let mut template = match &input["template"] {
            Value::Object(object) => object.clone(),
            Value::Array(values) => values
                .iter()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value.clone()))
                .collect(),
            _ => Object::new(),
        };
        let widget = template
            .get("widget")
            .and_then(Value::as_str)
            .map(trim)
            .unwrap_or("")
            .to_owned();
        if RANKED.contains(&widget.as_str()) {
            let sort = template.get("sort").and_then(Value::as_str).unwrap_or("");
            let dir = sort
                .split_once(':')
                .map_or("desc", |(_, s)| trim(s))
                .to_ascii_lowercase();
            if !matches!(dir.as_str(), "asc" | "desc") {
                return Err(format!("Unsupported query recipe ranking direction [{dir}]."));
            }
            template.insert("sort".into(), json!(format!("metric:{dir}")));
        }
        let mut slots: Vec<_> = input_slots.iter().map(normalize_slot).collect::<Result<_>>()?;
        if (template.contains_key("limit")
            || RANKED.contains(&widget.as_str())
            || matches!(widget.as_str(), "table" | "heatmap" | "grouped_trend"))
            && !slots.iter().any(|s| s["target"] == "limit")
        {
            let mut candidates = (0..).map(|i| match i {
                0 => "limit".into(),
                1 => "result_limit".into(),
                _ => format!("result_limit_{i}"),
            });
            let name = candidates
                .find(|name| slots.iter().all(|slot| slot["name"] != name.as_str()))
                .unwrap();
            slots.push(
                json!({"name":name,"target":"limit","type":"integer","required":false,"minimum":1,"maximum":100}),
            );
        }
        slots.sort_by(|a, b| text(a, "name").cmp(text(b, "name")));
        let original = template.clone();
        for slot in &slots {
            let Some(target) = slot["target"].as_str() else {
                continue;
            };
            if target != "range" && (slot.get("default").is_some() || !template.contains_key(target)) {
                let v = if let Some(v) = slot.get("default") {
                    v.clone()
                } else {
                    placeholder(slot, target)?
                };
                template.insert(target.into(), v);
            }
        }
        let mut template = request(template)?.to_array().clone();
        for slot in &mut slots {
            let Some(target) = slot["target"].as_str().map(str::to_owned) else {
                continue;
            };
            let canonical = template.remove(&target);
            if let Some(raw) = original.get(&target)
                && slot.get("default").is_none()
                && (slot["required"] != true || target == "limit")
            {
                let v = canonical.as_ref().unwrap_or(raw);
                if present(v) {
                    slot["default"] = slot_value(slot, v)?;
                }
            }
        }
        let mut filters:Vec<_>=input_filters.iter().map(|f|json!({"field":text(f,"field"),"operator":f["operator"].as_str().map(trim).unwrap_or("equals"),"slot":text(f,"slot")})).collect();
        filters.sort_by_key(|f| FILTER_KEYS.iter().map(|k| text(f, k)).collect::<Vec<_>>().join("|"));
        if !dataset.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            || !dataset
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        {
            return Err(format!("Invalid query recipe dataset [{dataset}]."));
        }
        let mut names = BTreeSet::new();
        let mut targets = BTreeSet::new();
        for slot in &slots {
            let name = text(slot, "name");
            let ty = text(slot, "type");
            if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
            {
                return Err(format!("Invalid query recipe slot name [{name}]."));
            }
            if !TYPES.contains(&ty) {
                return Err(format!("Unsupported query recipe slot type [{ty}]."));
            }

            let minimum = &slot["minimum"];
            let maximum = &slot["maximum"];
            if ty == "timezone_offset"
                && (minimum.as_i64().is_some_and(|value| value < -840)
                    || maximum.as_i64().is_some_and(|value| value > 840))
            {
                return Err(format!(
                    "Query recipe slot [{name}] timezone bounds must stay between -840 and 840."
                ));
            }
            if let Some(target) = slot["target"].as_str() {
                let expected = match target {
                    "limit" | "min_count" | "bucket_size" | "precision" => "integer",
                    "range" => "period",
                    "from" | "to" => "date",
                    "timezone_offset" => "timezone_offset",
                    "interval" | "percents" => "string",
                    _ => return Err(format!("Unsupported query recipe slot target [{target}].")),
                };
                if ty != expected {
                    return Err(format!(
                        "Query recipe slot [{name}] type [{ty}] is incompatible with target [{target}]."
                    ));
                }
                if !targets.insert(target) {
                    return Err(format!("Duplicate query recipe slot target [{target}]."));
                }
            }
            if !names.insert(name) {
                return Err(format!("Duplicate query recipe slot [{name}]."));
            }
            if exceeds(minimum, maximum) {
                return Err(format!("Query recipe slot [{name}] minimum cannot exceed its maximum."));
            }
        }
        for filter in &filters {
            if text(filter, "field").is_empty() {
                return Err("Query recipe filter field is required.".into());
            }
            filter_operator(text(filter, "operator"))?;
            let slot = text(filter, "slot");
            if !names.contains(slot) {
                return Err(format!("Query recipe filter references unknown slot [{slot}]."));
            }
        }
        Ok(Self {
            definition: json!({
                "version": 1,
                "dataset": dataset,
                "template": template,
                "slots": slots,
                "filter_templates": filters,
            }),
        })
    }

    pub fn to_array(&self) -> &Value {
        &self.definition
    }

    /// Apply provided values or defaults, then validate the resulting analytics request.
    pub fn bind(&self, bindings: &Object) -> Result<AnalyticsRequest> {
        let slots = self.definition["slots"].as_array().unwrap();
        let unknown_bindings: Vec<_> = bindings
            .keys()
            .map(String::as_str)
            .filter(|name| !slots.iter().any(|slot| slot["name"] == *name))
            .collect();
        if !unknown_bindings.is_empty() {
            return Err(format!(
                "Unknown query recipe bindings: {}.",
                unknown_bindings.join(", ")
            ));
        }

        let mut template = self.definition["template"].as_object().unwrap().clone();
        let mut resolved = Object::new();
        for slot in slots {
            let name = text(slot, "name");
            let value = bindings.get(name).unwrap_or(&slot["default"]);
            if !present(value) {
                if slot["required"] == true {
                    return Err(format!("Query recipe binding [{name}] is required."));
                }
                continue;
            }
            let value = slot_value(slot, value)?;
            if let Some(target) = slot["target"].as_str() {
                template.insert(target.into(), value.clone());
            }
            resolved.insert(name.into(), value);
        }

        let mut filters = Vec::new();
        for filter in self.definition["filter_templates"].as_array().unwrap() {
            let Some(value) = resolved.get(text(filter, "slot")) else {
                continue;
            };
            let field = text(filter, "field");
            let value = match value.as_str() {
                Some(string) => {
                    let escaped = string.replace('\\', "\\\\").replace('\'', "\\'").replace('*', "\\*");
                    format!("'{escaped}'")
                }
                None => php_json::encode(value),
            };
            let (prefix, comparison) = filter_operator(text(filter, "operator"))?;
            filters.push(format!("{prefix}{field}{comparison}{value}"));
        }
        if !filters.is_empty() {
            let bound = filters.join(" AND ");
            let filters = match template.get("filters").and_then(Value::as_str).map(trim) {
                Some(fixed) if !fixed.is_empty() => format!("({fixed}) AND ({bound})"),
                _ => bound,
            };
            template.insert("filters".into(), json!(filters));
        }
        request(template)
    }
}

fn filter_operator(operator: &str) -> Result<(&'static str, &'static str)> {
    Ok(match operator {
        "equals" => ("", ":"),
        "not_equals" => ("NOT ", ":"),
        "gt" => ("", ">"),
        "gte" => ("", ">="),
        "lt" => ("", "<"),
        "lte" => ("", "<="),
        _ => return Err(format!("Unsupported query recipe filter operator [{operator}].")),
    })
}

fn placeholder(slot: &Value, target: &str) -> Result<Value> {
    Ok(match target {
        "limit" => json!(slot["minimum"].as_i64().unwrap_or(1).max(1)),
        "from" => json!("2000-01-01"),
        "to" => json!("2000-02-01"),
        "timezone_offset" | "min_count" => json!(0),
        "interval" => json!("day"),
        "bucket_size" => json!(1),
        "precision" => json!(5),
        "percents" => json!("50"),
        _ => return Err(format!("Unsupported query recipe slot target [{target}].")),
    })
}
fn normalize_slot(s: &Value) -> Result<Value> {
    let name = text(s, "name");
    let ty = s["type"].as_str().map(trim).unwrap_or("string");
    let target = text(s, "target");
    let mut slot = json!({"name":name,"target":(!target.is_empty()).then_some(target),"type":ty,"required":s["required"].as_bool().unwrap_or(false)});
    for key in ["minimum", "maximum"] {
        if present(&s[key]) {
            if !matches!(ty, "integer" | "number" | "timezone_offset") {
                return Err(format!(
                    "Query recipe slot [{name}] may define bounds only for integer or number types."
                ));
            }
            slot[key] = numeric(ty, &s[key], &format!("{name} {key}"))?;
        }
    }
    if present(&s["default"]) {
        slot["default"] = if TYPES.contains(&ty) {
            slot_value(&slot, &s["default"])?
        } else {
            s["default"].clone()
        };
    }
    Ok(slot)
}
fn numeric(ty: &str, v: &Value, name: &str) -> Result<Value> {
    if ty != "number" {
        return integer(v)
            .map(Value::from)
            .ok_or_else(|| format!("Query recipe binding [{name}] must be an integer."));
    }
    if v.is_i64() || v.is_f64() {
        return Ok(v.clone());
    }
    let s = v.as_str().map(trim);
    if let Some(i) = s.and_then(|s| s.parse::<i64>().ok()) {
        return Ok(json!(i));
    }
    let f = s
        .filter(|s| s.bytes().any(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| v.as_f64())
        .ok_or_else(|| format!("Query recipe binding [{name}] must be numeric."))?;
    if !f.is_finite() {
        return Err(format!("Query recipe binding [{name}] must be finite."));
    }
    Ok(json!(f))
}
fn exceeds(a: &Value, b: &Value) -> bool {
    if let (Some(a), Some(b)) = (a.as_i64(), b.as_i64()) {
        a > b
    } else {
        a.as_f64().zip(b.as_f64()).is_some_and(|(a, b)| a > b)
    }
}
fn slot_value(s: &Value, v: &Value) -> Result<Value> {
    let (name, ty) = (text(s, "name"), text(s, "type"));
    let invalid = |why: &str| format!("Query recipe binding [{name}] {why}.");
    if matches!(ty, "integer" | "number" | "timezone_offset") {
        let v = numeric(ty, v, name)?;
        if exceeds(&s["minimum"], &v)
            || exceeds(&v, &s["maximum"])
            || ty == "timezone_offset" && !(-840..=840).contains(&v.as_i64().unwrap())
        {
            return Err(invalid("is outside its allowed range"));
        }
        return Ok(v);
    }
    let raw = v.as_str().ok_or_else(|| invalid("must be a string"))?;
    let value = trim(raw);
    if value.is_empty() {
        return Err(invalid("cannot be empty"));
    }
    if ty == "period" && !valid_period(value) {
        return Err(invalid("must be a supported period"));
    }
    if ty == "date" && !iso_date(value) {
        return Err(invalid("must be a valid ISO 8601 date"));
    }
    Ok(json!(if ty == "string" { raw } else { value }))
}

fn field_type(f: &Field) -> &'static str {
    match f.ty() {
        "byte" | "short" | "integer" | "long" | "unsigned_long" | "float" | "half_float" | "double"
        | "scaled_float" => "number",
        "date" | "date_nanos" => "date",
        "keyword" => "keyword",
        "boolean" => "boolean",
        "geo_point" => "geo",
        "text" if f.keyword_subfield().is_some() => "text",
        "text" => "full_text",
        _ => "other",
    }
}
fn declared_field_types(properties: &Properties) -> BTreeMap<String, &'static str> {
    fn collect(properties: &Properties, prefix: &str, fields: &mut BTreeMap<String, &'static str>) {
        for field in &properties.0 {
            let path = format!("{prefix}{}", field.name);
            fields.insert(path.clone(), field_type(field));
            collect(&field.children, &format!("{path}."), fields);
        }
    }

    let mut fields = BTreeMap::new();
    collect(properties, "", &mut fields);
    fields
}

fn metric_types(metric: &str) -> &'static [&'static str] {
    match metric {
        "unique" => TERMS,
        "min" | "max" | "median" => &["number", "date"],
        _ => &["number"],
    }
}
fn static_filter(props: &Properties, filter: &str, key: &str) -> Result<()> {
    parse_filter(props, filter)
        .and_then(|p| p.strict())
        .map(|_| ())
        .map_err(|e| format!("Invalid query recipe {key}: {e}"))
}
fn sort(props: &Properties, sort: &str, key: &str) -> Result<()> {
    let tokens = sort.split_whitespace().collect::<Vec<_>>();
    if key == "sort" && tokens.len() != 1 {
        return Err("Query recipe sort must contain exactly one field.".into());
    }
    for t in tokens {
        if matches!(t, "_score" | "_doc" | "_score:desc") || t.contains('[') {
            continue;
        }
        let mut parts = t.split(':');
        let field = parts.next().unwrap();
        let dir = parts.next();
        if field.is_empty() || parts.next().is_some() {
            return Err(format!("Unsupported query recipe {key} [{t}]."));
        }
        if let Some(dir) = dir
            && !matches!(dir, "asc" | "desc")
        {
            return Err(format!("Unsupported query recipe {key} direction [{dir}]."));
        }
    }
    parse_sort(props, sort)
        .strict()
        .map(|_| ())
        .map_err(|e| format!("Invalid query recipe {key}: {e}"))
}

impl QueryRecipe {
    /// Check grouping, metrics, filters and sort expressions against the target index.
    pub fn validate_against(&self, props: &Properties) -> Result<&Self> {
        let t = &self.definition["template"];
        let fields = declared_field_types(props);
        let require = |field: &str, key: &str, types: &[&str]| -> Result<&'static str> {
            let ty = fields
                .get(field)
                .copied()
                .ok_or_else(|| format!("Query recipe {key} field [{field}] does not exist in the index."))?;
            if !types.is_empty() && !types.contains(&ty) {
                return Err(format!(
                    "Query recipe {key} field [{field}] has incompatible type [{ty}]."
                ));
            }
            Ok(ty)
        };
        let widget = text(t, "widget");
        let date = text(t, "date_field");
        require(date, "date_field", &["date"])?;
        let nested = |f: &str| props.resolve(f).is_some_and(|(_, nested)| nested.is_some());
        if nested(date) {
            return Err(format!(
                "Query recipe date_field [{date}] must be outside nested documents."
            ));
        }
        for key in ["field", "bucket_field"] {
            if let Some(f) = t[key].as_str().filter(|s| !s.is_empty()) {
                require(f, key, &[])?;
            }
        }
        let groups = csv_values(text(t, "group_by_fields")).collect::<Vec<_>>();
        for field in [
            "field",
            "bucket_field",
            "group_by",
            "row_field",
            "col_field",
            "id_field",
            "cohort_field",
        ]
        .iter()
        .map(|key| text(t, key))
        .chain(groups.iter().copied())
        {
            if nested(field) {
                return Err(format!(
                    "Query recipe field [{field}] must be outside nested documents."
                ));
            }
        }
        let field = text(t, "field");
        let metric = text(t, "metric");
        let types: &[&str] = match widget {
            "geo" => &["geo"],
            "percentiles" => &["number", "date"],
            "distribution" | "stats" => &["number"],
            _ if !field.is_empty() && !matches!(metric, "" | "count") => metric_types(metric),
            _ => &[],
        };
        if !types.is_empty() {
            require(field, "field", types)?;
        }
        for (k, types) in [
            ("bucket_field", &["number"][..]),
            ("group_by", TERMS),
            ("row_field", TERMS),
            ("col_field", TERMS),
            ("id_field", TERMS),
            ("cohort_field", &["date"]),
        ] {
            if !text(t, k).is_empty() {
                require(text(t, k), k, types)?;
            }
        }
        let mut group_types = BTreeSet::new();
        for field in groups {
            let ty = require(
                field,
                "group_by_fields",
                if widget == "union_breakdown" {
                    &["keyword", "text", "number", "boolean"]
                } else {
                    TERMS
                },
            )?;
            group_types.insert(if matches!(ty, "keyword" | "text") { "string" } else { ty });
        }
        if widget == "union_breakdown" && group_types.len() > 1 {
            return Err("Query recipe union_breakdown group_by_fields must have compatible types.".into());
        }
        for key in ["fields", "hit_fields"] {
            for field in csv_values(text(t, key)) {
                require(field, key, &[])?;
            }
        }
        for k in ["sort", "hit_sort"] {
            let s = text(t, k);
            if !s.is_empty() && (k == "hit_sort" || !RANKED.contains(&widget)) {
                sort(props, s, k)?;
            }
        }
        if widget == "grouped_metrics" {
            let metrics: Vec<Value> = serde_json::from_str(text(t, "metrics"))
                .map_err(|_| "Query recipe grouped metrics must be valid JSON.")?;
            for m in metrics {
                if !m.is_object() {
                    return Err("Query recipe grouped metric must be an object.".into());
                }
                let name = text(&m, "metric");
                let field = text(&m, "field");
                if name != "count" || !field.is_empty() {
                    require(
                        field,
                        "metrics.field",
                        if name == "count" { &[] } else { metric_types(name) },
                    )?;
                }
            }
        }
        for f in self.definition["filter_templates"].as_array().unwrap() {
            let field = text(f, "field");
            let ty = require(field, "filter_template", &[])?;
            let slot = self.definition["slots"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == f["slot"])
                .unwrap();
            let valid = match ty {
                "number" => matches!(text(slot, "type"), "number" | "integer"),
                "date" => slot["type"] == "date",
                "keyword" | "text" | "full_text" | "boolean" => {
                    slot["type"] == "string" && matches!(text(f, "operator"), "equals" | "not_equals")
                }
                _ => false,
            };
            if !valid {
                return Err(format!(
                    "Query recipe filter slot for [{field}] does not match its field type or operator."
                ));
            }
        }
        for key in ["filters", "hit_filters"] {
            let f = text(t, key);
            if !f.is_empty() {
                static_filter(props, f, key)?;
            }
        }
        if widget == "funnel" {
            let steps: Vec<Value> = serde_json::from_str(text(t, "steps")).map_err(|e| e.to_string())?;
            for s in steps {
                static_filter(props, text(&s, "filter"), "funnel step filter")?;
            }
        }
        Ok(self)
    }

    /// PHP-compatible SHA-256 identity of this normalized recipe.
    pub fn hash(&self) -> String {
        // PHP hashes the schema's declaration order, independent of input key order.
        fn members(value: &Value, keys: &[&str]) -> String {
            let pairs = keys
                .iter()
                .filter_map(|k| {
                    value
                        .get(k)
                        .map(|v| format!("{}:{}", php_json::encode(&json!(k)), php_json::encode(v)))
                })
                .collect::<Vec<_>>();
            format!("{{{}}}", pairs.join(","))
        }
        let d = &self.definition;
        let mut template = d["template"].clone();
        template.sort_all_objects();
        let list = |key: &str, keys: &[&str]| {
            d[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| members(v, keys))
                .collect::<Vec<_>>()
                .join(",")
        };
        let encoded = format!(
            "{{\"version\":1,\"dataset\":{},\"template\":{},\"slots\":[{}],\"filter_templates\":[{}]}}",
            php_json::encode(&d["dataset"]),
            php_json::encode(&template),
            list("slots", SLOT_KEYS),
            list("filter_templates", FILTER_KEYS)
        );
        hash(&encoded)
    }
    /// Identify the supported analytics contract and mapped field types.
    pub fn contract_fingerprint(props: &Properties) -> String {
        let fields = declared_field_types(props);
        let list = fields.keys().enumerate().all(|(i, k)| k == &i.to_string());
        let fields = if list {
            json!(fields.into_values().collect::<Vec<_>>())
        } else {
            json!(fields)
        };
        hash(&format!(
            "{{\"recipe_version\":1,\"analytics_widgets\":{},\"analytics_keys\":{},\"fields\":{}}}",
            php_json::encode(&json!(AnalyticsRequest::WIDGETS)),
            php_json::encode(&json!(AnalyticsRequest::KEYS)),
            php_json::encode(&fields)
        ))
    }
}
fn hash(raw: &str) -> String {
    digest(&SHA256, raw.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
