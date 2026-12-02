//! Analytics widgets over an explicit time window.
mod breakdown;
mod dashboard;
mod grouped_trend;
pub use grouped_trend::GroupedTrend;
mod grouped_metrics;
use crate::php_json;
use crate::search::aggregation::{date_format, date_string};
pub use breakdown::{Breakdown, Direction, MultiBreakdown};
pub use dashboard::{Dashboard, Widget};
pub use grouped_metrics::{GroupedMetric, GroupedMetrics};
mod period;
mod window;
pub use window::{AnalyticsWindow, CustomWindowFormat, WindowFormat};
mod execute;
mod recipe;
mod request;
pub use recipe::QueryRecipe;
mod heatmap;
mod retention;
mod table;
pub use heatmap::{Heatmap, Scopes};
pub use period::Period;
pub use request::{AnalyticsRequest, AnalyticsRequestError};
pub use retention::Retention;
use serde_json::{Value, json};
pub use table::Table;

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
        self.aggregation_on(self.parts().1)
    }

    fn aggregation_on(self, field: &str) -> Value {
        let (name, _) = self.parts();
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
    fn aggregation_name(&self) -> String {
        aggregation_name(self.name)
    }

    pub fn aggregation(&self) -> Value {
        self.aggregation_scoped(&Scopes::default())
    }

    fn aggregation_scoped(&self, scopes: &Scopes) -> Value {
        window(
            self.name,
            self.date_field,
            self.from,
            self.to,
            scopes.enter(
                self.date_field,
                self.metric.parts().1,
                json!({"metric": self.metric.aggregation()}),
            ),
        )
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        self.extract_scoped(&Scopes::default(), aggregations)
    }

    fn extract_scoped(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        let bucket = &aggregations[self.aggregation_name()];
        let (metric, field) = self.metric.parts();
        json!({"type":"kpi","metric":metric,"field":field,
            "value":self.metric.value(&scopes.read(self.date_field,field,bucket)["metric"]),
            "count":bucket["doc_count"].as_u64().unwrap_or(0)})
    }
}

impl Kpi<'_> {
    /// Compare the current KPI with an explicit, independently scoped window.
    pub fn delta_aggregation(&self, previous_from: &str, previous_to: &str) -> Value {
        self.delta_aggregation_scoped(&Scopes::default(), previous_from, previous_to)
    }

    fn delta_aggregation_scoped(&self, scopes: &Scopes, previous_from: &str, previous_to: &str) -> Value {
        let window = |name, from, to| {
            Kpi {
                name,
                from,
                to,
                ..*self
            }
            .aggregation_scoped(scopes)[name]
                .clone()
        };
        json!({(self.aggregation_name()): {
            "filter": {"match_all": {}},
            "aggs": {"current":window("current",self.from,self.to),
                     "previous":window("previous",previous_from,previous_to)}
        }})
    }

    pub fn extract_delta(&self, aggregations: &Value) -> Value {
        self.extract_delta_scoped(&Scopes::default(), aggregations)
    }

    fn extract_delta_scoped(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        let bucket = &aggregations[self.aggregation_name()];
        let current = self
            .metric
            .value(&scopes.read(self.date_field, self.metric.parts().1, &bucket["current"])["metric"]);
        let previous = self
            .metric
            .value(&scopes.read(self.date_field, self.metric.parts().1, &bucket["previous"])["metric"]);
        let change = current.as_f64().zip(previous.as_f64()).and_then(|(c, p)| {
            if p == 0.0 {
                return None;
            }
            let diff = c - p;
            let ratio = if diff.is_finite() {
                diff / p.abs()
            } else {
                c / p.abs() - p.signum()
            };
            let percent = ratio * 100.0;
            if !percent.is_finite() {
                return None;
            }
            Some(if percent.abs() < (1u64 << 52) as f64 {
                (percent * 100.0).round() / 100.0
            } else {
                percent
            })
        });
        let (metric, field) = self.metric.parts();
        json!({"type":"kpi_delta","metric":metric,"field":field,"value":current,"previous":previous,"change_pct":change})
    }
}

fn aggregation_name(name: &str) -> String {
    if name.is_empty() {
        return "%".to_owned();
    }
    name.replace('%', "%25")
        .replace('[', "%5B")
        .replace(']', "%5D")
        .replace('>', "%3E")
}

fn millis_window(bounds: &mut Value, field: &str) {
    // Millisecond timelines contain discrete instants. Round both exclusive-window bounds upward.
    if let Some(range) = bounds.pointer_mut("/range").and_then(|r| r.get_mut(field))
        && let (Some(a), Some(b)) = (range["gte"].as_str(), range["lt"].as_str())
        && let (Ok(a), Ok(b)) = (
            chrono::DateTime::parse_from_rfc3339(a),
            chrono::DateTime::parse_from_rfc3339(b),
        )
        && [a, b].iter().any(|d| d.timestamp_subsec_nanos() % 1_000_000 != 0)
    {
        let ceil = |d: chrono::DateTime<chrono::FixedOffset>| {
            d.timestamp_millis() + i64::from(d.timestamp_subsec_nanos() % 1_000_000 != 0)
        };
        range["gte"] = json!(ceil(a));
        range["lt"] = json!(ceil(b));
        range["format"] = json!("epoch_millis");
    }
}
fn window(name: &str, date_field: &str, from: &str, to: &str, aggs: Value) -> Value {
    let (a, b) = (date_format(from), date_format(to));
    let format = if a == b { a.to_owned() } else { format!("{a}||{b}") };
    json!({(aggregation_name(name)): {
        "filter":{"range":{date_field:{
            "relation":"intersects","boost":1,"gte":from,"lt":to,
            "format":format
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

fn percentile_entries(raw: &Value, requested: &[f64]) -> Vec<(String, Value)> {
    let Some(raw) = raw.as_object() else { return vec![] };
    let label = |percent: f64| php_json::encode(&json!(percent));
    let mut values = std::collections::BTreeMap::new();
    let mut names = vec![];
    for (name, value) in raw {
        if let Ok(number) = name.parse::<f64>()
            && number.is_finite()
        {
            let name = label(number);
            names.push(name.clone());
            values.insert(name, value);
        }
    }
    requested
        .iter()
        .map(|&percent| label(percent))
        .chain(names)
        .filter_map(|name| values.remove(&name).map(|value| (name, value.clone())))
        .collect()
}

// serde_json::Value canonicalizes object keys. Serialize ordered entries directly at the wire boundary.
fn json_members<'a>(members: impl IntoIterator<Item = (&'a str, String)>) -> String {
    let encoded = members
        .into_iter()
        .map(|(key, value)| format!("{}:{value}", json!(key)))
        .collect::<Vec<_>>();
    format!("{{{}}}", encoded.join(","))
}

fn percentile_json(widget: &Value, requested: &[f64]) -> String {
    let entries = percentile_entries(&widget["percentiles"], requested);
    let ordered = if entries.is_empty() {
        "[]".to_owned()
    } else {
        json_members(entries.iter().map(|(key, value)| (key.as_str(), value.to_string())))
    };
    json_members(widget.as_object().unwrap().iter().map(|(key, value)| {
        (
            key.as_str(),
            if key == "percentiles" {
                ordered.clone()
            } else {
                value.to_string()
            },
        )
    }))
}

impl NumericSummary<'_> {
    pub fn aggregation(&self) -> Value {
        self.aggregation_scoped(&Scopes::default())
    }

    fn aggregation_scoped(&self, scopes: &Scopes) -> Value {
        let aggs = match self.kind {
            SummaryKind::Stats => json!({"stats":{"stats":{"field":self.field}}}),
            SummaryKind::Percentiles(p) => json!({"metric":{"percentiles":{"field":self.field,"percents":p}}}),
        };
        window(
            self.name,
            self.date_field,
            self.from,
            self.to,
            scopes.enter(self.date_field, self.field, aggs),
        )
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        self.extract_scoped(&Scopes::default(), aggregations)
    }

    fn extract_scoped(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        let bucket = scopes.read(self.date_field, self.field, &aggregations[aggregation_name(self.name)]);
        match self.kind {
            SummaryKind::Stats => {
                let stats = &bucket["stats"];
                let mut out = json!({"type":"stats","field":self.field,"count":stats["count"].as_u64().unwrap_or(0)});
                for key in ["min", "max", "avg", "sum"] {
                    out[key] = if stats[key].is_number() {
                        stats[key].clone()
                    } else {
                        Value::Null
                    };
                }
                out
            }
            SummaryKind::Percentiles(requested) => {
                let values: serde_json::Map<String, Value> = percentile_entries(&bucket["metric"]["values"], requested)
                    .into_iter()
                    .collect();
                let values = if values.is_empty() {
                    json!([])
                } else {
                    Value::Object(values)
                };
                json!({"type":"percentiles","field":self.field,"percentiles":values})
            }
        }
    }
}

/// Numeric buckets for a field. With a metric, return only populated buckets.
pub struct Histogram<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub field: &'a str,
    pub interval: std::num::NonZeroU64,
    pub metric: Option<Metric<'a>>,
}

impl Histogram<'_> {
    pub fn aggregation(&self) -> Value {
        self.aggregation_scoped(&Scopes::default())
    }

    fn aggregation_scoped(&self, scopes: &Scopes) -> Value {
        let mut buckets = json!({"histogram":{"field":self.field,"interval":self.interval.get(),"min_doc_count":1}});
        if let Some(metric) = self.metric {
            buckets["aggs"] = scopes.enter(self.field, metric.parts().1, json!({"metric":metric.aggregation()}));
        }
        window(
            self.name,
            self.date_field,
            self.from,
            self.to,
            scopes.enter(self.date_field, self.field, json!({"buckets":buckets})),
        )
    }

    pub fn extract(&self, aggregations: &Value) -> Result<Value, &'static str> {
        self.extract_scoped(&Scopes::default(), aggregations)
    }

    fn extract_scoped(&self, scopes: &Scopes, aggregations: &Value) -> Result<Value, &'static str> {
        let raw =
            &scopes.read(self.date_field, self.field, &aggregations[aggregation_name(self.name)])["buckets"]["buckets"];
        let buckets = match raw {
            Value::Null => &[][..],
            Value::Array(buckets) => buckets.as_slice(),
            _ => return Err("Expected histogram buckets to be an array"),
        };
        let interval = self.interval.get();
        if let Some(metric) = self.metric {
            let (metric_name, field) = metric.parts();
            let mut rows = Vec::new();
            let mut series = Vec::new();
            for bucket in buckets {
                let count = bucket["doc_count"].as_u64().unwrap_or(0);
                if count == 0 {
                    continue;
                }
                let key = &bucket["key"];
                let value = metric.value(&scopes.read(self.field, field, bucket)["metric"]);
                rows.push(json!({"key":key,"value":value,"count":count}));
                series.push(json!({"label":key,"value":value,"count":count}));
            }
            return Ok(json!({"type":"histogram_metric","field":field,"metric":metric_name,
                "bucket_field":self.field,"interval":interval,"series":series,"rows":rows}));
        }

        let mut rows = Vec::new();
        let mut last_step = None;
        let width = interval as f64;
        for bucket in buckets {
            let key = bucket["key"].as_f64().ok_or("Expected numeric histogram key")?;
            let step = (key / width).round();
            if let Some(previous) = last_step {
                let distance: f64 = step - previous;
                if distance <= 0. {
                    return Err("Expected ascending histogram keys");
                }
                if distance > (100_000 - rows.len()) as f64 {
                    return Err("Histogram exceeds 100,000 buckets. Use a larger interval.");
                }
                for n in 1..distance as usize {
                    rows.push(json!({"label":(previous+n as f64)*width,"count":0}));
                }
            }
            rows.push(json!({"label":bucket["key"],"count":bucket["doc_count"].as_u64().unwrap_or(0)}));
            last_step = Some(step);
        }
        Ok(json!({"type":"distribution","field":self.field,"interval":interval,"buckets":rows}))
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Interval<'a> {
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
    Fixed(&'a str),
}

impl<'a> Interval<'a> {
    fn parts(self) -> (&'static str, &'a str, &'a str) {
        let (value, label) = match self {
            Self::Minute => ("1m", "Minute"),
            Self::Hour => ("1h", "Hour"),
            Self::Day => ("1d", "Day"),
            Self::Week => ("1w", "Week"),
            Self::Month => ("1M", "Month"),
            Self::Quarter => ("1q", "Quarter"),
            Self::Year => ("1y", "Year"),
            Self::Fixed(value) => return ("fixed_interval", value, value),
        };
        ("calendar_interval", value, label)
    }
}

/// Compute a metric per time bucket, using a half-open date range.
pub struct Trend<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: chrono::DateTime<chrono::FixedOffset>,
    pub to: chrono::DateTime<chrono::FixedOffset>,
    pub metric: Metric<'a>,
    pub interval: Interval<'a>,
    pub time_zone: Option<&'a str>,
    pub min_doc_count: u64,
}

fn window_histogram(
    date_field: &str,
    from: chrono::DateTime<chrono::FixedOffset>,
    to: chrono::DateTime<chrono::FixedOffset>,
    interval: Interval<'_>,
    time_zone: Option<&str>,
    min_doc_count: u64,
) -> Value {
    let (kind, interval, _) = interval.parts();
    let date_script = "Instant from = Instant.parse(params.from);
Instant to = Instant.parse(params.to);
List dates = new ArrayList();
for (def date : doc[params.field]) {
    Instant time = date.toInstant();
    if (!time.isBefore(from) && time.isBefore(to)) {
    dates.add(time.toEpochMilli());
    }
}
return dates;";
    let first = from.timestamp_millis();
    let last = to.timestamp_millis() - i64::from(to.timestamp_subsec_nanos() % 1_000_000 == 0);
    let mut hist = json!({kind:interval,"min_doc_count":min_doc_count,
        "script":{"source":date_script,"params":{"field":date_field,"from":date_string(from),"to":date_string(to)}}
    });
    hist["extended_bounds"] = json!({"min":first, "max":last.max(first)});
    if let Some(zone) = time_zone {
        hist["time_zone"] = json!(zone);
    }
    hist
}

impl Trend<'_> {
    pub fn aggregation(&self) -> Value {
        self.aggregation_scoped(&Scopes::default())
    }

    fn aggregation_scoped(&self, scopes: &Scopes) -> Value {
        let from = date_string(self.from);
        let to = date_string(self.to);
        let hist = window_histogram(
            self.date_field,
            self.from,
            self.to,
            self.interval,
            self.time_zone,
            self.min_doc_count,
        );
        window(
            self.name,
            self.date_field,
            &from,
            &to,
            json!({"series":{
                "date_histogram":hist,"aggs":scopes.enter(self.date_field,self.metric.parts().1,json!({"metric":self.metric.aggregation()}))
            }}),
        )
    }

    pub fn cumulative_aggregation(&self) -> Value {
        self.cumulative_aggregation_scoped(&Scopes::default())
    }

    fn cumulative_aggregation_scoped(&self, scopes: &Scopes) -> Value {
        let mut aggregation = self.aggregation_scoped(scopes);
        let series = &mut aggregation[aggregation_name(self.name)]["aggs"]["series"];
        series["date_histogram"]["min_doc_count"] = json!(0);
        let path = match self.metric {
            Metric::CountDocumentsWith(_) => "metric>_count",
            Metric::Median(_) => "metric.50",
            _ => "metric",
        };
        series["aggs"]["cumulative"] = json!({"cumulative_sum":{"buckets_path":format!("{}{path}",scopes.path(self.date_field,self.metric.parts().1))}});
        aggregation
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        self.extract_scoped(&Scopes::default(), aggregations)
    }

    fn extract_scoped(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        self.series(scopes, aggregations, false)
    }

    pub fn extract_cumulative(&self, aggregations: &Value) -> Value {
        self.extract_cumulative_scoped(&Scopes::default(), aggregations)
    }

    fn extract_cumulative_scoped(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        self.series(scopes, aggregations, true)
    }

    fn series(&self, scopes: &Scopes, aggregations: &Value, cumulative: bool) -> Value {
        let (_, _, interval) = self.interval.parts();
        let (metric, field) = self.metric.parts();
        let buckets = aggregations[aggregation_name(self.name)]["series"]["buckets"].as_array();
        let series:Vec<_> = buckets.into_iter().flatten().map(|b|json!({
            "label":b["key_as_string"],"value":if cumulative { Metric::Sum("").value(&b["cumulative"]) } else { self.metric.value(&scopes.read(self.date_field,field,b)["metric"]) }
        })).collect();
        json!({"type":if cumulative { "cumulative" } else { "trend" },"metric":metric,"field":field,"interval":interval,"series":series})
    }
}

pub struct Funnel<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub steps: Vec<(&'a str, Value)>,
}

impl Funnel<'_> {
    pub fn aggregation(&self) -> Value {
        let mut steps = serde_json::Map::new();
        for (i, (_, query)) in self.steps.iter().enumerate() {
            steps.insert(format!("step_{i}"), json!({"filter":query}));
        }
        window(self.name, self.date_field, self.from, self.to, Value::Object(steps))
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        let scope = &aggregations[aggregation_name(self.name)];
        let first = scope["step_0"]["doc_count"].as_u64().unwrap_or(0);
        let mut previous = first;
        let mut rows = Vec::with_capacity(self.steps.len());
        for (i, (label, _)) in self.steps.iter().enumerate() {
            let count = scope[format!("step_{i}")]["doc_count"].as_u64().unwrap_or(0);
            let ratio = |base| (base != 0).then(|| count as f64 / base as f64);
            rows.push(json!({"label":label,"count":count,"conversion":ratio(first),"step_conversion":ratio(previous)}));
            previous = count;
        }
        json!({"type":"funnel","steps":rows})
    }
}

pub struct Geo<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub field: &'a str,
    pub precision: u8,
    pub size: Option<std::num::NonZeroU32>,
    pub metric: Metric<'a>,
}

impl Geo<'_> {
    pub fn aggregation(&self) -> Result<Value, &'static str> {
        self.aggregation_scoped(&Scopes::default())
    }

    fn aggregation_scoped(&self, scopes: &Scopes) -> Result<Value, &'static str> {
        if !(1..=12).contains(&self.precision) {
            return Err("Geohash precision must be between 1 and 12");
        }
        let mut grid = json!({"field":self.field,"precision":self.precision});
        if let Some(size) = self.size {
            grid["size"] = json!(size.get());
        }
        Ok(window(self.name,self.date_field,self.from,self.to,scopes.enter(self.date_field,self.field,json!({"grid":{
            "geohash_grid":grid,"aggs":scopes.enter(self.field,self.metric.parts().1,json!({"metric":self.metric.aggregation()}))
        }}))))
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        self.extract_scoped(&Scopes::default(), aggregations)
    }

    fn extract_scoped(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        let grid =
            &scopes.read(self.date_field, self.field, &aggregations[aggregation_name(self.name)])["grid"]["buckets"];
        let buckets:Vec<_> = grid.as_array().into_iter().flatten().map(|b|json!({
            "geohash":b["key"],"value":self.metric.value(&scopes.read(self.field,self.metric.parts().1,b)["metric"]),"count":b["doc_count"].as_u64().unwrap_or(0)
        })).collect();
        json!({"type":"geo","metric":self.metric.parts().0,"field":self.field,"precision":self.precision,"buckets":buckets})
    }
}

fn terms_key(bucket: &Value) -> Value {
    match bucket["key_as_string"].as_str() {
        Some("true") => json!(true),
        Some("false") => json!(false),
        Some(s) => json!(s),
        None => bucket["key"].clone(),
    }
}
