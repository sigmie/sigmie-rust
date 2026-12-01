use std::num::NonZeroU32;
use std::time::SystemTime;

use chrono::{DateTime, Duration, FixedOffset, Months, NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};

use super::request::csv_values;
use super::*;
use crate::{
    SigmieIndex,
    engine::{Error, SourceFilter},
    search::{Properties, aggregation::date_string, parse_filter, parse_sort},
};

fn invalid(s: impl Into<String>) -> Error {
    Error::Validation(s.into())
}
fn parse(props: &Properties, input: &str) -> Result<Value, Error> {
    parse_filter(props, input)
        .and_then(|p| p.strict())
        .map_err(invalid)
}
fn calendar_day(props: &Properties, field: &str) -> bool {
    props
        .resolve(field)
        .is_some_and(|(f, _)| f.mapping["meta"]["type"] == "date")
}
fn term_field(props: &Properties, name: &str) -> String {
    props
        .resolve(name)
        .and_then(|(f, _)| f.exact_name(name))
        .unwrap_or_else(|| name.into())
}
fn measure<'a>(
    ty: &str,
    field: &'a str,
    resolved: &'a str,
    date: &'a str,
    props: &Properties,
) -> Metric<'a> {
    match ty {
        "sum" => Metric::Sum(resolved),
        "avg" => Metric::Avg(resolved),
        "min" => Metric::Min(resolved),
        "max" => Metric::Max(resolved),
        "median" => Metric::Median(resolved),
        "unique" => Metric::Unique(resolved),
        _ if field.is_empty() => Metric::CountDocumentsWith(date),
        _ if props.resolve(field).is_some_and(|(f, _)| f.ty() == "text") => {
            Metric::CountDocumentsWith(field)
        }
        _ => Metric::CountValues(field),
    }
}
fn interval(value: &str) -> Interval<'_> {
    match value {
        "minute" => Interval::Minute,
        "hour" => Interval::Hour,
        "" | "day" => Interval::Day,
        "week" => Interval::Week,
        "month" => Interval::Month,
        "quarter" => Interval::Quarter,
        "year" => Interval::Year,
        s => Interval::Fixed(s),
    }
}
fn parse_date(value: &str, offset: FixedOffset) -> Result<DateTime<FixedOffset>, Error> {
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Ok(offset
            .from_local_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
            .unwrap());
    }
    DateTime::parse_from_rfc3339(value).map_err(|e| invalid(e.to_string()))
}
fn period(value: &str) -> Period {
    match value {
        "today" => Period::Today,
        "yesterday" => Period::Yesterday,
        "this_week" => Period::ThisWeek,
        "last_week" => Period::LastWeek,
        "this_month" => Period::ThisMonth,
        "last_month" => Period::LastMonth,
        "this_quarter" => Period::ThisQuarter,
        "last_quarter" => Period::LastQuarter,
        "this_year" => Period::ThisYear,
        "last_year" => Period::LastYear,
        "last_7_days" => Period::Last7Days,
        "last_90_days" => Period::Last90Days,
        _ => Period::Last30Days,
    }
}
fn bounds(
    args: &serde_json::Map<String, Value>,
    offset: FixedOffset,
) -> Result<(DateTime<FixedOffset>, DateTime<FixedOffset>), Error> {
    let now = DateTime::<Utc>::from(SystemTime::now()).with_timezone(&offset);
    if let Some(range) = args.get("range").and_then(Value::as_str) {
        let local = chrono_tz::UTC.from_utc_datetime(&now.naive_local());
        let (from, to) = period(range)
            .resolve(local)
            .ok_or_else(|| invalid("Invalid analytics period."))?;
        return Ok((
            offset.from_local_datetime(&from.naive_local()).unwrap(),
            offset.from_local_datetime(&to.naive_local()).unwrap(),
        ));
    }
    let to = args
        .get("to")
        .and_then(Value::as_str)
        .map(|s| parse_date(s, offset))
        .transpose()?
        .unwrap_or(now);
    let from = args
        .get("from")
        .and_then(Value::as_str)
        .map(|s| parse_date(s, offset))
        .transpose()?
        .unwrap_or(to - Duration::days(30));
    Ok((from, to))
}
fn millis_window(bounds: &mut Value, field: &str) {
    // Millisecond timelines contain discrete instants. Round both exclusive-window bounds upward.
    if let Some(range) = bounds.pointer_mut("/range").and_then(|r| r.get_mut(field))
        && let (Some(a), Some(b)) = (range["gte"].as_str(), range["lt"].as_str())
        && let (Ok(a), Ok(b)) = (
            DateTime::parse_from_rfc3339(a),
            DateTime::parse_from_rfc3339(b),
        )
        && [a, b]
            .iter()
            .any(|d| d.timestamp_subsec_nanos() % 1_000_000 != 0)
    {
        let ceil = |d: DateTime<FixedOffset>| {
            d.timestamp_millis() + i64::from(d.timestamp_subsec_nanos() % 1_000_000 != 0)
        };
        range["gte"] = json!(ceil(a));
        range["lt"] = json!(ceil(b));
        range["format"] = json!("epoch_millis");
    }
}
impl AnalyticsRequest {
    /// Execute a widget, optionally returning document hits from the same search.
    pub async fn execute(&self, index: &SigmieIndex) -> Result<Value, Error> {
        self.execute_scoped(index, None, &[]).await
    }

    pub(crate) async fn execute_scoped(
        &self,
        index: &SigmieIndex,
        scope: Option<&Value>,
        excluded: &[String],
    ) -> Result<Value, Error> {
        let args = self.to_array();
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
        let number =
            |key: &str, default: i64| args.get(key).and_then(Value::as_i64).unwrap_or(default);
        let list = |key: &str| csv_values(text(key)).collect::<Vec<_>>();
        let records = |key: &str| serde_json::from_str::<Vec<Value>>(text(key)).unwrap_or_default();
        let props = index.properties();
        let date = text("date_field");
        let timeline = props.resolve(date);
        if !timeline.is_some_and(|(f, _)| matches!(f.ty(), "date" | "date_nanos")) {
            let names = props
                .fields()
                .into_iter()
                .filter(|(_, f)| matches!(f.ty(), "date" | "date_nanos"))
                .map(|(p, _)| p)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(invalid(format!(
                "Unknown date_field '{date}'. Available timeline fields: {}.",
                if names.is_empty() { "(none)" } else { &names }
            )));
        }
        let (timeline, nesting) = timeline.unwrap();
        if nesting.is_some() {
            return Err(invalid(format!(
                "Analytics timeline [{date}] is inside nested documents. The timeline must be a date field of the document."
            )));
        }
        let specs = records("metrics");
        let groups = list("group_by_fields");
        for name in [
            "field",
            "bucket_field",
            "group_by",
            "row_field",
            "col_field",
            "cohort_field",
            "id_field",
        ]
        .map(text)
        .into_iter()
        .chain(groups.iter().copied())
        .chain(
            specs
                .iter()
                .filter_map(|s| s["field"].as_str())
                .map(str::trim),
        )
        .filter(|s| !s.is_empty())
        {
            let (f, parent) = props
                .resolve(name)
                .ok_or_else(|| invalid(format!("Field {name} does not exist.")))?;
            if matches!(f.ty(), "object" | "nested" | "flattened") {
                return Err(invalid(format!(
                    "Field {name} is an object; use one of its sub-fields."
                )));
            }
            if parent.is_some_and(|p| props.resolve(p).is_some_and(|(_, nested)| nested.is_some()))
            {
                return Err(invalid(format!(
                    "Analytics field [{name}] is in nested documents inside other nested documents. Widgets read one nested level."
                )));
            }
        }
        let offset = FixedOffset::east_opt((number("timezone_offset", 0) * 60) as i32).unwrap();
        let zone = offset.to_string();
        let bucket_zone = |f: &str| {
            (args.contains_key("timezone_offset") && !calendar_day(props, f))
                .then_some(zone.as_str())
        };
        let (mut from, mut to) = bounds(args, offset)?;
        if calendar_day(props, date) {
            let shift = |d: DateTime<FixedOffset>| {
                (d.to_utc() + Duration::seconds(i64::from(offset.local_minus_utc()))).fixed_offset()
            };
            from = shift(from);
            to = shift(to);
        }
        let from_iso = date_string(from);
        let to_iso = date_string(to);
        let previous = match text("range") {
            "this_month" | "last_month" => from.checked_sub_months(Months::new(1)),
            "this_quarter" | "last_quarter" => from.checked_sub_months(Months::new(3)),
            "this_year" | "last_year" => from.checked_sub_months(Months::new(12)),
            _ => from.checked_sub_signed(to - from),
        }
        .ok_or_else(|| invalid("Analytics comparison window is out of range."))?;
        let previous = date_string(previous);
        let field = text("field");
        let resolved = term_field(props, field);
        let m = measure(text("metric"), field, &resolved, date, props);
        let limit = NonZeroU32::new(number("limit", 10) as u32).unwrap();
        let width = u32::try_from(number("bucket_size", 1))
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| invalid("Bucket size exceeds u32."))?;
        let widget = text("widget");
        let direction = if matches!(
            widget,
            "breakdown" | "multi_breakdown" | "union_breakdown" | "grouped_metrics"
        ) {
            let direction = text("sort")
                .split_once(':')
                .map_or("desc", |(_, s)| s.trim())
                .to_ascii_lowercase();
            match direction.as_str() {
                "asc" => Direction::Ascending,
                "desc" => Direction::Descending,
                _ => {
                    return Err(invalid(format!(
                        "Unsupported analytics ranking direction [{direction}]."
                    )));
                }
            }
        } else {
            Direction::Descending
        };
        let group = text("group_by");
        let group_key = term_field(props, group);
        let row = term_field(props, text("row_field"));
        let col = term_field(props, text("col_field"));
        let id = term_field(props, text("id_field"));
        let i = interval(text("interval"));
        let aliases = records("bucket_aliases");
        let aliases: Vec<_> = aliases
            .iter()
            .map(|a| {
                (
                    a["label"].as_str().unwrap(),
                    a["values"].as_array().unwrap().as_slice(),
                )
            })
            .collect();
        let metrics: Vec<_> = specs
            .iter()
            .map(|s| {
                let f = s["field"].as_str().unwrap_or("").trim();
                let ty = s["metric"].as_str().unwrap().trim();
                GroupedMetric {
                    key: s["key"].as_str().unwrap().trim(),
                    label: s["label"].as_str(),
                    metric: if ty == "count" && f.is_empty() {
                        None
                    } else {
                        Some(measure(ty, f, f, date, props))
                    },
                }
            })
            .collect();
        let cuts: Vec<f64> = if text("percents").is_empty() {
            vec![50., 75., 95., 99.]
        } else {
            list("percents")
                .iter()
                .map(|s| s.parse().unwrap())
                .collect()
        };
        let steps = records("steps");
        let source = |key: &str| SourceFilter {
            includes: list(key).into_iter().map(str::to_owned).collect(),
            excludes: excluded.to_vec(),
        };
        let name = "result";
        let kpi = || Kpi {
            name,
            date_field: date,
            from: &from_iso,
            to: &to_iso,
            metric: m,
        };
        let trend = || Trend {
            name,
            date_field: date,
            from,
            to,
            metric: m,
            interval: i,
            time_zone: bucket_zone(date),
            min_doc_count: number("min_doc_count", 0) as u64,
        };
        let multi = || MultiBreakdown {
            name,
            date_field: date,
            from: &from_iso,
            to: &to_iso,
            group_by: &groups,
            metric: m,
            limit,
            direction,
        };
        let widget = match widget {
            "kpi" => Widget::Kpi(kpi()),
            "kpi_delta" => Widget::Delta(kpi(), &previous, &from_iso),
            "trend" => Widget::Trend(trend()),
            "cumulative" => Widget::Cumulative(trend()),
            "grouped_trend" => Widget::GroupedTrend(GroupedTrend {
                trend: trend(),
                group_by: &group_key,
                limit,
            }),
            "breakdown" => Widget::Breakdown(Breakdown {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                group_by: &group_key,
                metric: m,
                limit,
                direction,
                bucket_aliases: &aliases,
                group_type: props.resolve(group).map(|(f, _)| f),
            }),
            "multi_breakdown" => Widget::MultiBreakdown(multi()),
            "union_breakdown" => Widget::UnionBreakdown(multi()),
            "grouped_metrics" => Widget::GroupedMetrics(GroupedMetrics {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                group_by: group,
                metrics: &metrics,
                sort_metric: args
                    .get("sort_metric")
                    .and_then(Value::as_str)
                    .unwrap_or("count"),
                limit,
                direction,
                min_count: args.get("min_count").and_then(Value::as_u64),
                bucket_aliases: &aliases,
                aliases_only: number("bucket_aliases_only", 0) == 1,
            }),
            "distribution" | "histogram_metric" => Widget::Histogram(Histogram {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                field: if widget == "distribution" {
                    field
                } else {
                    text("bucket_field")
                },
                interval: width,
                metric: (widget == "histogram_metric").then_some(m),
            }),
            "percentiles" | "stats" => Widget::Summary(NumericSummary {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                field,
                kind: if widget == "stats" {
                    SummaryKind::Stats
                } else {
                    SummaryKind::Percentiles(&cuts)
                },
            }),
            "table" => Widget::Table(Table {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                limit: limit.get() as usize,
                source: source("fields"),
                sort: args.get("sort").and_then(Value::as_str),
            }),
            "funnel" => Widget::Funnel(Funnel {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                steps: steps
                    .iter()
                    .map(|s| {
                        Ok((
                            s["label"].as_str().unwrap(),
                            parse(props, s["filter"].as_str().unwrap())?,
                        ))
                    })
                    .collect::<Result<_, Error>>()?,
            }),
            "heatmap" => Widget::Heatmap(Heatmap {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                row_field: &row,
                col_field: &col,
                metric: m,
                row_limit: limit,
                col_limit: limit,
            }),
            "retention" => Widget::Retention(Retention {
                name,
                date_field: date,
                from,
                to,
                cohort_field: text("cohort_field"),
                id_field: &id,
                interval: i,
                time_zone: bucket_zone(date),
                cohort_time_zone: bucket_zone(text("cohort_field")),
            }),
            "geo" => Widget::Geo(Geo {
                name,
                date_field: date,
                from: &from_iso,
                to: &to_iso,
                field,
                precision: number("precision", 5) as u8,
                size: None,
                metric: Metric::CountDocumentsWith(date),
            }),
            _ => unreachable!("validated widget"),
        };
        let mut dashboard = index.analytics();
        dashboard.add(widget);
        if let Some(scope) = scope {
            dashboard.filters.push(scope.clone());
        }
        if !text("filters").is_empty() {
            dashboard.filter_string(text("filters")).map_err(invalid)?;
        }
        let mut body = dashboard.request().map_err(invalid)?;
        if timeline.ty() == "date" {
            let outer = &mut body["aggs"]["result"];
            millis_window(&mut outer["filter"], date);
            if text("widget") == "kpi_delta" {
                for key in ["current", "previous"] {
                    millis_window(&mut outer["aggs"][key]["filter"], date);
                }
            }
        }
        let hits = number("include_hits", 0) == 1;
        if hits {
            if dashboard.filters.is_empty() {
                body["query"] = json!({"bool":{"filter":[{"match_all":{}}]}});
            }
            let mut range = json!({"range":{date:{"gte":from_iso,"lt":to_iso,"format":"strict_date_optional_time_nanos"}}});
            if timeline.ty() == "date" {
                millis_window(&mut range, date);
            }
            let mut filters = vec![range];
            if !text("hit_filters").is_empty() {
                filters.push(parse(props, text("hit_filters"))?);
            }
            body["post_filter"] = json!({"bool":{"filter":filters}});
            body["size"] = json!(number("hit_limit", 10));
            body["track_total_hits"] = json!(true);
            if let Some(source) = source("hit_fields").raw() {
                body["_source"] = source;
            }
            if !text("hit_sort").is_empty() {
                body["sort"] = parse_sort(props, text("hit_sort"))
                    .strict()
                    .map_err(invalid)?;
            }
        }
        let response = index.query(&body).await?;
        let mut formatted = dashboard.format_response(response.raw()).map_err(invalid)?;
        let result = formatted["result"].take();
        Ok(if hits {
            json!({"result":result,"hits":response.raw()["hits"]})
        } else {
            result
        })
    }
}
