use std::collections::BTreeMap;

use super::{Metric, aggregation_name, window};
use crate::search::Properties;
use serde_json::{Value, json};

/// Nested mapping paths and optional item-level filters for an analytics request.
#[derive(Default, Clone)]
pub struct Scopes {
    pub nested: Vec<String>,
    pub items: BTreeMap<String, Value>,
}

impl Scopes {
    pub(super) fn include_mapping(&mut self, properties: &Properties) {
        fn collect(properties: &Properties, prefix: &str, paths: &mut Vec<String>) {
            for field in &properties.0 {
                let path = format!("{prefix}{}", field.name);
                if field.ty() == "nested" && !paths.contains(&path) {
                    paths.push(path.clone());
                }
                collect(&field.children, &format!("{path}."), paths);
            }
        }

        self.nested
            .retain(|path| properties.resolve(path).is_none_or(|(field, _)| field.ty() == "nested"));
        collect(properties, "", &mut self.nested);
    }

    pub(super) fn apply_item_filters(&mut self, query: &Value) {
        for path in &self.nested {
            if let Some(selected) = item_clause(query, path, false) {
                let filter = self.items.remove(path).map_or_else(
                    || selected.clone(),
                    |previous| json!({"bool":{"filter":[previous,selected]}}),
                );
                self.items.insert(path.clone(), filter);
            }
        }
    }

    pub(super) fn scope(&self, field: &str) -> Option<&str> {
        self.nested
            .iter()
            .filter(|p| field.strip_prefix(p.as_str()).is_some_and(|tail| tail.starts_with('.')))
            .max_by_key(|p| p.len())
            .map(String::as_str)
    }

    fn wrappers(&self, from: &str, to: &str) -> Vec<(String, Value)> {
        let (from, to) = (self.scope(from), self.scope(to));
        let mut wrappers = Vec::new();
        if from == to {
            return wrappers;
        }
        if from.is_some() {
            wrappers.push(("reverse_nested.root".into(), json!({"reverse_nested":{}})));
        }
        if let Some(path) = to {
            wrappers.push((format!("nested.{path}"), json!({"nested":{"path":path}})));
            if let Some(query) = self.items.get(path) {
                wrappers.push(("items".into(), json!({"filter":query})));
            }
        }
        wrappers
    }

    pub(super) fn path(&self, from: &str, to: &str) -> String {
        self.wrappers(from, to)
            .into_iter()
            .map(|(name, _)| format!("{name}>"))
            .collect()
    }

    pub(super) fn insert(&self, aggs: &mut Value, from: &str, to: &str, name: &str, bucket: Value) {
        let map = self.entered_map(aggs, from, to);
        map[name] = bucket;
    }

    fn entered_map<'a>(&self, aggs: &'a mut Value, from: &str, to: &str) -> &'a mut Value {
        let mut current = aggs;
        for (key, wrapper) in self.wrappers(from, to) {
            let node = current
                .as_object_mut()
                .expect("aggregation map")
                .entry(key)
                .or_insert(wrapper);
            current = node
                .as_object_mut()
                .expect("scope bucket")
                .entry("aggs")
                .or_insert_with(|| json!({}));
        }
        current
    }

    pub(super) fn enter(&self, from: &str, to: &str, inner: Value) -> Value {
        let mut aggs = json!({});
        *self.entered_map(&mut aggs, from, to) = inner;
        aggs
    }

    pub(super) fn read<'a>(&self, from: &str, to: &str, bucket: &'a Value) -> &'a Value {
        self.wrappers(from, to)
            .into_iter()
            .fold(bucket, |b, (name, _)| &b[name])
    }
}

// A mixed root/nested disjunction admits a parent without selecting any particular item.
// A negation outside a nested query excludes parents. Inside it, the item query is kept intact.
fn item_clause(query: &Value, path: &str, whole: bool) -> Option<Value> {
    if let Some(nested) = query["nested"]["path"].as_str() {
        if nested == path {
            return Some(query["nested"]["query"].clone());
        }
        if nested.strip_prefix(path).is_some_and(|suffix| suffix.starts_with('.')) {
            return Some(query.clone());
        }
    }
    let boolean = query.get("bool")?;
    if whole
        && boolean["must_not"]
            .as_array()
            .is_some_and(|clauses| !clauses.is_empty())
    {
        return None;
    }
    let mut clauses = Vec::new();
    for key in ["filter", "must"] {
        for child in boolean[key].as_array().into_iter().flatten() {
            match item_clause(child, path, whole) {
                Some(clause) => clauses.push(clause),
                None if whole => return None,
                None => {}
            }
        }
    }
    if let Some(alternatives) = boolean["should"].as_array() {
        match alternatives
            .iter()
            .map(|q| item_clause(q, path, true))
            .collect::<Option<Vec<_>>>()
        {
            Some(local) => clauses.push(json!({"bool":{"should":local,"minimum_should_match":1}})),
            None if whole => return None,
            None => {}
        }
    }
    match clauses.len() {
        0 => None,
        1 => clauses.pop(),
        _ => Some(json!({"bool":{"filter":clauses}})),
    }
}

pub struct Heatmap<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub row_field: &'a str,
    pub col_field: &'a str,
    pub metric: Metric<'a>,
    pub row_limit: std::num::NonZeroU32,
    pub col_limit: std::num::NonZeroU32,
}

impl Heatmap<'_> {
    pub fn aggregation(&self, scopes: &Scopes) -> Result<Value, String> {
        let field = self.metric.parts().1;
        let row = scopes.scope(self.row_field);
        if row.is_some() && row != scopes.scope(self.col_field) && row == scopes.scope(field) {
            return Err(format!(
                "Heatmap field [{field}] is in the nested items of its row [{}]. The column [{}] between them leaves those items, and Elasticsearch cannot return to them.",
                self.row_field, self.col_field
            ));
        }
        let metric = scopes.enter(self.col_field, field, json!({"metric":self.metric.aggregation()}));
        let cols = scopes.enter(
            self.row_field,
            self.col_field,
            json!({"cols":{
                "terms":{"field":self.col_field,"size":self.col_limit.get()},"aggs":metric
            }}),
        );
        let rows = scopes.enter(
            self.date_field,
            self.row_field,
            json!({"rows":{
                "terms":{"field":self.row_field,"size":self.row_limit.get()},"aggs":cols
            }}),
        );
        Ok(window(self.name, self.date_field, self.from, self.to, rows))
    }

    pub fn extract(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        let (metric, field) = self.metric.parts();
        let scoped = scopes.read(
            self.date_field,
            self.row_field,
            &aggregations[aggregation_name(self.name)],
        );
        let rows: Vec<_> = scoped["rows"]["buckets"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                let scoped = scopes.read(self.row_field, self.col_field, row);
                let cells: Vec<_> = scoped["cols"]["buckets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|col| {
                        let value = self.metric.value(&scopes.read(self.col_field, field, col)["metric"]);
                        json!({"key":super::terms_key(col),"count":col["doc_count"],"value":value})
                    })
                    .collect();
                json!({"key":super::terms_key(row),"count":row["doc_count"],"cells":cells})
            })
            .collect();
        json!({"type":"heatmap","metric":metric,"field":field,"row_field":self.row_field,"col_field":self.col_field,"rows":rows})
    }
}
