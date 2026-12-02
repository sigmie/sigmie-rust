use std::num::NonZeroU32;

use super::{Scopes, Trend, aggregation_name, terms_key, window, window_histogram};
use crate::search::aggregation::date_string;
use serde_json::{Value, json};

pub struct GroupedTrend<'a> {
    pub trend: Trend<'a>,
    pub group_by: &'a str,
    pub limit: NonZeroU32,
}

impl GroupedTrend<'_> {
    pub fn aggregation(&self, scopes: &Scopes) -> Result<Value, String> {
        let t = &self.trend;
        let field = t.metric.parts().1;
        let group_scope = scopes.scope(self.group_by);
        if group_scope.is_some() && group_scope != scopes.scope(t.date_field) && group_scope == scopes.scope(field) {
            return Err(format!(
                "Grouped trend field [{field}] is in the nested items of its group [{}]. The timeline between them leaves those items, and Elasticsearch cannot return to them.",
                self.group_by
            ));
        }
        let hist = window_histogram(t.date_field, t.from, t.to, t.interval, t.time_zone, t.min_doc_count);
        let metric = scopes.enter(t.date_field, field, json!({"metric":t.metric.aggregation()}));
        let series = scopes.enter(
            self.group_by,
            t.date_field,
            json!({"series":{"date_histogram":hist,"aggs":metric}}),
        );
        let groups = scopes.enter(
            t.date_field,
            self.group_by,
            json!({"groups":{"terms":{"field":self.group_by,"size":self.limit.get()},"aggs":series}}),
        );
        Ok(window(
            t.name,
            t.date_field,
            &date_string(t.from),
            &date_string(t.to),
            groups,
        ))
    }

    pub fn extract(&self, scopes: &Scopes, aggs: &Value) -> Value {
        let t = &self.trend;
        let (metric, field) = t.metric.parts();
        let scoped = scopes.read(t.date_field, self.group_by, &aggs[aggregation_name(t.name)]);
        let groups: Vec<_> = scoped["groups"]["buckets"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|g| {
                let scoped = scopes.read(self.group_by, t.date_field, g);
                let series: Vec<_> = scoped["series"]["buckets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|b| {
                        let measured = scopes.read(t.date_field, field, b);
                        json!({"label":b["key_as_string"],"value":t.metric.value(&measured["metric"])})
                    })
                    .collect();
                json!({"group":terms_key(g),"series":series})
            })
            .collect();
        json!({"type":"grouped_trend","metric":metric,"field":field,"group_by":self.group_by,"interval":t.interval.parts().2,"groups":groups})
    }
}
