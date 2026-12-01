//! Scalar analytics on root-level fields with an explicit time window.
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy)]
pub enum Metric<'a> {
    Sum(&'a str),
    Avg(&'a str),
    Min(&'a str),
    Max(&'a str),
    CountValues(&'a str),
    CountDocumentsWith(&'a str),
    Unique(&'a str),
    Median(&'a str),
}

impl<'a> Metric<'a> {
    fn parts(self) -> (&'static str, &'a str) {
        match self {
            Self::Sum(f) => ("sum", f),
            Self::Avg(f) => ("avg", f),
            Self::Min(f) => ("min", f),
            Self::Max(f) => ("max", f),
            Self::CountValues(f) | Self::CountDocumentsWith(f) => ("count", f),
            Self::Unique(f) => ("unique", f),
            Self::Median(f) => ("median", f),
        }
    }

    pub fn aggregation(self) -> Value {
        let (name, field) = self.parts();
        match self {
            Self::CountDocumentsWith(_) => json!({"filter":{"exists":{"field":field,"boost":1}}}),
            Self::CountValues(_) => json!({"value_count":{"field":field}}),
            Self::Unique(_) => json!({"cardinality":{"field":field,"precision_threshold":40000}}),
            Self::Median(_) => json!({"percentiles":{"field":field,"percents":[50]}}),
            _ => json!({name:{"field":field}}),
        }
    }

    pub fn value(self, bucket: &Value) -> Value {
        let value = match self {
            Self::Median(_) => &bucket["values"]["50.0"],
            Self::CountDocumentsWith(_) | Self::CountValues(_) if bucket["value"].is_null() => &bucket["doc_count"],
            _ => &bucket["value"],
        };
        if value.is_number() { value.clone() } else { Value::Null }
    }
}

pub struct Kpi<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub metric: Metric<'a>,
}

impl Kpi<'_> {
    fn aggregation_name(&self) -> String { aggregation_name(self.name) }

    pub fn aggregation(&self) -> Value {
        window(self.name, self.date_field, self.from, self.to, json!({"metric": self.metric.aggregation()}))
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        let bucket = &aggregations[self.aggregation_name()];
        let (metric,field) = self.metric.parts();
        json!({"type":"kpi","metric":metric,"field":field,
            "value":self.metric.value(&bucket["metric"]),
            "count":bucket["doc_count"].as_u64().unwrap_or(0)})
    }
}

impl Kpi<'_> {
    /// Compare the current KPI with an explicit, independently scoped window.
    pub fn delta_aggregation(&self, previous_from: &str, previous_to: &str) -> Value {
        let window = |name, from, to| Kpi { name, from, to, ..*self }.aggregation()[name].clone();
        json!({(self.aggregation_name()): {
            "filter": {"match_all": {}},
            "aggs": {"current":window("current",self.from,self.to),
                     "previous":window("previous",previous_from,previous_to)}
        }})
    }

    pub fn extract_delta(&self, aggregations: &Value) -> Value {
        let bucket = &aggregations[self.aggregation_name()];
        let current = self.metric.value(&bucket["current"]["metric"]);
        let previous = self.metric.value(&bucket["previous"]["metric"]);
        let change = current.as_f64().zip(previous.as_f64()).and_then(|(c,p)| {
            if p == 0.0 { return None; }
            let diff = c-p;
            let ratio = if diff.is_finite() { diff/p.abs() } else { c/p.abs()-p.signum() };
            let percent = ratio * 100.0;
            if !percent.is_finite() { return None; }
            Some(if percent.abs() < (1u64<<52) as f64 { (percent*100.0).round()/100.0 } else { percent })
        });
        let (metric,field) = self.metric.parts();
        json!({"type":"kpi_delta","metric":metric,"field":field,"value":current,"previous":previous,"change_pct":change})
    }
}

fn aggregation_name(name: &str) -> String {
    if name.is_empty() { return "%".to_owned(); }
    name.replace('%', "%25").replace('[', "%5B").replace(']', "%5D").replace('>', "%3E")
}

fn window(name: &str, date_field: &str, from: &str, to: &str, aggs: Value) -> Value {
    json!({(aggregation_name(name)): {
        "filter":{"range":{date_field:{
            "relation":"intersects","boost":1,"gte":from,"lt":to,
            "format":"strict_date_optional_time_nanos"
        }}},
        "aggs": aggs
    }})
}

#[derive(Clone, Copy)]
pub enum SummaryKind<'a> {
    Stats,
    Percentiles(&'a [f64]),
}

pub struct NumericSummary<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub field: &'a str,
    pub kind: SummaryKind<'a>,
}

impl NumericSummary<'_> {
    pub fn aggregation(&self) -> Value {
        let aggs = match self.kind {
            SummaryKind::Stats => json!({"stats":{"stats":{"field":self.field}}}),
            SummaryKind::Percentiles(p) => json!({"metric":{"percentiles":{"field":self.field,"percents":p}}}),
        };
        window(self.name,self.date_field,self.from,self.to,aggs)
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        let bucket = &aggregations[aggregation_name(self.name)];
        match self.kind {
            SummaryKind::Stats => {
                let stats = &bucket["stats"];
                let mut out = json!({"type":"stats","field":self.field,"count":stats["count"].as_u64().unwrap_or(0)});
                for key in ["min","max","avg","sum"] {
                    out[key] = if stats[key].is_number() { stats[key].clone() } else { Value::Null };
                }
                out
            }
            SummaryKind::Percentiles(_) => {
                let mut values = serde_json::Map::new();
                if let Some(raw) = bucket["metric"]["values"].as_object() {
                    for (key,value) in raw {
                        if let Ok(p) = key.parse::<f64>() {
                            if p.is_finite() { values.insert(p.to_string(),value.clone()); }
                        }
                    }
                }
                let values = if values.is_empty() { json!([]) } else { Value::Object(values) };
                json!({"type":"percentiles","field":self.field,"percentiles":values})
            }
        }
    }
}
