use std::collections::BTreeMap;

use serde_json::{Value,json};
use super::{Metric,aggregation_name,window};

/// Nested mapping paths and optional item-level filters for an analytics request.
#[derive(Default)]
pub struct Scopes {
    pub nested: Vec<String>,
    pub items: BTreeMap<String,Value>,
}

impl Scopes {
    pub(super) fn scope(&self, field: &str) -> Option<&str> {
        self.nested.iter().filter(|p| field.strip_prefix(p.as_str()).is_some_and(|tail| tail.starts_with('.')))
            .max_by_key(|p|p.len()).map(String::as_str)
    }

    fn wrappers(&self, from: &str, to: &str) -> Vec<(String, Value)> {
        let (from,to) = (self.scope(from),self.scope(to));
        let mut wrappers = Vec::new();
        if from == to { return wrappers; }
        if from.is_some() {
            wrappers.push(("reverse_nested.root".into(), json!({"reverse_nested":{}})));
        }
        if let Some(path) = to {
            wrappers.push((format!("nested.{path}"),json!({"nested":{"path":path}})));
            if let Some(query) = self.items.get(path) {
                wrappers.push(("items".into(),json!({"filter":query})));
            }
        }
        wrappers
    }

    pub(super) fn insert(&self, aggs: &mut Value, from: &str, to: &str, name: &str, bucket: Value) {
        let map = self.entered_map(aggs, from, to);
        map[name] = bucket;
    }

    fn entered_map<'a>(&self, aggs: &'a mut Value, from: &str, to: &str) -> &'a mut Value {
        let mut current = aggs;
        for (key, wrapper) in self.wrappers(from, to) {
            let node = current.as_object_mut().expect("aggregation map").entry(key).or_insert(wrapper);
            current = node.as_object_mut().expect("scope bucket").entry("aggs").or_insert_with(|| json!({}));
        }
        current
    }

    pub(super) fn enter(&self, from: &str, to: &str, inner: Value) -> Value {
        let mut aggs = json!({});
        *self.entered_map(&mut aggs, from, to) = inner;
        aggs
    }

    pub(super) fn read<'a>(&self, from: &str, to: &str, bucket: &'a Value) -> &'a Value {
        self.wrappers(from,to).into_iter().fold(bucket,|b,(name,_)| &b[name])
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
    pub fn aggregation(&self, scopes:&Scopes) -> Result<Value,&'static str> {
        let field = self.metric.parts().1;
        let row = scopes.scope(self.row_field);
        if row.is_some() && row != scopes.scope(self.col_field) && row == scopes.scope(field) {
            return Err("Cannot return to the row's nested items after leaving them for the column");
        }
        let metric = scopes.enter(self.col_field,field,json!({"metric":self.metric.aggregation()}));
        let cols = scopes.enter(self.row_field,self.col_field,json!({"cols":{
            "terms":{"field":self.col_field,"size":self.col_limit.get()},"aggs":metric
        }}));
        let rows = scopes.enter(self.date_field,self.row_field,json!({"rows":{
            "terms":{"field":self.row_field,"size":self.row_limit.get()},"aggs":cols
        }}));
        Ok(window(self.name,self.date_field,self.from,self.to,rows))
    }

    pub fn extract(&self, scopes:&Scopes, aggregations:&Value) -> Value {
        fn key(bucket: &Value) -> Value {
            match bucket["key_as_string"].as_str() {
                Some("true") => json!(true), Some("false") => json!(false),
                Some(s) => json!(s), None => bucket["key"].clone(),
            }
        }
        let (metric,field) = self.metric.parts();
        let scoped = scopes.read(self.date_field,self.row_field,&aggregations[aggregation_name(self.name)]);
        let rows: Vec<_> = scoped["rows"]["buckets"].as_array().into_iter().flatten().map(|row|{
            let scoped = scopes.read(self.row_field,self.col_field,row);
            let cells: Vec<_> = scoped["cols"]["buckets"].as_array().into_iter().flatten().map(|col|{
                let value=self.metric.value(&scopes.read(self.col_field,field,col)["metric"]);
                json!({"key":key(col),"count":col["doc_count"],"value":value})
            }).collect();
            json!({"key":key(row),"count":row["doc_count"],"cells":cells})
        }).collect();
        json!({"type":"heatmap","metric":metric,"field":field,"row_field":self.row_field,"col_field":self.col_field,"rows":rows})
    }
}
