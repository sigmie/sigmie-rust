use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write},
};

use chrono::NaiveDate;
use ring::digest::{SHA256, digest};
use serde_json::{Map, Value, value::RawValue};

/// A validated analytics argument map with canonical values and a stable fingerprint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnalyticsRequest {
    // Keep PHP's canonical strings for export and fingerprinting.
    arguments: Map<String, Value>,
    pub(super) metric: MetricKind,
    pub(super) steps: Vec<FunnelStep>,
    pub(super) metrics: Vec<GroupedMetricSpec>,
    pub(super) bucket_aliases: Vec<BucketAlias>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MetricKind {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Unique,
    Median,
}

impl MetricKind {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "count" => Self::Count,
            "sum" => Self::Sum,
            "avg" => Self::Avg,
            "min" => Self::Min,
            "max" => Self::Max,
            "unique" => Self::Unique,
            "median" => Self::Median,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FunnelStep {
    pub(super) label: String,
    pub(super) filter: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GroupedMetricSpec {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) kind: MetricKind,
    pub(super) field: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct BucketAlias {
    pub(super) label: String,
    pub(super) values: Vec<Value>,
}

/// The request argument or widget constraint that rejected the input.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnalyticsRequestError(String);

impl fmt::Display for AnalyticsRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AnalyticsRequestError {}

impl AnalyticsRequest {
    pub const INTERVAL_PATTERN: &str = "^(minute|hour|day|week|month|quarter|year|0*[1-9][0-9]*(ms|s|m|h|d))$";

    pub const WIDGETS: &[&str] = &[
        "kpi",
        "kpi_delta",
        "trend",
        "cumulative",
        "grouped_trend",
        "breakdown",
        "multi_breakdown",
        "union_breakdown",
        "distribution",
        "histogram_metric",
        "grouped_metrics",
        "percentiles",
        "stats",
        "table",
        "funnel",
        "heatmap",
        "retention",
        "geo",
    ];

    pub const KEYS: &[&str] = &[
        "widget",
        "date_field",
        "metric",
        "field",
        "bucket_field",
        "metrics",
        "sort_metric",
        "min_count",
        "min_doc_count",
        "interval",
        "group_by",
        "group_by_fields",
        "limit",
        "bucket_size",
        "percents",
        "fields",
        "sort",
        "steps",
        "row_field",
        "col_field",
        "cohort_field",
        "id_field",
        "precision",
        "range",
        "timezone_offset",
        "from",
        "to",
        "filters",
        "bucket_aliases",
        "bucket_aliases_only",
        "include_hits",
        "hit_filters",
        "hit_fields",
        "hit_sort",
        "hit_limit",
    ];

    /// Accepts a JSON object map or its unique key-value pairs in input order.
    /// Structured values accept native JSON lists or strings containing JSON lists.
    pub fn from_array(
        request: impl IntoIterator<Item = (String, Value)>,
    ) -> std::result::Result<Self, AnalyticsRequestError> {
        let request: Vec<_> = request.into_iter().collect();
        let unknown: Vec<_> = request
            .iter()
            .map(|(key, _)| key.as_str())
            .filter(|key| !Self::KEYS.contains(key))
            .collect();
        if !unknown.is_empty() {
            return Err(error(format!("Unknown analytics arguments: {}.", unknown.join(", "))));
        }

        let mut arguments = BTreeMap::new();
        for (key, value) in request {
            if let Some(value) = normalize(&key, value)? {
                arguments.insert(key, value);
            }
        }
        if arguments.contains_key("range") {
            arguments.remove("from");
            arguments.remove("to");
        }
        validated_request(arguments)
    }

    /// The canonical request, with alphabetically ordered keys and string or integer values.
    pub fn to_array(&self) -> &Map<String, Value> {
        &self.arguments
    }

    /// The lowercase SHA-256 of the canonical request encoded with PHP JSON defaults.
    pub fn fingerprint(&self) -> String {
        let mut encoded = String::new();
        write_object(&mut encoded, &self.arguments);
        let mut fingerprint = String::with_capacity(64);
        for byte in digest(&SHA256, encoded.as_bytes()).as_ref() {
            write!(fingerprint, "{byte:02x}").expect("writing to a String cannot fail");
        }
        fingerprint
    }
}

enum Argument {
    Text(String),
    Integer(i64),
    List(Vec<Value>),
}

type Arguments = BTreeMap<String, Argument>;
type Result<T> = std::result::Result<T, AnalyticsRequestError>;

fn error(message: impl Into<String>) -> AnalyticsRequestError {
    AnalyticsRequestError(message.into())
}

fn argument_error(key: &str, detail: &str) -> AnalyticsRequestError {
    error(format!("Analytics argument [{key}] {detail}."))
}

fn normalize(key: &str, value: Value) -> Result<Option<Argument>> {
    if value.is_null() || value.as_str() == Some("") {
        return Ok(None);
    }

    let argument = match key {
        "min_count"
        | "min_doc_count"
        | "limit"
        | "bucket_size"
        | "precision"
        | "timezone_offset"
        | "include_hits"
        | "hit_limit"
        | "bucket_aliases_only" => {
            let integer = if matches!(key, "include_hits" | "bucket_aliases_only") && value.is_boolean() {
                value.as_bool().map(i64::from)
            } else {
                integer(&value)
            };
            Argument::Integer(integer.ok_or_else(|| argument_error(key, "must be an integer"))?)
        }
        "metrics" | "steps" | "bucket_aliases" => Argument::List(json_list(key, value)?),
        "group_by_fields" | "percents" | "fields" | "hit_fields" => Argument::Text(csv(key, value)?),
        _ => {
            let value = scalar(&value, false).ok_or_else(|| argument_error(key, "must be scalar"))?;
            let value = trim(&value);
            if value.is_empty() {
                return Ok(None);
            }
            if matches!(key, "from" | "to") && !iso_date(value) {
                return Err(argument_error(key, "must be a valid ISO 8601 date"));
            }
            Argument::Text(
                if key == "interval" && value.bytes().all(|byte| byte.is_ascii_alphabetic()) {
                    value.to_ascii_lowercase()
                } else {
                    value.to_owned()
                },
            )
        }
    };
    Ok(Some(argument))
}

pub(super) fn integer(value: &Value) -> Option<i64> {
    if let Some(value) = value.as_str().map(trim) {
        let digits = value.strip_prefix('-').unwrap_or(value);
        if digits == "0" || (!digits.starts_with('0') && digits.bytes().all(|byte| byte.is_ascii_digit())) {
            return value.parse().ok();
        }
        return None;
    }
    value.as_i64().or_else(|| {
        let number = value.as_f64()?;
        (number.fract() == 0.0 && number >= i64::MIN as f64 && number < i64::MAX as f64).then_some(number as i64)
    })
}

pub(super) fn trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0b'])
}

fn trim_csv(value: &str) -> &str {
    value.trim_matches(|character: char| character.is_whitespace() || character == '\0')
}

fn scalar(value: &Value, full_precision: bool) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Bool(value) => Some(if *value { "1".into() } else { String::new() }),
        Value::Number(value) => value
            .as_i64()
            .map(|number| number.to_string())
            .or_else(|| value.as_f64().map(|number| php_float(number, full_precision))),
        _ => None,
    }
}

fn csv(key: &str, value: Value) -> Result<String> {
    let values = match value {
        Value::Array(values) => values,
        Value::Object(_) => return Err(argument_error(key, "must be a list")),
        Value::String(value) => return Ok(csv_values(&value).collect::<Vec<_>>().join(",")),
        value => vec![value],
    };

    let values = values
        .iter()
        .map(|value| scalar(value, true).ok_or_else(|| argument_error(key, "must contain only scalar values")))
        .collect::<Result<Vec<_>>>()?;
    Ok(values
        .iter()
        .map(|value| trim_csv(value))
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(","))
}

pub(super) fn csv_values(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(trim_csv).filter(|value| !value.is_empty())
}

fn json_list_error(key: &str) -> AnalyticsRequestError {
    let message = match key {
        "steps" => "Analytics funnel steps must be a JSON array.",
        "metrics" => "Analytics grouped_metrics metrics must be a JSON array.",
        _ => "Analytics bucket_aliases must be a JSON array.",
    };
    error(message)
}

fn json_list(key: &str, value: Value) -> Result<Vec<Value>> {
    match value {
        Value::Array(values) => Ok(values.into_iter().map(canonical_native).collect()),
        Value::String(value) => {
            let values: Vec<Box<RawValue>> = serde_json::from_str(trim(&value)).map_err(|_| json_list_error(key))?;
            values.iter().map(|value| canonical_raw(key, value, 1)).collect()
        }
        _ => Err(json_list_error(key)),
    }
}

fn canonical_native(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(canonical_native).collect()),
        Value::Object(object) => canonical_object(
            object
                .into_iter()
                .map(|(key, value)| (key, canonical_native(value)))
                .collect(),
        ),
        value => value,
    }
}

fn canonical_raw(key: &str, value: &RawValue, depth: usize) -> Result<Value> {
    let raw = value.get();
    match raw.as_bytes().first() {
        Some(b'[') if depth < 511 => {
            let items: Vec<Box<RawValue>> = serde_json::from_str(raw).map_err(|_| json_list_error(key))?;
            Ok(Value::Array(
                items
                    .iter()
                    .map(|item| canonical_raw(key, item, depth + 1))
                    .collect::<Result<_>>()?,
            ))
        }
        // PHP casts objects directly inside a decoded list to associative arrays.
        Some(b'{') if depth == 1 => {
            let members: BTreeMap<String, Box<RawValue>> =
                serde_json::from_str(raw).map_err(|_| json_list_error(key))?;
            let object = members
                .into_iter()
                .map(|(name, value)| Ok((name, canonical_raw(key, &value, depth + 1)?)))
                .collect::<Result<_>>()?;
            Ok(canonical_object(object))
        }
        Some(b'{') => Err(argument_error(key, "contains an unsupported value")),
        // JSON_BIGINT_AS_STRING keeps the original digits outside the signed 64-bit range.
        Some(b'-' | b'0'..=b'9') if !raw.contains(['.', 'e', 'E']) => Ok(raw
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(raw.to_owned()))),
        Some(b'-' | b'0'..=b'9') => raw
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(Value::from)
            .ok_or_else(|| argument_error(key, "must contain only finite numbers")),
        _ => serde_json::from_str(raw).map_err(|_| json_list_error(key)),
    }
}

fn canonical_object(mut object: Map<String, Value>) -> Value {
    // PHP encodes an array with consecutive integer keys as a JSON list.
    if (0..object.len()).all(|index| object.contains_key(&index.to_string())) {
        return Value::Array(
            (0..object.len())
                .map(|index| object.remove(&index.to_string()).expect("all list indices exist"))
                .collect(),
        );
    }
    object.sort_keys();
    Value::Object(object)
}

fn text<'a>(arguments: &'a Arguments, key: &str) -> &'a str {
    match arguments.get(key) {
        Some(Argument::Text(value)) => value,
        _ => "",
    }
}

fn list<'a>(arguments: &'a Arguments, key: &str) -> Option<&'a [Value]> {
    match arguments.get(key) {
        Some(Argument::List(value)) => Some(value),
        _ => None,
    }
}

fn number(arguments: &Arguments, key: &str) -> Option<i64> {
    match arguments.get(key) {
        Some(Argument::Integer(value)) => Some(*value),
        _ => None,
    }
}

fn required(arguments: &Arguments, key: &str) -> Result<()> {
    match arguments.get(key) {
        None => Err(argument_error(key, "is required")),
        Some(Argument::Text(value)) if trim(value).is_empty() => Err(argument_error(key, "is required")),
        _ => Ok(()),
    }
}

fn validate_metric(arguments: &Arguments) -> Result<MetricKind> {
    required(arguments, "metric")?;
    let name = text(arguments, "metric");
    let metric = MetricKind::from_name(name).ok_or_else(|| error(format!("Unsupported analytics metric [{name}].")))?;
    if metric != MetricKind::Count {
        required(arguments, "field")?;
    }
    Ok(metric)
}

fn validated_request(normalized: Arguments) -> Result<AnalyticsRequest> {
    let arguments = &normalized;
    required(arguments, "widget")?;
    let widget = text(arguments, "widget");
    if !AnalyticsRequest::WIDGETS.contains(&widget) {
        return Err(error(format!("Unsupported analytics widget [{widget}].")));
    }

    required(arguments, "date_field")?;
    let mut metric = MetricKind::Count;
    if matches!(
        widget,
        "kpi"
            | "kpi_delta"
            | "trend"
            | "cumulative"
            | "grouped_trend"
            | "breakdown"
            | "multi_breakdown"
            | "union_breakdown"
            | "histogram_metric"
    ) {
        metric = validate_metric(arguments)?;
    }

    if widget == "funnel" && !arguments.contains_key("steps") {
        return Err(error("The funnel widget requires steps."));
    }
    if widget == "grouped_metrics" && !arguments.contains_key("metrics") {
        return Err(error("The grouped_metrics widget requires metrics."));
    }

    let fields: &[&str] = match widget {
        "grouped_trend" | "breakdown" | "grouped_metrics" => &["group_by"],
        "multi_breakdown" | "union_breakdown" => &["group_by_fields"],
        "distribution" => &["field", "bucket_size"],
        "percentiles" | "stats" | "geo" => &["field"],
        "histogram_metric" => &["bucket_field", "bucket_size"],
        "heatmap" => &["row_field", "col_field"],
        "retention" => &["cohort_field", "id_field"],
        _ => &[],
    };
    for key in fields {
        required(arguments, key)?;
    }
    if widget == "heatmap" && arguments.contains_key("metric") {
        metric = validate_metric(arguments)?;
    }

    let interval = text(arguments, "interval");
    if !interval.is_empty() && !valid_interval(interval) {
        return Err(error(format!("Unsupported analytics interval [{interval}].")));
    }

    validate_csv(arguments, widget)?;
    let steps = list(arguments, "steps")
        .map(validate_steps)
        .transpose()?
        .unwrap_or_default();
    let metrics = list(arguments, "metrics")
        .map(|metrics| validate_metrics(metrics, text(arguments, "sort_metric")))
        .transpose()?
        .unwrap_or_default();
    let bucket_aliases = list(arguments, "bucket_aliases")
        .map(validate_aliases)
        .transpose()?
        .unwrap_or_default();
    if number(arguments, "bucket_aliases_only") == Some(1) && widget != "grouped_metrics" {
        return Err(error(
            "Analytics bucket_aliases_only is supported only by grouped_metrics.",
        ));
    }

    let range = text(arguments, "range");
    if !range.is_empty() && !valid_period(range) {
        return Err(error(format!("Unsupported analytics range [{range}].")));
    }

    for (key, min, max) in [
        ("limit", 1, 100),
        ("hit_limit", 1, 100),
        ("precision", 1, 12),
        ("timezone_offset", -840, 840),
        ("include_hits", 0, 1),
        ("bucket_aliases_only", 0, 1),
    ] {
        if number(arguments, key).is_some_and(|value| !(min..=max).contains(&value)) {
            return Err(argument_error(key, &format!("must be between {min} and {max}")));
        }
    }
    for (key, min, detail) in [
        ("bucket_size", 1, "must be at least 1"),
        ("min_count", 0, "cannot be negative"),
        ("min_doc_count", 0, "cannot be negative"),
    ] {
        if number(arguments, key).is_some_and(|value| value < min) {
            return Err(error(format!("Analytics {key} {detail}.")));
        }
    }
    let arguments = normalized
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                Argument::Text(value) => Value::String(value),
                Argument::Integer(value) => Value::from(value),
                Argument::List(items) => Value::String(php_json(&Value::Array(items))),
            };
            (key, value)
        })
        .collect();
    Ok(AnalyticsRequest {
        arguments,
        metric,
        steps,
        metrics,
        bucket_aliases,
    })
}

fn validate_csv(arguments: &Arguments, widget: &str) -> Result<()> {
    if arguments.contains_key("group_by_fields") {
        let fields: Vec<_> = csv_values(text(arguments, "group_by_fields")).collect();
        if fields.len() < 2 {
            return Err(error(format!(
                "The {widget} widget requires at least two group_by_fields."
            )));
        }
        if widget == "union_breakdown" && fields.iter().all(|field| field == &fields[0]) {
            return Err(error(
                "The union_breakdown widget requires at least two distinct group_by_fields.",
            ));
        }
    }

    for percent in csv_values(text(arguments, "percents")) {
        if !percent.parse::<f64>().is_ok_and(|value| (0.0..=100.0).contains(&value)) {
            return Err(error(format!(
                "Analytics percentile [{percent}] must be a finite number between 0 and 100."
            )));
        }
    }

    Ok(())
}

fn checked_object<'a>(
    value: &'a Value,
    keys: &[&str],
    name: &str,
    object_error: &str,
) -> Result<&'a Map<String, Value>> {
    let object = value.as_object().ok_or_else(|| error(object_error))?;
    let unknown: Vec<_> = object
        .keys()
        .map(String::as_str)
        .filter(|key| !keys.contains(key))
        .collect();
    if !unknown.is_empty() {
        return Err(error(format!("Unknown {name} keys: {}.", unknown.join(", "))));
    }
    Ok(object)
}

fn member_text<'a>(object: &'a Map<String, Value>, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).map_or("", trim)
}

fn validate_steps(steps: &[Value]) -> Result<Vec<FunnelStep>> {
    if steps.is_empty() {
        return Err(error("The funnel widget requires at least one step."));
    }
    let mut labels = BTreeSet::new();
    let mut validated = Vec::with_capacity(steps.len());
    for step in steps {
        let step = checked_object(
            step,
            &["label", "filter"],
            "funnel step",
            "Each funnel step must be an object with label and filter.",
        )?;
        let label = member_text(step, "label");
        let filter = member_text(step, "filter");
        if label.is_empty() || filter.is_empty() {
            return Err(error("Each funnel step needs a non-empty label and filter."));
        }
        if !labels.insert(label) {
            return Err(error(format!("Duplicate funnel step label [{label}].")));
        }
        validated.push(FunnelStep {
            label: label.to_owned(),
            filter: filter.to_owned(),
        });
    }
    Ok(validated)
}

fn validate_metrics(metrics: &[Value], sort_metric: &str) -> Result<Vec<GroupedMetricSpec>> {
    if metrics.is_empty() {
        return Err(error("The grouped_metrics widget requires at least one metric."));
    }
    let mut keys = BTreeSet::new();
    let mut has_count = false;
    let mut validated = Vec::with_capacity(metrics.len());
    for metric in metrics {
        let metric = checked_object(
            metric,
            &["key", "label", "metric", "field"],
            "grouped_metrics metric",
            "Each grouped_metrics metric must be an object.",
        )?;
        for member in ["field", "label"] {
            if metric
                .get(member)
                .is_some_and(|value| !value.is_null() && !value.is_string())
            {
                return Err(error(format!("Each grouped_metrics metric {member} must be a string.")));
            }
        }
        let key = member_text(metric, "key");
        let kind = MetricKind::from_name(member_text(metric, "metric"));
        let Some(kind) = kind.filter(|_| !key.is_empty()) else {
            return Err(error("Each grouped_metrics metric needs a key and valid metric."));
        };
        let field = member_text(metric, "field");
        if kind != MetricKind::Count && field.is_empty() {
            return Err(error("Each non-count grouped_metrics metric needs a field."));
        }
        if !keys.insert(key) {
            return Err(error(format!("Duplicate grouped_metrics metric key [{key}].")));
        }
        has_count |= kind == MetricKind::Count;
        let label = member_text(metric, "label");
        validated.push(GroupedMetricSpec {
            key: key.to_owned(),
            label: if label.is_empty() { key } else { label }.to_owned(),
            kind,
            field: field.to_owned(),
        });
    }
    if !(sort_metric.is_empty() || keys.contains(sort_metric) || (sort_metric == "count" && has_count)) {
        return Err(error(format!("Unknown grouped_metrics sort_metric [{sort_metric}].")));
    }
    Ok(validated)
}

fn validate_aliases(aliases: &[Value]) -> Result<Vec<BucketAlias>> {
    let mut labels = BTreeSet::new();
    let mut validated = Vec::with_capacity(aliases.len());
    for alias in aliases {
        let alias = checked_object(
            alias,
            &["label", "values"],
            "bucket_aliases item",
            "Each bucket_aliases item must be an object with label and values.",
        )?;
        let label = member_text(alias, "label");
        let values = alias
            .get("values")
            .and_then(Value::as_array)
            .filter(|values| !values.is_empty() && !label.is_empty())
            .ok_or_else(|| error("Each bucket_aliases item needs a non-empty label and values array."))?;
        let values = values.iter().map(alias_value).collect::<Result<_>>()?;
        if !labels.insert(label) {
            return Err(error(format!("Duplicate bucket_aliases label [{label}].")));
        }
        validated.push(BucketAlias {
            label: label.to_owned(),
            values,
        });
    }
    Ok(validated)
}

fn alias_value(value: &Value) -> Result<Value> {
    match value {
        Value::Bool(_) | Value::String(_) => Ok(value.clone()),
        Value::Number(number) if number.is_i64() => Ok(value.clone()),
        Value::Number(number) => {
            let number = number.as_f64().expect("JSON numbers are finite");
            // PHP decodes integral literals in the canonical JSON as integers, including -0.
            let integer = php_float(number, true).parse::<i64>();
            Ok(integer.map_or_else(|_| Value::from(number), Value::from))
        }
        _ => Err(error("Each bucket_aliases value must be a scalar.")),
    }
}

pub(super) fn valid_period(range: &str) -> bool {
    matches!(
        range,
        "today"
            | "yesterday"
            | "this_week"
            | "last_week"
            | "this_month"
            | "last_month"
            | "this_quarter"
            | "last_quarter"
            | "this_year"
            | "last_year"
            | "last_7_days"
            | "last_30_days"
            | "last_90_days"
    )
}

fn valid_interval(value: &str) -> bool {
    if matches!(value, "minute" | "hour" | "day" | "week" | "month" | "quarter" | "year") {
        return true;
    }
    let digits = value.trim_end_matches(|character: char| character.is_ascii_lowercase());
    matches!(&value[digits.len()..], "ms" | "s" | "m" | "h" | "d")
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && digits.bytes().any(|byte| byte != b'0')
}

fn decimal(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0, |value, byte| {
        byte.is_ascii_digit().then(|| value * 10 + u32::from(byte - b'0'))
    })
}

pub(super) fn iso_date(value: &str) -> bool {
    fn parse(value: &[u8]) -> Option<()> {
        let ([y1, y2, y3, y4, b'-', m1, m2, b'-', d1, d2], rest) = value.split_at_checked(10)? else {
            return None;
        };
        let year = decimal(&[*y1, *y2, *y3, *y4])? as i32;
        let month = decimal(&[*m1, *m2])?;
        let day = decimal(&[*d1, *d2])?;
        let date = NaiveDate::from_ymd_opt(year, month, day)?;
        if rest.is_empty() {
            return Some(());
        }
        let [b'T', h1, h2, b':', m1, m2, b':', s1, s2, zone @ ..] = rest else {
            return None;
        };
        let hour = decimal(&[*h1, *h2])?;
        let minute = decimal(&[*m1, *m2])?;
        let second = decimal(&[*s1, *s2])?;
        date.and_hms_opt(hour, minute, second)?;

        let zone = if let [b'.', fraction @ ..] = zone {
            let length = fraction.iter().take_while(|byte| byte.is_ascii_digit()).count();
            if !(1..=9).contains(&length) {
                return None;
            }
            &fraction[length..]
        } else {
            zone
        };
        match zone {
            [b'Z'] => Some(()),
            [b'+' | b'-', h1, h2, b':', m1, m2] => {
                let hours = decimal(&[*h1, *h2])?;
                let minutes = decimal(&[*m1, *m2])?;
                (minutes < 60 && hours * 60 + minutes <= 18 * 60).then_some(())
            }
            _ => None,
        }
    }
    parse(value.as_bytes()).is_some()
}

pub(super) fn php_json(value: &Value) -> String {
    let mut encoded = String::new();
    write_json(&mut encoded, value);
    encoded
}

fn write_json(encoded: &mut String, value: &Value) {
    match value {
        Value::String(value) => write_string(encoded, value),
        Value::Number(_) => encoded.push_str(&scalar(value, true).expect("JSON numbers are finite")),
        Value::Array(values) => {
            encoded.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    encoded.push(',');
                }
                write_json(encoded, value);
            }
            encoded.push(']');
        }
        Value::Object(value) => write_object(encoded, value),
        Value::Bool(true) => encoded.push_str("true"),
        Value::Bool(false) => encoded.push_str("false"),
        Value::Null => encoded.push_str("null"),
    }
}

fn write_object(encoded: &mut String, object: &Map<String, Value>) {
    encoded.push('{');
    for (index, (key, value)) in object.iter().enumerate() {
        if index > 0 {
            encoded.push(',');
        }
        write_string(encoded, key);
        encoded.push(':');
        write_json(encoded, value);
    }
    encoded.push('}');
}

fn write_string(encoded: &mut String, value: &str) {
    encoded.push('"');
    for unit in value.encode_utf16() {
        match unit {
            0x22 => encoded.push_str("\\\""),
            0x5c => encoded.push_str("\\\\"),
            0x2f => encoded.push_str("\\/"),
            0x08 => encoded.push_str("\\b"),
            0x0c => encoded.push_str("\\f"),
            0x0a => encoded.push_str("\\n"),
            0x0d => encoded.push_str("\\r"),
            0x09 => encoded.push_str("\\t"),
            0x20..=0x7f => encoded.push(unit as u8 as char),
            _ => write!(encoded, "\\u{unit:04x}").expect("writing to a String cannot fail"),
        }
    }
    encoded.push('"');
}

fn php_float(value: f64, full_precision: bool) -> String {
    let decimal = if full_precision {
        // PHP and serde_json round shortest decimal ties to even.
        Value::from(value).to_string()
    } else {
        format!("{value:.13e}")
    };
    let (mantissa, exponent) = decimal
        .split_once('e')
        .map_or((decimal.as_str(), 0), |(mantissa, exponent)| {
            let exponent = exponent.parse::<i32>().expect("finite float has an integer exponent");
            (mantissa, exponent)
        });
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let unsigned = mantissa.trim_start_matches('-');
    let point = unsigned.find('.').unwrap_or(unsigned.len()) as i32;
    let digits = unsigned.replace('.', "");
    let significant = digits.trim_start_matches('0');
    let point = point + exponent - (digits.len() - significant.len()) as i32;
    let digits = significant.trim_end_matches('0');
    if digits.is_empty() {
        return format!("{sign}0");
    }

    let exponent = point - 1;
    let last_fixed = if full_precision { 16 } else { 13 };
    if !(-4..=last_fixed).contains(&exponent) {
        let mark = if full_precision { 'e' } else { 'E' };
        let fraction = if digits.len() == 1 { "0" } else { &digits[1..] };
        return format!("{sign}{}.{fraction}{mark}{exponent:+}", &digits[..1]);
    }

    if point <= 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-point) as usize));
    }
    let split = point as usize;
    if split >= digits.len() {
        return format!("{sign}{digits}{}", "0".repeat(split - digits.len()));
    }
    format!("{sign}{}.{}", &digits[..split], &digits[split..])
}
