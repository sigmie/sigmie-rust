//! Named metric, bucket and pipeline aggregation definitions.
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
            json!(
                fields
                    .iter()
                    .map(|f| json!({"field":f}))
                    .collect::<Vec<_>>()
            ),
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
    pub fn term_filter(field: &str, value: Value) -> Self {
        Self::filter(super::query::term(field, value))
    }
    pub fn range_filter(field: &str, bounds: Map<String, Value>) -> Self {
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
    pub fn range(
        field: &str,
        bounds: impl IntoIterator<Item = (Option<Value>, Option<Value>)>,
    ) -> Self {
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
        let (key, value) = match interval {
            Interval::Calendar(s) => ("calendar_interval", s),
            Interval::Fixed(s) => ("fixed_interval", s),
        };
        Self::field("date_histogram", field)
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
