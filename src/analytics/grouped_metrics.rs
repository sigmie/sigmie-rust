use std::{borrow::Cow, cmp::Ordering, num::NonZeroU32};

use serde_json::{Map, Value, json};

use super::{Direction, Metric, Scopes, aggregation_name, window};
use crate::search::{Field, Properties, aggregation::Aggregation, query};

#[derive(Clone, Copy, Debug)]
pub struct GroupedMetric<'a> {
    pub key: &'a str,
    pub label: Option<&'a str>,
    /// Omit the metric to count the documents in the group that have a timeline value.
    pub metric: Option<Metric<'a>>,
}

pub struct GroupedMetrics<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub group_by: &'a str,
    pub metrics: &'a [GroupedMetric<'a>],
    pub sort_metric: &'a str,
    pub limit: NonZeroU32,
    pub direction: Direction,
    pub min_count: Option<u64>,
    /// Alias labels and their source terms, in insertion order.
    pub bucket_aliases: &'a [(&'a str, &'a [Value])],
    pub aliases_only: bool,
}

struct Measure<'a> {
    key: &'a str,
    label: &'a str,
    metric: Option<Metric<'a>>,
    field: Cow<'a, str>,
    reported_field: Cow<'a, str>,
    name: String,
    population: String,
}

impl Measure<'_> {
    fn kind(&self) -> &'static str {
        self.metric.map_or("count", |metric| metric.parts().0)
    }

    fn value(&self, bucket: &Value) -> Value {
        self.metric.map_or_else(
            || json!(bucket["doc_count"].as_u64().unwrap_or(0)),
            |metric| metric.value(&bucket[&self.name]),
        )
    }
}

pub(super) struct Alias<'a> {
    pub(super) label: &'a str,
    pub(super) values: Vec<Value>,
}

impl GroupedMetrics<'_> {
    pub fn aggregation(&self, scopes: &Scopes, properties: &Properties) -> Value {
        let group = aggregatable_field(self.group_by, properties);
        let measures = self.measures(&group, scopes, properties);
        let metric_aggs = self.metric_aggs(&group, scopes, &measures);
        let aliases = self.aliases(properties);
        let mut aggs = Map::new();

        if !self.aliases_only {
            let keys: Vec<_> = measures.iter().map(|measure| measure.key).collect();
            let rank = self.ranking(&measures);
            let direction = match self.direction {
                Direction::Ascending => "asc",
                Direction::Descending => "desc",
            };
            let mut children = metric_aggs.clone();
            let order = if let Some(metric) = rank.metric {
                let path = scopes.path(&group, &rank.field);
                let suffix = if matches!(metric, Metric::Median(_)) { ".50" } else { "" };
                let order = json!({format!("{path}{}{suffix}", rank.name): direction});
                if matches!(
                    (metric, self.direction),
                    (
                        Metric::Avg(_) | Metric::Min(_) | Metric::Median(_),
                        Direction::Descending
                    ) | (Metric::Max(_), Direction::Ascending)
                ) {
                    let name = pipeline_name("metric_present", &keys);
                    scopes.insert(
                        &mut children,
                        &group,
                        &rank.field,
                        &name,
                        json!({"max":{"field":rank.field,"script":"1"}}),
                    );
                    json!([{format!("{path}{name}"):"desc"},order])
                } else {
                    order
                }
            } else {
                json!({"_count":direction})
            };
            let limit = self.limit.get() as usize;
            children[pipeline_name("limit", &keys)] = Aggregation::bucket_sort(vec![], None, Some(limit)).to_raw();
            let mut terms = json!({"field":group,"size":limit.max(100),"order":order});
            if let Some(min_count) = self.min_count {
                terms["min_doc_count"] = json!(min_count);
            }
            if !aliases.is_empty() {
                let lowercase = properties.resolve(self.group_by).is_some_and(|(field, _)| {
                    let exact = if group == self.group_by {
                        Some(field)
                    } else {
                        field.keyword_subfield()
                    };
                    exact
                        .and_then(|field| field.mapping_options()["normalizer"].as_str())
                        .is_some_and(|name| !name.is_empty())
                });
                let exclude = excluded_alias_values(&aliases, lowercase);
                terms["exclude"] = json!(exclude);
            }
            aggs.insert("groups".into(), json!({"terms":terms,"aggs":children}));
        }

        for (index, alias) in aliases.iter().enumerate() {
            let mut bucket = json!({"filter":query::terms(&group, &alias.values)});
            if metric_aggs.as_object().is_some_and(|aggs| !aggs.is_empty()) {
                bucket["aggs"] = metric_aggs.clone();
            }
            aggs.insert(format!("alias_{index}"), bucket);
        }

        let aggs = scopes.enter(self.date_field, &group, Value::Object(aggs));
        window(self.name, self.date_field, self.from, self.to, aggs)
    }

    pub fn extract(&self, scopes: &Scopes, properties: &Properties, aggregations: &Value) -> Value {
        let group = aggregatable_field(self.group_by, properties);
        let groups = scopes.read(self.date_field, &group, &aggregations[aggregation_name(self.name)]);
        let measures = self.measures(&group, scopes, properties);
        let sort = self.ranking(&measures).key;
        let row = |key: &str, bucket: &Value| {
            let mut metrics = Map::new();
            let mut populations = Map::new();
            for measure in &measures {
                let measured = scopes.read(&group, &measure.field, bucket);
                let value = measure.value(measured);
                let value_count = if measure.kind() == "count" {
                    value.as_u64()
                } else {
                    measured[&measure.population]["value"].as_u64()
                };
                populations.insert(
                    measure.key.into(),
                    json!({
                        "document_count":measured["doc_count"].as_u64().unwrap_or(0),
                        "value_count":value_count.unwrap_or(0),
                        "field":measure.reported_field
                    }),
                );
                metrics.insert(measure.key.into(), value);
            }
            json!({"key":key,"value":metrics[sort],"count":bucket["doc_count"].as_u64().unwrap_or(0),
                "metrics":metrics,"metric_populations":populations})
        };
        let mut rows = Vec::new();
        if !self.aliases_only {
            for bucket in groups["groups"]["buckets"].as_array().into_iter().flatten() {
                let key = bucket
                    .get("key_as_string")
                    .filter(|key| !key.is_null())
                    .unwrap_or(&bucket["key"]);
                rows.push(row(&bucket_label(key), bucket));
            }
        }
        let min_count = self.min_count.unwrap_or(1);
        for (index, alias) in self.aliases(properties).into_iter().enumerate() {
            if let Some(bucket) = groups.get(format!("alias_{index}"))
                && bucket["doc_count"].as_u64().unwrap_or(0) >= min_count
            {
                let mut row = row(alias.label, bucket);
                row["source_keys"] = json!(alias.values);
                rows.push(row);
            }
        }
        rows.sort_by(|a, b| compare_values(&a["value"], &b["value"], self.direction));
        rows.truncate(self.limit.get() as usize);
        let metrics: Vec<_> = measures
            .iter()
            .map(|measure| {
                json!({
                    "key":measure.key,"label":measure.label,"metric":measure.kind(),"field":measure.reported_field
                })
            })
            .collect();
        let mut result = json!({"type":"grouped_metrics","metric":sort,"field":sort,"group_by":group,
            "rows":rows,"metrics":metrics,"min_count":min_count,"sort_metric":sort});
        if !self.bucket_aliases.is_empty() {
            result["bucket_aliases"] = Value::Object(
                self.bucket_aliases
                    .iter()
                    .map(|(label, values)| ((*label).into(), json!(values)))
                    .collect(),
            );
        }
        if self.aliases_only {
            result["bucket_aliases_only"] = json!(true);
        }
        result
    }

    fn measures<'a>(&'a self, group: &str, scopes: &Scopes, properties: &Properties) -> Vec<Measure<'a>> {
        let defaults = [GroupedMetric {
            key: "count",
            label: Some("Count"),
            metric: None,
        }];
        let mut specs: Vec<_> = self
            .metrics
            .iter()
            .filter_map(|spec| {
                let key = trim_key(spec.key);
                (!key.is_empty()).then_some(GroupedMetric { key, ..*spec })
            })
            .collect();
        if specs.is_empty() {
            specs.extend(defaults);
        }
        let keys: Vec<_> = specs.iter().map(|spec| spec.key).collect();
        specs
            .into_iter()
            .enumerate()
            .map(|(index, spec)| {
                let (metric, field) = match spec.metric {
                    None if scopes.scope(group) == scopes.scope(self.date_field) => {
                        (None, Cow::Borrowed(self.date_field))
                    }
                    None => (
                        Some(Metric::CountDocumentsWith(self.date_field)),
                        Cow::Borrowed(self.date_field),
                    ),
                    Some(Metric::CountValues(field)) if is_text(field, properties) => {
                        (Some(Metric::CountDocumentsWith(field)), Cow::Borrowed(field))
                    }
                    Some(Metric::CountDocumentsWith(field)) => (spec.metric, Cow::Borrowed(field)),
                    Some(metric) => (Some(metric), aggregatable_field(metric.parts().1, properties)),
                };
                let reported_field = if spec.metric.is_none() {
                    Cow::Borrowed("")
                } else {
                    field.clone()
                };
                let name = if matches!(spec.key, "_key" | "_count" | "key" | "key_as_string" | "doc_count")
                    || spec.key.contains(['.', '>', '[', ']'])
                {
                    let hex: String = spec.key.bytes().map(|byte| format!("{byte:02x}")).collect();
                    unused_name(format!("metric_{hex}"), "_metric", &keys)
                } else {
                    spec.key.into()
                };
                let label = spec
                    .label
                    .map(|label| label.trim_matches(|character: char| character.is_whitespace() || character == '\0'))
                    .filter(|label| !label.is_empty())
                    .unwrap_or(spec.key);
                Measure {
                    key: spec.key,
                    label,
                    metric,
                    field,
                    reported_field,
                    name,
                    population: unused_name(format!("population_{index}"), "_population", &keys),
                }
            })
            .collect()
    }

    fn ranking<'a, 'b>(&self, measures: &'a [Measure<'b>]) -> &'a Measure<'b> {
        measures
            .iter()
            .find(|measure| measure.key == self.sort_metric)
            .or_else(|| {
                measures
                    .iter()
                    .find(|measure| self.sort_metric == "count" && measure.kind() == "count")
            })
            .unwrap_or(&measures[0])
    }

    fn metric_aggs(&self, group: &str, scopes: &Scopes, measures: &[Measure<'_>]) -> Value {
        let mut aggs = json!({});
        for measure in measures {
            if let Some(metric) = measure.metric {
                scopes.insert(
                    &mut aggs,
                    group,
                    &measure.field,
                    &measure.name,
                    metric.aggregation_on(&measure.field),
                );
                if measure.kind() != "count" {
                    scopes.insert(
                        &mut aggs,
                        group,
                        &measure.field,
                        &measure.population,
                        json!({"value_count":{"field":measure.field}}),
                    );
                }
            }
        }
        aggs
    }

    fn aliases(&self, properties: &Properties) -> Vec<Alias<'_>> {
        let field = properties.resolve(self.group_by).map(|(field, _)| field);
        normalized_aliases(self.bucket_aliases, field)
    }
}

pub(super) fn normalized_aliases<'a>(input: &'a [(&'a str, &'a [Value])], field: Option<&Field>) -> Vec<Alias<'a>> {
    let mut aliases: Vec<Alias<'_>> = Vec::new();
    for (label, values) in input {
        let label = trim_key(label);
        if label.is_empty() {
            continue;
        }
        let label_value = json!(label);
        let implicit = field.is_none_or(|field| accepts_alias_label(field, &label_value));
        let values: Vec<_> = implicit
            .then_some(&label_value)
            .into_iter()
            .chain(*values)
            .filter_map(|value| match value {
                Value::Bool(_) => Some(value.clone()),
                Value::String(text)
                    if trim_key(text).is_empty()
                        && field.is_some_and(|field| field.ty() == "boolean" || numeric_field(field)) =>
                {
                    None
                }
                Value::String(_) | Value::Number(_) => Some(json!(bucket_label(value))),
                _ => None,
            })
            .collect();
        if values.is_empty() {
            continue;
        }
        let index = aliases
            .iter()
            .position(|alias| alias.label == label)
            .unwrap_or_else(|| {
                aliases.push(Alias {
                    label,
                    values: Vec::new(),
                });
                aliases.len() - 1
            });
        let alias = &mut aliases[index];
        for value in values {
            if !alias.values.contains(&value) {
                alias.values.push(value);
            }
        }
    }
    aliases
}

pub(super) fn excluded_alias_values(aliases: &[Alias<'_>], lowercase: bool) -> Vec<Value> {
    aliases
        .iter()
        .flat_map(|alias| &alias.values)
        .map(|value| match value.as_str() {
            // Lucene lowercases each code point without context or multi-letter expansion.
            Some(text) if lowercase => json!(
                text.chars()
                    .map(|c| { c.to_lowercase().next().unwrap_or(c) })
                    .collect::<String>()
            ),
            _ => value.clone(),
        })
        .collect()
}

fn trim_key(text: &str) -> &str {
    text.trim_matches([' ', '\n', '\r', '\t', '\x0b', '\0'])
}

fn is_text(field: &str, properties: &Properties) -> bool {
    properties.resolve(field).is_some_and(|(field, _)| field.ty() == "text")
}

fn aggregatable_field<'a>(field: &'a str, properties: &Properties) -> Cow<'a, str> {
    properties
        .resolve(field)
        .filter(|(field, _)| field.ty() == "text")
        .and_then(|(mapping, _)| mapping.exact_name(field))
        .map_or(Cow::Borrowed(field), Cow::Owned)
}

fn unused_name(mut name: String, suffix: &str, keys: &[&str]) -> String {
    while keys.contains(&name.as_str()) {
        name.push_str(suffix);
    }
    name
}

fn pipeline_name(name: &str, keys: &[&str]) -> String {
    if keys.contains(&name) {
        unused_name(format!("pipeline_{name}"), "_pipeline", keys)
    } else {
        name.into()
    }
}

fn numeric_field(field: &Field) -> bool {
    matches!(
        field.ty(),
        "byte" | "short" | "integer" | "long" | "unsigned_long" | "float" | "half_float" | "double" | "scaled_float"
    )
}

fn accepts_alias_label(field: &Field, label: &Value) -> bool {
    match field.ty() {
        "boolean" => matches!(label.as_str(), Some("true" | "false")),
        "date" | "date_nanos" => {
            let formats = field.mapping_options()["format"]
                .as_str()
                .unwrap_or("strict_date_optional_time||epoch_millis");
            let formats = formats
                .split("||")
                .filter(|format| {
                    matches!(
                        *format,
                        "strict_date_optional_time"
                            | "strict_date_optional_time_nanos"
                            | "epoch_millis"
                            | "epoch_second"
                    )
                })
                .collect::<Vec<_>>();
            if formats.is_empty() {
                return false;
            }
            let mut field = field.clone();
            field
                .set_mapping_option("format", json!(formats.join("||")))
                .and_then(|field| field.set_mapping_option("ignore_malformed", json!(false)))
                .and_then(|field| field.validate(label))
                .is_ok()
        }
        _ if numeric_field(field) => {
            let mut field = field.clone();
            field
                .set_mapping_option("coerce", json!(true))
                .and_then(|field| field.set_mapping_option("ignore_malformed", json!(false)))
                .and_then(|field| field.validate(label))
                .is_ok()
        }
        _ => true,
    }
}

fn bucket_label(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Number(number) if number.is_f64() => {
            let number = number.as_f64().expect("floating-point bucket key");
            if number == 0.0 || (0.0001..1e17).contains(&number.abs()) {
                return number.to_string();
            }
            let scientific = format!("{number:e}");
            let (mantissa, exponent) = scientific.split_once('e').expect("scientific notation");
            let fraction = if mantissa.contains('.') { "" } else { ".0" };
            format!(
                "{mantissa}{fraction}e{:+}",
                exponent.parse::<i32>().expect("decimal exponent")
            )
        }
        _ => value.to_string(),
    }
}

fn compare_values(a: &Value, b: &Value, direction: Direction) -> Ordering {
    if a.is_null() || b.is_null() {
        return a.is_null().cmp(&b.is_null());
    }
    let integers = a
        .as_number()
        .and_then(|number| number.as_i128())
        .zip(b.as_number().and_then(|number| number.as_i128()));
    let order = match integers {
        Some((a, b)) => a.cmp(&b),
        None => a.as_f64().partial_cmp(&b.as_f64()).unwrap_or(Ordering::Equal),
    };
    match direction {
        Direction::Ascending => order,
        Direction::Descending => order.reverse(),
    }
}
