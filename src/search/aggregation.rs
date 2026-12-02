//! Named metric, bucket and pipeline aggregation definitions.
use chrono::{DateTime, FixedOffset, SecondsFormat};
use serde_json::{Map, Value, json};
#[derive(Clone, Debug)]
pub struct Aggregation {
    kind: String,
    options: Value,
    children: Map<String, Value>,
    metadata: Map<String, Value>,
}
impl Aggregation {
    pub fn new(kind: &str) -> Self {
        Self {
            kind: kind.into(),
            options: json!({}),
            children: Map::new(),
            metadata: Map::new(),
        }
    }
    pub fn field(kind: &str, field: &str) -> Self {
        Self::new(kind).option("field", json!(field))
    }
    pub fn option(mut self, key: &str, value: Value) -> Self {
        self.options[key] = value;
        self
    }
    pub fn meta(mut self, key: &str, value: Value) -> Self {
        self.metadata.insert(key.into(), value);
        self
    }
    pub fn child(mut self, name: &str, aggregation: Self) -> Self {
        self.children.insert(name.into(), aggregation.to_raw());
        self
    }
    pub fn terms(field: &str) -> Self {
        Self::field("terms", field)
    }
    pub fn multi_terms(fields: &[&str]) -> Self {
        Self::new("multi_terms").option(
            "terms",
            json!(fields.iter().map(|f| json!({"field":f})).collect::<Vec<_>>()),
        )
    }
    pub fn union_terms(fields: &[&str]) -> Self {
        const SCRIPT: &str = r#"def values = new HashSet();

for (def field : params.fields) {
    if (!doc.containsKey(field) || doc[field].size() == 0) {
        continue;
    }

    for (def value : doc[field]) {
        // Scripted terms stringify keys. Use the same key for 2 and 2.0 without rounding longs.
        if (value instanceof Double || value instanceof Float) {
            double decimal = value.doubleValue();
            if (decimal >= -9223372036854775808.0 && decimal < 9223372036854775808.0) {
                long integer = (long) decimal;
                if ((double) integer == decimal) {
                    values.add(integer);
                    continue;
                }
            }
        }
        values.add(value);
    }
}

return values;"#;
        Self::new("terms").option(
            "script",
            json!({"lang":"painless","source":SCRIPT,"params":{"fields":fields}}),
        )
    }
    pub fn auto_date_histogram(field: &str, buckets: usize, minimum_interval: &str) -> Self {
        Self::field("auto_date_histogram", field)
            .option("buckets", json!(buckets))
            .option("minimum_interval", json!(minimum_interval))
    }
    pub fn rare_terms(field: &str, max_doc_count: usize) -> Self {
        Self::field("rare_terms", field).option("max_doc_count", json!(max_doc_count))
    }
    pub fn scripted_metric(init: &str, map: &str, combine: &str, reduce: &str) -> Self {
        Self::new("scripted_metric")
            .option("init_script", json!(init))
            .option("map_script", json!(map))
            .option("combine_script", json!(combine))
            .option("reduce_script", json!(reduce))
    }
    pub fn composite(sources: Vec<Value>, size: usize, after: Option<Map<String, Value>>) -> Self {
        let mut agg = Self::new("composite")
            .option("sources", json!(sources))
            .option("size", json!(size));
        if let Some(after) = after {
            agg = agg.option("after", Value::Object(after));
        }
        agg
    }
    pub fn sort_bucket(path: &str, order: &str) -> Self {
        Self::new("bucket_sort").option("sort", json!({path:{"order":order}}))
    }
    pub fn date_bounds(self, min: DateTime<FixedOffset>, max: DateTime<FixedOffset>) -> Self {
        self.option(
            "extended_bounds",
            json!({"min":min.timestamp_millis(),"max":max.timestamp_millis()}),
        )
    }
    pub fn date_range_filter<K: AsRef<str>>(field: &str, bounds: impl IntoIterator<Item = (K, DateBound)>) -> Self {
        Self::range_filter(field, date_bounds(bounds))
    }
    pub fn term_filter(field: &str, value: Value) -> Self {
        Self::filter(super::query::term(field, value))
    }
    pub fn range_filter(field: &str, bounds: Map<String, Value>) -> Self {
        let bounds: Map<_, _> = bounds
            .into_iter()
            .map(|(op, value)| {
                let key = match op.as_str() {
                    ">=" => "gte",
                    ">" => "gt",
                    "<=" => "lte",
                    "<" => "lt",
                    _ => &op,
                };
                (key.to_owned(), value)
            })
            .collect();
        Self::filter(json!({"range":{field:bounds}}))
    }
    pub fn bucket_sort(sort: Vec<Value>, from: Option<usize>, size: Option<usize>) -> Self {
        let mut a = Self::new("bucket_sort").option("sort", json!(sort));
        if let Some(from) = from {
            a = a.option("from", json!(from));
        }
        if let Some(size) = size {
            a = a.option("size", json!(size));
        }
        a
    }
    pub fn filter(query: Value) -> Self {
        Self {
            options: query,
            ..Self::new("filter")
        }
    }
    pub fn nested(path: &str) -> Self {
        Self::new("nested").option("path", json!(path))
    }
    pub fn range(field: &str, bounds: impl IntoIterator<Item = (Option<Value>, Option<Value>)>) -> Self {
        let ranges = bounds
            .into_iter()
            .map(|(from, to)| {
                let mut b = json!({});
                if let Some(v) = from {
                    b["from"] = v;
                }
                if let Some(v) = to {
                    b["to"] = v;
                }
                b
            })
            .collect();
        Self::field("range", field).option("ranges", Value::Array(ranges))
    }
    pub fn date_histogram(field: &str, interval: Interval<'_>) -> Self {
        Self::date_histogram_interval(interval).option("field", json!(field))
    }

    /// Bucket documents by timestamps returned by a script.
    pub fn scripted_date_histogram(mut script: Value, interval: Interval<'_>) -> Self {
        for key in ["params", "options"] {
            if let Some(entries) = script.get_mut(key).and_then(Value::as_array_mut) {
                script[key] = Value::Object(
                    std::mem::take(entries)
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| (index.to_string(), value))
                        .collect(),
                );
            }
        }
        Self::date_histogram_interval(interval).option("script", script)
    }

    fn date_histogram_interval(interval: Interval<'_>) -> Self {
        let (key, value) = match interval {
            Interval::Calendar(s) => ("calendar_interval", s),
            Interval::Fixed(s) => ("fixed_interval", s),
        };
        Self::new("date_histogram")
            .option(key, json!(value))
            .option("min_doc_count", json!(0))
    }
    pub fn histogram(field: &str, interval: f64) -> Result<Self, String> {
        if !interval.is_finite() || interval <= 0. {
            return Err("Histogram interval must be a positive number.".into());
        }
        Ok(Self::field("histogram", field)
            .option("interval", json!(interval))
            .option("min_doc_count", json!(0)))
    }
    pub fn rate(field: Option<&str>, unit: Option<&str>) -> Self {
        let mut a = Self::new("rate");
        if let Some(f) = field {
            a = a.option("field", json!(f));
        }
        if let Some(u) = unit {
            a = a.option("unit", json!(u));
        }
        a
    }
    pub fn pipeline(kind: &str, buckets_path: Value) -> Self {
        Self::new(kind).option("buckets_path", buckets_path)
    }
    pub fn top_hits(size: usize, sort: Option<Vec<Value>>, source: Option<Value>) -> Self {
        let mut hits = Self::new("top_hits").option("size", json!(size));
        if let Some(sort) = sort {
            hits = hits.option("sort", json!(sort));
        }
        if let Some(source) = source {
            hits = hits.option("_source", source);
        }
        hits
    }
    pub fn to_raw(&self) -> Value {
        let mut b = json!({&self.kind:self.options});
        if !self.metadata.is_empty() {
            b["meta"] = json!(self.metadata);
        }
        if !self.children.is_empty() {
            b["aggs"] = json!(self.children);
        }
        b
    }
}
#[derive(Clone, Copy, Debug)]
pub enum Interval<'a> {
    Fixed(&'a str),
    Calendar(&'a str),
}

pub enum DateBound {
    Date(DateTime<FixedOffset>),
    EpochMillis(i64),
    Formatted { value: String, format: String },
}

pub(super) fn date_bounds<K: AsRef<str>>(bounds: impl IntoIterator<Item = (K, DateBound)>) -> Map<String, Value> {
    let mut options = Map::new();
    let mut formats = Vec::new();
    let mut numeric = false;
    for (op, bound) in bounds {
        let value = match bound {
            DateBound::Date(date) => {
                let value = date_string(date);
                let format = date_format(&value);
                if !formats.iter().any(|entry| entry == format) {
                    formats.push(format.to_owned());
                }
                json!(value)
            }
            DateBound::EpochMillis(ms) => {
                numeric = true;
                json!(ms)
            }
            DateBound::Formatted { value, format } => {
                for part in format.rsplit("||") {
                    if !formats.iter().any(|entry| entry == part) {
                        formats.insert(0, part.to_owned());
                    }
                }
                json!(value)
            }
        };
        options.insert(op.as_ref().into(), value);
    }
    if !formats.is_empty() {
        if numeric && !formats.iter().any(|entry| entry == "epoch_millis") {
            formats.insert(0, "epoch_millis".to_owned());
        }
        options.insert("format".into(), json!(formats.join("||")));
    }
    options
}

pub(crate) fn date_format(bound: &str) -> &'static str {
    let expanded = bound.starts_with(['+', '-']) && bound[1..].split('-').next().is_some_and(|year| year.len() > 4);
    if !expanded {
        return "strict_date_optional_time_nanos";
    }
    if bound
        .split_once('.')
        .is_some_and(|(_, fraction)| fraction.bytes().take_while(u8::is_ascii_digit).count() == 9)
    {
        "uuuu-MM-dd'T'HH:mm:ss.SSSSSSSSSXXX"
    } else {
        "uuuu-MM-dd'T'HH:mm:ss.SSSSSSXXX"
    }
}

pub(crate) fn date_string(date: DateTime<FixedOffset>) -> String {
    let precision = if date.timestamp_subsec_nanos().is_multiple_of(1000) {
        SecondsFormat::Micros
    } else {
        SecondsFormat::Nanos
    };
    // RFC 3339 offsets have minute precision. Preserve the instant for historical zones.
    let offset = date.offset().local_minus_utc();
    if offset % 60 != 0 || offset.abs() > 18 * 3600 {
        return date.to_utc().to_rfc3339_opts(precision, false);
    }
    date.to_rfc3339_opts(precision, false)
}
