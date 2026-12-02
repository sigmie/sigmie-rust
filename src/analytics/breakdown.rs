use std::num::NonZeroU32;

use serde_json::{Value, json};

use super::grouped_metrics::{excluded_alias_values, normalized_aliases};
use super::{Metric, Scopes, aggregation_name, terms_key, window};
use crate::search::{Field, query};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Ascending,
    Descending,
}

pub struct Breakdown<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub bucket_aliases: &'a [(&'a str, &'a [Value])],
    pub group_type: Option<&'a Field>,
    pub group_by: &'a str,
    pub metric: Metric<'a>,
    pub limit: NonZeroU32,
    pub direction: Direction,
}

impl Breakdown<'_> {
    pub fn aggregation(&self, scopes: &Scopes) -> Value {
        let field = self.metric.parts().1;
        let (metrics, order) = ranked_metric(scopes, self.group_by, self.metric, self.direction, true);
        let children = scopes.enter(self.group_by, field, metrics);
        let mut groups = json!({"groups":{
            "terms":{"field":self.group_by,"size":self.limit.get(),"order":order},
            "aggs":children
        }});
        let aliases = normalized_aliases(self.bucket_aliases, self.group_type);
        if !aliases.is_empty() {
            let lowercase = self
                .group_type
                .and_then(|field| {
                    if field.ty() == "text" {
                        field.keyword_subfield()
                    } else {
                        Some(field)
                    }
                })
                .is_some_and(|field| {
                    field.mapping_options()["normalizer"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                });
            groups["groups"]["terms"]["exclude"] = json!(excluded_alias_values(&aliases, lowercase));
        }
        for (index, alias) in aliases.iter().enumerate() {
            groups[format!("alias_{index}")] =
                json!({"filter":query::terms(self.group_by,&alias.values),"aggs":children});
        }
        let groups = scopes.enter(self.date_field, self.group_by, groups);
        window(self.name, self.date_field, self.from, self.to, groups)
    }

    pub fn extract(&self, scopes: &Scopes, aggs: &Value) -> Value {
        let (metric, field) = self.metric.parts();
        let scoped = scopes.read(self.date_field, self.group_by, &aggs[aggregation_name(self.name)]);
        let mut rows = Vec::new();
        for bucket in scoped["groups"]["buckets"].as_array().into_iter().flatten() {
            let measured = scopes.read(self.group_by, field, bucket);
            rows.push(measured_row(terms_key(bucket), bucket, measured, self.metric));
        }
        for (i, alias) in normalized_aliases(self.bucket_aliases, self.group_type)
            .into_iter()
            .enumerate()
        {
            let bucket = &scoped[format!("alias_{i}")];
            if bucket["doc_count"].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            let measured = scopes.read(self.group_by, field, bucket);
            let mut row = measured_row(json!(alias.label), bucket, measured, self.metric);
            row["source_keys"] = json!(alias.values);
            rows.push(row);
        }
        rows.sort_by(|a, b| {
            let (a, b) = (&a["value"], &b["value"]);
            if a.is_null() || b.is_null() {
                return a.is_null().cmp(&b.is_null());
            }
            let integers = a
                .as_number()
                .and_then(|n| n.as_i128())
                .zip(b.as_number().and_then(|n| n.as_i128()));
            let order = match integers {
                Some((left, right)) => left.cmp(&right),
                None => a.as_f64().partial_cmp(&b.as_f64()).unwrap_or(std::cmp::Ordering::Equal),
            };
            match self.direction {
                Direction::Ascending => order,
                Direction::Descending => order.reverse(),
            }
        });
        rows.truncate(self.limit.get() as usize);
        let mut result = json!({"type":"breakdown","metric":metric,"field":field,"group_by":self.group_by,"rows":rows});
        if !self.bucket_aliases.is_empty() {
            result["bucket_aliases"] = Value::Object(
                self.bucket_aliases
                    .iter()
                    .map(|(label, values)| ((*label).into(), json!(values)))
                    .collect(),
            );
        }
        result
    }
}

fn measured_row(key: Value, bucket: &Value, measured: &Value, metric: Metric) -> Value {
    let value = metric.value(&measured["metric"]);
    let count = match metric {
        Metric::CountValues(_) | Metric::CountDocumentsWith(_) => value.as_u64(),
        _ => measured["metric_population"]["value"].as_u64(),
    };
    json!({"key":key,"value":value,"count":bucket["doc_count"].as_u64().unwrap_or(0),
        "population":{"document_count":measured["doc_count"].as_u64().unwrap_or(0),
                      "value_count":count.unwrap_or(0),"field":metric.parts().1}})
}

fn ranked_metric(
    scopes: &Scopes,
    group: &str,
    metric: Metric,
    direction: Direction,
    population: bool,
) -> (Value, Value) {
    let field = metric.parts().1;
    let mut metrics = json!({"metric": metric.aggregation()});
    let count = matches!(metric, Metric::CountValues(_) | Metric::CountDocumentsWith(_));
    if population && !count {
        metrics["metric_population"] = json!({"value_count":{"field":field}});
    }
    let path = scopes.path(group, field);
    let key = if matches!(metric, Metric::Median(_)) {
        "metric.50"
    } else {
        "metric"
    };
    let order_name = match direction {
        Direction::Ascending => "asc",
        Direction::Descending => "desc",
    };
    let rank = json!({format!("{path}{key}"):order_name});
    let order = match (&metric, &direction) {
        (Metric::Avg(_) | Metric::Min(_) | Metric::Median(_), Direction::Descending)
        | (Metric::Max(_), Direction::Ascending) => {
            metrics["metric_present"] = json!({"max":{"field":field,"script":"1"}});
            json!([{format!("{path}metric_present"):"desc"},rank])
        }
        _ => rank,
    };
    (metrics, order)
}

pub struct MultiBreakdown<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub group_by: &'a [&'a str],
    pub metric: Metric<'a>,
    pub limit: NonZeroU32,
    pub direction: Direction,
}

impl MultiBreakdown<'_> {
    fn fields(&self, properties: &crate::search::Properties) -> Vec<String> {
        self.group_by
            .iter()
            .map(|name| {
                properties
                    .resolve(name)
                    .filter(|(field, _)| field.ty() == "text")
                    .and_then(|(field, _)| field.exact_name(name))
                    .unwrap_or_else(|| (*name).to_owned())
            })
            .collect()
    }

    pub fn aggregation(&self, scopes: &Scopes, properties: &crate::search::Properties) -> Result<Value, String> {
        self.group_aggregation(scopes, properties, false)
    }

    pub fn union_aggregation(&self, scopes: &Scopes, properties: &crate::search::Properties) -> Result<Value, String> {
        self.group_aggregation(scopes, properties, true)
    }

    fn group_aggregation(
        &self,
        scopes: &Scopes,
        properties: &crate::search::Properties,
        union: bool,
    ) -> Result<Value, String> {
        use crate::search::aggregation::Aggregation;
        let fields = self.fields(properties);
        let group = fields.first().ok_or("Missing breakdown fields.")?;
        if !union && fields.len() < 2 {
            return Err("A composite breakdown requires at least two fields.".into());
        }
        let scope = scopes.scope(group);
        if fields.iter().any(|field| scopes.scope(field) != scope) {
            let (label, aggregation) = if union {
                ("Union", "terms")
            } else {
                ("Multi", "multi_terms")
            };
            return Err(format!(
                "{label} breakdown fields [{}] are not in the same documents. One {aggregation} aggregation reads the fields of one document or of one nested item.",
                self.group_by.join(", ")
            ));
        }
        let names: Vec<_> = fields.iter().map(String::as_str).collect();
        let buckets = if union {
            Aggregation::union_terms(&names)
        } else {
            Aggregation::multi_terms(&names)
        };
        let (metrics, order) = ranked_metric(scopes, group, self.metric, self.direction, union);
        let mut buckets = buckets
            .option("size", json!(self.limit.get()))
            .option("order", order)
            .to_raw();
        buckets["aggs"] = scopes.enter(group, self.metric.parts().1, metrics);
        let groups = scopes.enter(self.date_field, group, json!({"groups":buckets}));
        Ok(window(self.name, self.date_field, self.from, self.to, groups))
    }

    pub fn extract_union(
        &self,
        scopes: &Scopes,
        properties: &crate::search::Properties,
        aggs: &Value,
    ) -> Result<Value, String> {
        let fields = self.fields(properties);
        let group = fields.first().ok_or("Missing union breakdown fields.")?;
        let (metric, field) = self.metric.parts();
        let scoped = scopes.read(self.date_field, group, &aggs[aggregation_name(self.name)]);
        let rows: Vec<_> = scoped["groups"]["buckets"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|bucket| {
                let measured = scopes.read(group, field, bucket);
                measured_row(bucket["key"].clone(), bucket, measured, self.metric)
            })
            .collect();
        Ok(json!({"type":"union_breakdown","metric":metric,"field":field,"group_by_fields":fields,"rows":rows}))
    }

    pub fn extract(
        &self,
        scopes: &Scopes,
        properties: &crate::search::Properties,
        aggs: &Value,
    ) -> Result<Value, String> {
        let fields = self.fields(properties);
        let group = fields.first().ok_or("Missing composite breakdown fields.")?;
        let (metric, field) = self.metric.parts();
        let scoped = scopes.read(self.date_field, group, &aggs[aggregation_name(self.name)]);
        let mut rows = Vec::new();
        for bucket in scoped["groups"]["buckets"].as_array().into_iter().flatten() {
            let values = bucket["key"]
                .as_array()
                .filter(|v| v.len() == fields.len())
                .ok_or("Composite breakdown key does not match the grouping fields.")?;
            let key: serde_json::Map<_, _> = self
                .group_by
                .iter()
                .zip(values)
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect();
            let labels: Vec<String> = values
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    Value::Number(number) if number.is_f64() => decimal_label(number.as_f64().unwrap()),
                    _ => v.to_string(),
                })
                .collect();
            let measured = scopes.read(group, field, bucket);
            rows.push(json!({"key":key,"key_values":values,"label":labels.join(" / "),
                "value":self.metric.value(&measured["metric"]),"count":bucket["doc_count"].as_u64().unwrap_or(0)}));
        }
        Ok(json!({"type":"multi_breakdown","metric":metric,"field":field,"group_by":fields,"rows":rows}))
    }
}

// PHP JSON labels use fixed notation for decimal exponents -4 through 16.
fn decimal_label(value: f64) -> String {
    if value == 0.0 || (0.0001..1e17).contains(&value.abs()) {
        return value.to_string();
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("scientific notation");
    let fraction = if mantissa.contains('.') { "" } else { ".0" };
    let sign = if exponent.starts_with('-') { "" } else { "+" };
    format!("{mantissa}{fraction}e{sign}{exponent}")
}
