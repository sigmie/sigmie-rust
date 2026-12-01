use std::num::NonZeroU32;

use serde_json::{Value, json};

use super::{Metric, Scopes, aggregation_name, terms_key, window};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction { Ascending, Descending }

pub struct Breakdown<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub group_by: &'a str,
    pub metric: Metric<'a>,
    pub limit: NonZeroU32,
    pub direction: Direction,
}

impl Breakdown<'_> {
    pub fn aggregation(&self, scopes: &Scopes) -> Value {
        let field = self.metric.parts().1;
        let mut metrics = json!({"metric": self.metric.aggregation()});
        let count = matches!(self.metric, Metric::CountValues(_) | Metric::CountDocumentsWith(_));
        if !count { metrics["metric_population"] = json!({"value_count":{"field":field}}); }
        let path = scopes.path(self.group_by, field);
        let key = if matches!(self.metric, Metric::Median(_)) { "metric.50" } else { "metric" };
        let direction = match self.direction { Direction::Ascending => "asc", Direction::Descending => "desc" };
        let rank = json!({format!("{path}{key}"):direction});
        let order = match (&self.metric,&self.direction) {
            (Metric::Avg(_) | Metric::Min(_) | Metric::Median(_), Direction::Descending)
            | (Metric::Max(_), Direction::Ascending) => {
                metrics["metric_present"] = json!({"max":{"field":field,"script":"1"}});
                json!([{format!("{path}metric_present"):"desc"},rank])
            }
            _ => rank,
        };
        let groups = scopes.enter(self.date_field,self.group_by,json!({"groups":{
            "terms":{"field":self.group_by,"size":self.limit.get(),"order":order},
            "aggs":scopes.enter(self.group_by,field,metrics)
        }}));
        window(self.name,self.date_field,self.from,self.to,groups)
    }

    pub fn extract(&self, scopes: &Scopes, aggs: &Value) -> Value {
        let (metric,field) = self.metric.parts();
        let scoped = scopes.read(self.date_field,self.group_by,&aggs[aggregation_name(self.name)]);
        let mut rows = Vec::new();
        for bucket in scoped["groups"]["buckets"].as_array().into_iter().flatten() {
            let measured = scopes.read(self.group_by,field,bucket);
            let value = self.metric.value(&measured["metric"]);
            let count = match self.metric {
                Metric::CountValues(_) | Metric::CountDocumentsWith(_) => value.as_u64(),
                _ => measured["metric_population"]["value"].as_u64(),
            };
            rows.push(json!({"key":terms_key(bucket),"value":value,"count":bucket["doc_count"],
                "population":{"document_count":measured["doc_count"].as_u64().unwrap_or(0),
                              "value_count":count.unwrap_or(0),"field":field}}));
        }
        rows.sort_by(|a, b| {
            let (a, b) = (&a["value"], &b["value"]);
            if a.is_null() || b.is_null() { return a.is_null().cmp(&b.is_null()); }
            let integers = a.as_number().and_then(|n| n.as_i128())
                .zip(b.as_number().and_then(|n| n.as_i128()));
            let order = match integers {
                Some((left, right)) => left.cmp(&right),
                None => a.as_f64().partial_cmp(&b.as_f64()).unwrap_or(std::cmp::Ordering::Equal),
            };
            match self.direction { Direction::Ascending => order, Direction::Descending => order.reverse() }
        });
        rows.truncate(self.limit.get() as usize);
        json!({"type":"breakdown","metric":metric,"field":field,"group_by":self.group_by,"rows":rows})
    }
}
