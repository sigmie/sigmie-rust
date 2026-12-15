#[path = "support/json_fixture.rs"]
mod json_fixture;

use serde_json::{Value, json};
use sigmie::analytics::{Histogram, Interval, Kpi, Metric, NumericSummary, SummaryKind, Trend};

fn analytics_client() -> Result<sigmie::engine::Client, Box<dyn std::error::Error>> {
    use sigmie::engine::{Client, Engine};
    let engine = match std::env::var("SIGMIE_TEST_ENGINE").as_deref() {
        Ok("opensearch") => Engine::OpenSearch,
        Ok("elasticsearch") | Err(std::env::VarError::NotPresent) => Engine::Elasticsearch,
        _ => return Err("SIGMIE_TEST_ENGINE must be elasticsearch or opensearch".into()),
    };
    Ok(Client::new(&std::env::var("SIGMIE_TEST_URL")?, engine)?)
}

#[test]
fn kpi_matches_php_widget_for_each_metric() {
    let gold: Value = serde_json::from_str(include_str!("../parity/analytics/kpi.json")).unwrap();
    for (name, metric) in [
        ("sum", Metric::Sum("amount")),
        ("avg", Metric::Avg("amount")),
        ("min", Metric::Min("amount")),
        ("max", Metric::Max("amount")),
        ("count", Metric::CountDocumentsWith("date")),
        ("unique", Metric::Unique("amount")),
        ("median", Metric::Median("amount")),
    ] {
        let kpi = Kpi {
            name: "sales[net]",
            date_field: "date",
            from: "2024-01-01T00:00:00+00:00",
            to: "2024-01-04T00:00:00+00:00",
            metric,
        };
        assert_eq!(kpi.aggregation(), gold[name]);
    }
}

#[test]
fn kpi_extracts_typed_values_and_preserves_integer_precision() {
    for (metric, bucket, expected) in [
        (Metric::Sum("amount"), json!({"value":450.0}), json!(450.0)),
        (Metric::Median("amount"), json!({"values":{"50.0":3.5}}), json!(3.5)),
        (Metric::CountDocumentsWith("date"), json!({"doc_count":5}), json!(5)),
        (
            Metric::CountValues("order"),
            json!({"value":9007199254740993_u64}),
            json!(9007199254740993_u64),
        ),
        (Metric::Avg("amount"), json!({"value":"NaN"}), Value::Null),
    ] {
        let widget = Kpi {
            name: "a>b",
            date_field: "date",
            from: "2024-01-01",
            to: "2024-01-04",
            metric,
        };
        let row = widget.extract(&json!({"a%3Eb":{"doc_count":5,"metric":bucket}}));
        assert_eq!(row["value"], expected);
        assert_eq!(row["count"], 5);
    }
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn php_sales_kpi_and_delta() -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = std::env::var("SIGMIE_TEST_URL")?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!(
        "{}/sigmie-test-kpi-{}-{nonce}",
        endpoint.trim_end_matches('/'),
        std::process::id()
    );
    let client = reqwest::Client::new();
    client
        .put(&index)
        .json(&json!({"mappings":{"properties":{
            "created_at":{"type":"date"},"amount":{"type":"integer"},"product":{"type":"keyword"}
        }}}))
        .send()
        .await?
        .error_for_status()?;
    let results = async {
        let mut lines = String::new();
        for (day, amount, product) in [(1, 100, "A"), (1, 50, "B"), (2, 200, "A"), (3, 30, "B"), (3, 70, "A")] {
            lines.push_str("{\"index\":{}}\n");
            lines.push_str(
                &json!({"created_at":format!("2024-01-{day:02}"),"amount":amount,"product":product}).to_string(),
            );
            lines.push('\n');
        }
        let bulk: Value = client
            .post(format!("{index}/_bulk?refresh=true"))
            .header("Content-Type", "application/x-ndjson")
            .body(lines)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if bulk["errors"] != false {
            return Err(std::io::Error::other(bulk.to_string()).into());
        }
        let sum = Kpi {
            name: "revenue",
            date_field: "created_at",
            from: "2024-01-01",
            to: "2024-01-04",
            metric: Metric::Sum("amount"),
        };
        let unique = Kpi {
            name: "distinct_products",
            metric: Metric::Unique("product"),
            ..sum
        };
        let count = Kpi {
            name: "orders",
            metric: Metric::CountDocumentsWith("created_at"),
            ..sum
        };
        let delta = Kpi {
            name: "delta",
            from: "2024-01-02",
            ..sum
        };
        let stats = NumericSummary {
            name: "order_size",
            field: "amount",
            date_field: sum.date_field,
            from: sum.from,
            to: sum.to,
            kind: SummaryKind::Stats,
        };
        let spread = NumericSummary {
            name: "amount_spread",
            kind: SummaryKind::Percentiles(&[50., 95.]),
            ..stats
        };
        let amounts = Histogram {
            name: "amounts",
            field: "amount",
            date_field: sum.date_field,
            from: sum.from,
            to: sum.to,
            interval: 100u64.try_into()?,
            metric: None,
        };
        let averages = Histogram {
            name: "avg_by_amount",
            metric: Some(Metric::Avg("amount")),
            ..amounts
        };
        let daily = Trend {
            name: "daily",
            date_field: sum.date_field,
            from: "2024-01-01T00:00:00Z".parse()?,
            to: "2024-01-04T00:00:00Z".parse()?,
            metric: sum.metric,
            interval: Interval::Day,
            time_zone: None,
            min_doc_count: 0,
        };
        let growth = Trend {
            name: "growth",
            ..daily
        };
        let monthly = Trend {
            name: "monthly",
            interval: Interval::Month,
            ..daily
        };
        let table = sigmie::analytics::Table {
            name: "recent",
            date_field: sum.date_field,
            from: sum.from,
            to: sum.to,
            limit: 2,
            source: sigmie::engine::SourceFilter {
                includes: vec!["amount".into(), "product".into()],
                excludes: vec![],
            },
            sort: Some("amount:desc"),
        };
        let mut aggs = serde_json::Map::new();
        for widget in [
            table.aggregation(&sigmie::search::Properties::default())?,
            growth.cumulative_aggregation(),
            daily.aggregation(),
            monthly.aggregation(),
            amounts.aggregation(),
            averages.aggregation(),
            stats.aggregation(),
            spread.aggregation(),
            sum.aggregation(),
            unique.aggregation(),
            count.aggregation(),
            delta.delta_aggregation("2023-12-31", "2024-01-02"),
        ] {
            aggs.extend(widget.as_object().unwrap().clone());
        }
        let response: Value = client
            .post(format!("{index}/_search"))
            .json(&json!({"size":0,"aggs":aggs}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let a = &response["aggregations"];
        Ok::<_, Box<dyn std::error::Error>>((
            sum.extract(a),
            unique.extract(a),
            count.extract(a),
            delta.extract_delta(a),
            stats.extract(a),
            spread.extract(a),
            amounts.extract(a)?,
            averages.extract(a)?,
            daily.extract(a),
            monthly.extract(a),
            growth.extract_cumulative(a),
            table.extract(a),
        ))
    }
    .await;
    client.delete(&index).send().await?.error_for_status()?;
    let (sum, unique, count, delta, stats, spread, amounts, averages, daily, monthly, growth, table) = results?;
    assert_eq!(table["type"], "table");
    let rows = table["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["document"], json!({"amount":200,"product":"A"}));
    assert!(rows[0]["id"].is_string());
    assert_eq!(rows[1]["document"]["amount"], 100);
    assert_eq!(
        growth["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["value"].as_f64().unwrap())
            .collect::<Vec<_>>(),
        [150., 350., 450.]
    );
    assert_eq!(monthly["interval"], "Month");
    assert_eq!(monthly["series"].as_array().unwrap().len(), 1);
    assert_eq!(monthly["series"][0]["value"], 450.0);
    let series = daily["series"].as_array().unwrap();
    assert_eq!(
        series.iter().map(|b| b["value"].as_f64().unwrap()).collect::<Vec<_>>(),
        [150., 200., 100.]
    );
    assert_eq!(
        amounts["buckets"],
        json!([{"label":0.0,"count":3},{"label":100.0,"count":1},{"label":200.0,"count":1}])
    );
    assert_eq!(
        averages["rows"],
        json!([{"key":0.0,"value":50.0,"count":3},{"key":100.0,"value":100.0,"count":1},{"key":200.0,"value":200.0,"count":1}])
    );
    assert_eq!(sum["value"], 450.0);
    assert_eq!(unique["value"], 2);
    assert_eq!(count["value"], 5);
    assert_eq!(delta["value"], 300.0);
    assert_eq!(delta["previous"], 150.0);
    assert_eq!(delta["change_pct"], 100.0);
    assert_eq!(
        stats,
        json!({"type":"stats","field":"amount","count":5,"min":30.0,"max":200.0,"sum":450.0,"avg":90.0})
    );
    assert!(spread["percentiles"]["50"].as_f64().unwrap() > 0.);
    assert!(spread["percentiles"]["95"].is_number());
    Ok(())
}

#[test]
fn fills_sparse_distribution_and_rejects_excessive_span() {
    let amounts = Histogram {
        name: "amounts",
        date_field: "created_at",
        field: "amount",
        from: "2024-01-01",
        to: "2024-01-02",
        interval: 10u64.try_into().unwrap(),
        metric: None,
    };
    let buckets =
        |end| json!({"amounts":{"buckets":{"buckets":[{"key":10.0,"doc_count":1},{"key":end,"doc_count":1}]}}});
    let result = amounts.extract(&buckets(700000.0)).unwrap();
    let rows = result["buckets"].as_array().unwrap();
    assert_eq!(rows.len(), 70_000);
    assert_eq!(rows[0], json!({"label":10.0,"count":1}));
    assert_eq!(rows[1], json!({"label":20.0,"count":0}));
    assert_eq!(rows[69999], json!({"label":700000.0,"count":1}));
    assert!(amounts.extract(&buckets(1000010.0)).is_err());
}

#[test]
fn histogram_window_bounds() {
    for (from, to, min, max) in [
        (
            "2024-01-01T00:00:00.250Z",
            "2024-01-01T00:00:00.900Z",
            1704067200250i64,
            1704067200899i64,
        ),
        (
            "2024-01-01T00:00:00Z",
            "2024-01-03T00:00:00.750Z",
            1704067200000,
            1704240000749,
        ),
        (
            "2024-01-01T00:00:00Z",
            "2024-01-03T00:00:00Z",
            1704067200000,
            1704239999999,
        ),
        (
            "2024-01-01T00:00:00.000100Z",
            "2024-01-01T00:00:00.001500Z",
            1704067200000,
            1704067200001,
        ),
        (
            "2024-01-01T00:00:00.000100Z",
            "2024-01-01T00:00:00.000900Z",
            1704067200000,
            1704067200000,
        ),
        ("1969-12-31T23:59:59Z", "1969-12-31T23:59:59.100Z", -1000, -901),
        ("1969-12-31T23:59:59.100Z", "1969-12-31T23:59:59.900Z", -900, -101),
        (
            "1960-01-01T00:00:00.250Z",
            "1960-02-01T00:00:00Z",
            -315619199750,
            -312940800001,
        ),
    ] {
        let trend = Trend {
            name: "span",
            date_field: "created_at",
            from: from.parse().unwrap(),
            to: to.parse().unwrap(),
            metric: Metric::Sum("amount"),
            interval: Interval::Day,
            time_zone: None,
            min_doc_count: 0,
        };
        assert_eq!(
            trend.aggregation()["span"]["aggs"]["series"]["date_histogram"]["extended_bounds"],
            json!({"min":min as i64,"max":max as i64})
        );
    }
}

#[test]
fn named_periods_follow_local_calendar_transitions() {
    use chrono::{NaiveDateTime, TimeZone};
    use chrono_tz::Tz;
    use sigmie::analytics::Period::*;
    for (period, zone, at, expected_from, expected_to) in [
        (
            Today,
            "Africa/Cairo",
            "2024-04-26 12:00",
            "2024-04-26T01:00:00+03:00",
            "2024-04-27T00:00:00+03:00",
        ),
        (
            Yesterday,
            "Africa/Cairo",
            "2024-04-27 12:00",
            "2024-04-26T01:00:00+03:00",
            "2024-04-27T00:00:00+03:00",
        ),
        (
            ThisMonth,
            "America/Asuncion",
            "2017-10-15 12:00",
            "2017-10-01T01:00:00-03:00",
            "2017-11-01T00:00:00-03:00",
        ),
        (
            LastMonth,
            "America/Asuncion",
            "2017-11-15 12:00",
            "2017-10-01T01:00:00-03:00",
            "2017-11-01T00:00:00-03:00",
        ),
        (
            ThisQuarter,
            "America/Asuncion",
            "2017-10-15 12:00",
            "2017-10-01T01:00:00-03:00",
            "2018-01-01T00:00:00-03:00",
        ),
        (
            Today,
            "UTC",
            "2024-05-15 10:00",
            "2024-05-15T00:00:00+00:00",
            "2024-05-16T00:00:00+00:00",
        ),
        (
            ThisWeek,
            "UTC",
            "2024-05-15 10:00",
            "2024-05-13T00:00:00+00:00",
            "2024-05-20T00:00:00+00:00",
        ),
        (
            ThisMonth,
            "UTC",
            "2024-05-15 10:00",
            "2024-05-01T00:00:00+00:00",
            "2024-06-01T00:00:00+00:00",
        ),
        (
            Last7Days,
            "UTC",
            "2024-05-15 10:00",
            "2024-05-09T00:00:00+00:00",
            "2024-05-16T00:00:00+00:00",
        ),
        (
            ThisQuarter,
            "UTC",
            "2024-05-15 10:00",
            "2024-04-01T00:00:00+00:00",
            "2024-07-01T00:00:00+00:00",
        ),
        (
            ThisYear,
            "UTC",
            "2024-05-15 10:00",
            "2024-01-01T00:00:00+00:00",
            "2025-01-01T00:00:00+00:00",
        ),
        (
            Today,
            "America/Toronto",
            "1919-03-31 12:00",
            "1919-03-31T00:30:00-04:00",
            "1919-04-01T00:00:00-04:00",
        ),
        (
            Today,
            "America/Toronto",
            "1919-03-29 23:45",
            "1919-03-29T00:00:00-05:00",
            "1919-03-30T00:00:00-05:00",
        ),
        (
            Last7Days,
            "Pacific/Apia",
            "2011-12-29 12:00",
            "2011-12-23T00:00:00-10:00",
            "2011-12-31T00:00:00+14:00",
        ),
        (
            Last7Days,
            "Africa/Cairo",
            "2024-04-25 12:00",
            "2024-04-19T00:00:00+02:00",
            "2024-04-26T01:00:00+03:00",
        ),
        (
            Last30Days,
            "Africa/Cairo",
            "2024-04-25 12:00",
            "2024-03-27T00:00:00+02:00",
            "2024-04-26T01:00:00+03:00",
        ),
        (
            Last90Days,
            "Africa/Cairo",
            "2024-04-25 12:00",
            "2024-01-27T00:00:00+02:00",
            "2024-04-26T01:00:00+03:00",
        ),
        (
            Today,
            "America/Havana",
            "2024-11-03 12:00",
            "2024-11-03T00:00:00-04:00",
            "2024-11-04T00:00:00-05:00",
        ),
        (
            ThisMonth,
            "Asia/Tokyo",
            "2024-05-15 10:00",
            "2024-05-01T00:00:00+09:00",
            "2024-06-01T00:00:00+09:00",
        ),
        (
            LastQuarter,
            "Asia/Tokyo",
            "2024-05-15 10:00",
            "2024-01-01T00:00:00+09:00",
            "2024-04-01T00:00:00+09:00",
        ),
        (
            ThisWeek,
            "Asia/Tokyo",
            "2024-05-15 10:00",
            "2024-05-13T00:00:00+09:00",
            "2024-05-20T00:00:00+09:00",
        ),
    ] {
        let zone: Tz = zone.parse().unwrap();
        let at = NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M").unwrap();
        let (from, to) = period.resolve(zone.from_local_datetime(&at).unwrap()).unwrap();
        assert_eq!(
            (from.to_rfc3339(), to.to_rfc3339()),
            (expected_from.into(), expected_to.into())
        );
    }
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn event_funnel_and_geo_cells() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        analytics::{Funnel, Geo, Heatmap, Scopes},
        engine::{Document, Refresh},
        search::{Field, Properties, parse_filter},
    };
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-events-{}-{nonce}", std::process::id());
    client.create_index(&index,&json!({"number_of_replicas":0}),&json!({"properties":{
        "created_at":{"type":"date"},"location":{"type":"geo_point"},"event":{"type":"keyword"},"region":{"type":"keyword"},"device":{"type":"keyword"}
    }})).await?;
    let result = async {
        let mut docs = Vec::new();
        for (i, (day, event)) in [
            (1, "visit"),
            (1, "visit"),
            (2, "visit"),
            (2, "visit"),
            (2, "signup"),
            (3, "signup"),
            (3, "paid"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut doc = json!({"event":event,"created_at":format!("2024-01-{day:02}")});
            match i {
                0 | 1 => doc["location"] = json!({"lat":52.37,"lon":4.90}),
                2 => doc["location"] = json!({"lat":40.71,"lon":-74.0}),
                _ => {}
            }
            if let Some((region, device)) =
                [("US", "mobile"), ("US", "mobile"), ("US", "desktop"), ("EU", "mobile")].get(i)
            {
                doc["region"] = json!(region);
                doc["device"] = json!(device);
            }
            docs.push(Document::new(doc));
        }
        client
            .collection(&index)
            .with_refresh(Refresh::Immediate)
            .merge(&docs)
            .await?;
        let props = Properties::new([Field::new("event", "keyword")]);
        let mut steps = Vec::new();
        for (label, filter) in [
            ("visited", "event:'visit'"),
            ("signed", "event:'signup'"),
            ("paid", "event:'paid'"),
        ] {
            steps.push((label, parse_filter(&props, filter)?.strict()?));
        }
        let funnel = Funnel {
            name: "signup",
            date_field: "created_at",
            from: "2024-01-01",
            to: "2024-01-04",
            steps,
        };
        let geo = Geo {
            name: "areas",
            date_field: funnel.date_field,
            from: funnel.from,
            to: funnel.to,
            field: "location",
            precision: 5,
            size: None,
            metric: Metric::CountDocumentsWith("created_at"),
        };
        let map = Heatmap {
            name: "regions",
            from: funnel.from,
            to: funnel.to,
            date_field: funnel.date_field,
            row_field: "region",
            col_field: "device",
            metric: geo.metric,
            row_limit: 10u32.try_into()?,
            col_limit: 10u32.try_into()?,
        };
        let scopes = Scopes::default();
        let mut aggs = funnel.aggregation();
        aggs["regions"] = map.aggregation(&scopes)?["regions"].clone();
        aggs["areas"] = geo.aggregation()?["areas"].clone();
        let response = client.search(&index, &json!({"size":0,"aggs":aggs})).await?;
        let a = &response.raw()["aggregations"];
        Ok::<_, Box<dyn std::error::Error>>((funnel.extract(a), geo.extract(a), map.extract(&scopes, a)))
    }
    .await;
    let cleanup = client.delete_index(&index).await;
    let (funnel, geo, map) = result?;
    cleanup?;
    assert_eq!(
        funnel,
        json!({"type":"funnel","steps":[
            {"label":"visited","count":4,"conversion":1.0,"step_conversion":1.0},
            {"label":"signed","count":2,"conversion":0.5,"step_conversion":0.5},
            {"label":"paid","count":1,"conversion":0.25,"step_conversion":0.5}
        ]})
    );
    assert_eq!(map["type"], "heatmap");
    let mut counts = std::collections::BTreeMap::new();
    for row in map["rows"].as_array().unwrap() {
        for cell in row["cells"].as_array().unwrap() {
            counts.insert(
                (row["key"].as_str().unwrap(), cell["key"].as_str().unwrap()),
                cell["count"].as_u64().unwrap(),
            );
        }
    }
    assert_eq!(
        counts,
        std::collections::BTreeMap::from([(("US", "mobile"), 2), (("US", "desktop"), 1), (("EU", "mobile"), 1)])
    );
    assert_eq!(geo["type"], "geo");
    let cells = geo["buckets"].as_array().unwrap();
    assert_eq!(
        cells.iter().map(|b| b["count"].as_u64().unwrap()).collect::<Vec<_>>(),
        [2, 1]
    );
    Ok(())
}

#[test]
fn empty_first_funnel_step_has_no_conversion_rate() {
    use sigmie::analytics::Funnel;
    let funnel = Funnel {
        name: "steps",
        date_field: "date",
        from: "2024-01-01",
        to: "2024-01-04",
        steps: vec![("first", json!({})), ("second", json!({})), ("third", json!({}))],
    };
    let result = funnel.extract(&json!({"steps":{"step_1":{"doc_count":2},"step_2":{"doc_count":1}}}));
    assert!(result["steps"][1]["conversion"].is_null());
    assert!(result["steps"][1]["step_conversion"].is_null());
    assert_eq!(result["steps"][2]["step_conversion"], 0.5);
}

#[test]
fn heatmap_preserves_nested_row_scope_and_filters_nested_items() {
    use sigmie::analytics::{Heatmap, Scopes};
    let scopes = Scopes {
        nested: vec!["tickets".into()],
        items: std::collections::BTreeMap::from([("tickets".into(), json!({"term":{"tickets.open":true}}))]),
    };
    let map = Heatmap {
        name: "sales",
        from: "2024-01-01",
        to: "2024-01-04",
        date_field: "date",
        row_field: "tickets.region",
        col_field: "tickets.open",
        metric: Metric::Sum("tickets.price"),
        row_limit: 10u32.try_into().unwrap(),
        col_limit: 10u32.try_into().unwrap(),
    };
    let raw = map.aggregation(&scopes).unwrap();
    let nested = &raw["sales"]["aggs"]["nested.tickets"];
    assert_eq!(nested["nested"], json!({"path":"tickets"}));
    assert_eq!(nested["aggs"]["items"]["filter"], json!({"term":{"tickets.open":true}}));
    let metric = &nested["aggs"]["items"]["aggs"]["rows"]["aggs"]["cols"]["aggs"]["metric"];
    assert_eq!(metric, &json!({"sum":{"field":"tickets.price"}}));
    let data = json!({"sales":{"nested.tickets":{"items":{"rows":{"buckets":[{"key":"EU","doc_count":2,
        "cols":{"buckets":[{"key":1,"key_as_string":"true","doc_count":2,"metric":{"value":75}}]}}]}}}}});
    assert_eq!(
        map.extract(&scopes, &data)["rows"][0]["cells"][0],
        json!({"key":true,"count":2,"value":75})
    );
    assert!(
        Heatmap {
            col_field: "device",
            ..map
        }
        .aggregation(&scopes)
        .is_err()
    );
}

fn retention_widget() -> sigmie::analytics::Retention<'static> {
    sigmie::analytics::Retention {
        name: "users",
        date_field: "created_at",
        cohort_field: "signup_at",
        id_field: "user_id",
        from: "2024-01-01T00:00:00Z".parse().unwrap(),
        to: "2024-01-05T00:00:00Z".parse().unwrap(),
        interval: Interval::Day,
        cohort_time_zone: None,
        time_zone: None,
    }
}

#[test]
fn retention_counts_distinct_users_and_shares_scope_wrappers() {
    use sigmie::analytics::{Retention, Scopes};
    let widget = retention_widget();
    let raw = widget.aggregation(&Scopes::default()).unwrap();
    let sub = &raw["users"]["aggs"]["cohorts"]["aggs"];
    let distinct = json!({"cardinality":{"field":"user_id","precision_threshold":40000}});
    assert_eq!(sub["size"], distinct);
    assert_eq!(sub["periods"]["aggs"]["users"], distinct);

    let scopes = Scopes {
        nested: vec!["tickets".into()],
        ..Default::default()
    };
    let widget = Retention {
        cohort_field: "tickets.opened_at",
        ..widget
    };
    let raw = widget.aggregation(&scopes).unwrap();
    let root = &raw["users"]["aggs"]["nested.tickets"]["aggs"]["cohorts"]["aggs"]["reverse_nested.root"]["aggs"];
    assert_eq!(root["size"], distinct);
    assert_eq!(root["periods"]["aggs"]["users"], distinct);
    assert!(
        Retention {
            id_field: "tickets.agent",
            ..widget
        }
        .aggregation(&scopes)
        .is_err()
    );
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn php_cohort_retention() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        analytics::Scopes,
        engine::{Document, Refresh},
    };
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-retention-{}-{nonce}", std::process::id());
    client.create_index(&index, &json!({"number_of_replicas":0}), &json!({"properties":{
        "created_at":{"type":"date"},"signup_at":{"type":"date"},"user_id":{"type":"keyword"},"fixture":{"type":"keyword"}
    }})).await?;
    let result = async {
        let docs = [("grid",1,1,"u1"),("grid",2,1,"u1"),("grid",1,1,"u2"),("grid",2,2,"u3"),
                    ("sparse",3,1,"a"),("sparse",3,3,"b")].map(|(fixture,activity,signup,id)| Document::new(json!({
            "fixture":fixture,"created_at":format!("2024-01-{activity:02}"),"signup_at":format!("2024-01-{signup:02}"),"user_id":id
        })));
        client.collection(&index).with_refresh(Refresh::Immediate).merge(&docs).await?;
        let scopes = Scopes::default();
        for (fixture, end, expected) in [
            ("grid","2024-01-03T00:00:00Z",vec![("2024-01-01",2,vec![2,1]),("2024-01-02",1,vec![1])]),
            ("sparse","2024-01-05T00:00:00Z",vec![("2024-01-01",1,vec![0,0,1,0]),("2024-01-03",1,vec![1,0])]),
        ] {
            let widget = sigmie::analytics::Retention { to: end.parse()?, ..retention_widget() };
            let response = client.search(&index, &json!({"size":0,"query":{"term":{"fixture":fixture}},
                "aggs":widget.aggregation(&scopes)?})).await?;
            let result = widget.extract(&scopes, &response.raw()["aggregations"]);
            let cohorts = result["cohorts"].as_array().unwrap();
            assert_eq!(cohorts.len(), expected.len());
            for (cohort, (day, size, values)) in cohorts.iter().zip(expected) {
                assert!(cohort["cohort"].as_str().unwrap().starts_with(day));
                assert_eq!(cohort["size"], size);
                let periods = cohort["periods"].as_array().unwrap();
                assert!(periods[0]["label"].as_str().unwrap().starts_with(day));
                assert_eq!(periods.iter().map(|p| p["value"].as_u64().unwrap()).collect::<Vec<_>>(), values);
            }
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    }.await;
    client.delete_index(&index).await?;
    result
}

#[test]
fn retention_omits_periods_before_the_cohort() {
    use sigmie::analytics::Scopes;
    let result = retention_widget().extract(
        &Scopes::default(),
        &json!({
            "users":{"cohorts":{"buckets":[{"key":1704153600000_i64,"key_as_string":"2024-01-02","size":{"value":1},
                "periods":{"buckets":[{"key":1704067200000_i64,"key_as_string":"2024-01-01"},
                    {"key":1704153600000_i64,"key_as_string":"2024-01-02","users":{"value":1}},
                    {"key":1704240000000_i64,"key_as_string":"2024-01-03"}]}}]}}
        }),
    );
    assert_eq!(
        result["cohorts"][0]["periods"],
        json!([
            {"label":"2024-01-02","value":1},{"label":"2024-01-03","value":0}
        ])
    );
}

#[test]
fn table_resolves_sort_and_preserves_source_objects() {
    use sigmie::{analytics::Table, engine::SourceFilter, search::Properties};
    let props = Properties::default();
    let mut table = Table {
        name: "orders",
        date_field: "date",
        from: "2024-01-01",
        to: "2024-02-01",
        limit: 2,
        source: SourceFilter {
            includes: vec!["details".into()],
            excludes: vec!["details.private".into()],
        },
        sort: Some("amount:asc"),
    };
    assert_eq!(
        table.aggregation(&props).unwrap()["orders"]["aggs"]["hits"]["top_hits"],
        json!({
            "size":2, "_source":{"includes":["details"],"excludes":["details.private"]}, "sort":[{"amount":{"order":"asc"}}]
        })
    );
    use sigmie::search::Field;
    let mapping = Properties::new([
        Field::new("0", "keyword"),
        Field::new("price", "keyword"),
        Field::container(
            "items",
            "nested",
            Properties::new([Field::new("name", "text").sortable()]),
        ),
    ]);
    for (sort, expected) in [
        ("0:asc", json!([{"0":"asc"}])),
        ("price:asc", json!([{"price":"asc"}])),
        (
            "items.name:asc",
            json!([{"items.name.sortable":{"order":"asc","nested":{"path":"items"}}}]),
        ),
    ] {
        table.sort = Some(sort);
        let clause = table.aggregation(&mapping).unwrap();
        assert_eq!(clause["orders"]["aggs"]["hits"]["top_hits"]["sort"], expected);
    }
    let response = json!({"orders":{"hits":{"hits":{"hits":[{"_id":"1","_source":[]},
        {"_id":"2","_source":{"0":"paid"}},{"_id":"3","_source":{"details":[{"private":false}]}}]}}}});
    assert_eq!(
        table.extract(&response)["rows"],
        json!([
            {"id":"1","document":{}},{"id":"2","document":{"0":"paid"}},
            {"id":"3","document":{"details":[{"private":false}]}}
        ])
    );
    assert_eq!(
        Table {
            sort: Some("date:asc title:desc"),
            ..table
        }
        .aggregation(&props)
        .unwrap_err(),
        "Table sort must contain exactly one field."
    );
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn dashboard_and_rows_share_a_multi_search() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{Breakdown, Dashboard, Direction, Widget};
    use sigmie::engine::{Document, Refresh};
    use sigmie::search::MultiSearch;
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-dashboard-{}-{nonce}", std::process::id());
    client.create_index(&index,&json!({"number_of_replicas":0}),&json!({"properties":{
        "created_at":{"type":"date"},"amount":{"type":"integer"},"product":{"type":"keyword"},"channel":{"type":"keyword"}
    }})).await?;
    let result = async {
        let documents = [(1,100,"A"),(1,50,"B"),(2,200,"A"),(3,30,"B"),(3,70,"A")].map(|(day,amount,product)|
            Document::new(json!({"created_at":format!("2024-01-{day:02}"),"amount":amount,"product":product,"channel":if matches!(amount,200|30) { "retail" } else { "online" }})));
        client.collection(&index).with_refresh(Refresh::Immediate).merge(&documents).await?;
        let configure = |dashboard: &mut Dashboard<'static>| {
            let kpi = Kpi {name:"revenue", date_field:"created_at", from:"2024-01-01", to:"2024-01-04", metric:Metric::Sum("amount")};
            let breakdown = Breakdown {bucket_aliases:&[], group_type:None, name:"top_products", date_field:kpi.date_field, from:kpi.from, to:kpi.to,
                group_by:"product", metric:kpi.metric, limit:10u32.try_into().unwrap(), direction:Direction::Descending};
            dashboard.add(Widget::MultiBreakdown(sigmie::analytics::MultiBreakdown {
                name:"pairs", date_field:kpi.date_field, from:kpi.from, to:kpi.to, group_by:&["product","channel"],
                metric:kpi.metric,limit:3u32.try_into().unwrap(),direction:Direction::Descending,
            }));
            let counts = Breakdown {name:"count_products",metric:Metric::CountDocumentsWith("created_at"),..breakdown};
            let sliced = Breakdown {name:"only_a", ..breakdown};
            let delta = Kpi {name:"a_revenue",from:"2024-01-02",..kpi};
            dashboard.add_filtered(Widget::Breakdown(sliced),json!({"term":{"product":"A"}}));
            dashboard.add_filtered(Widget::Delta(delta,"2023-12-31","2024-01-02"), json!({"term":{"product":"A"}}));
            dashboard.add(Widget::Kpi(kpi)).add(Widget::Breakdown(counts)).add(Widget::Breakdown(breakdown));
        };
        let mut dashboard = Dashboard::default();
        configure(&mut dashboard);
        let mut batch = MultiSearch::new();
        batch.raw(&index,"unformatted",dashboard.request()?).raw(&index,"rows",json!({"size":2}));
        let raw = batch.execute(&client).await?;
        let expected = dashboard.format_response(raw.entries()[0].value())?;
        assert_eq!(expected["revenue"]["value"],450.0);
        assert_eq!(expected["pairs"]["type"],"multi_breakdown");
        let pairs = expected["pairs"]["rows"].as_array().unwrap();
        assert_eq!(pairs.len(),3);
        for (row,(product,channel,value)) in pairs.iter().zip([("A","retail",200.),("A","online",170.),("B","online",50.)]) {
            assert_eq!(row["key_values"],json!([product,channel]));
            assert_eq!(row["value"],value);
        }
        let sliced = expected["only_a"]["rows"].as_array().unwrap();
        assert_eq!(sliced.len(),1);
        assert_eq!(sliced[0]["key"],"A");
        assert_eq!(sliced[0]["value"],370.0);
        let delta = &expected["a_revenue"];
        assert_eq!((delta["value"].as_f64(),delta["previous"].as_f64(),delta["change_pct"].as_f64()),
            (Some(270.),Some(100.),Some(170.)));
        let rows = &expected["top_products"]["rows"];
        assert_eq!(rows[0],json!({"key":"A","value":370.0,"count":3,"population":{
            "document_count":3,"value_count":3,"field":"amount"}}));
        assert_eq!(rows[1]["key"],"B");
        assert_eq!(rows[1]["value"],80.0);
        let counts = &expected["count_products"]["rows"][0]["population"];
        assert_eq!(counts["document_count"],3);
        assert_eq!(counts["value_count"],3);
        assert_eq!(raw.entries()[1].hits().len(), 2);
        let mut mixed = MultiSearch::new();
        mixed.new_analytics(&index,"metrics",configure).raw(&index,"rows",json!({"size":2}));
        let formatted = mixed.execute(&client).await?;
        assert_eq!(formatted.entries()[0].value(), &expected);
        assert_eq!(formatted.hits().len(),2);
        let mut count = 0;
        mixed.each(&client, |_| count += 1).await?;
        assert_eq!(count,5);
        Ok::<(),Box<dyn std::error::Error>>(())
    }.await;
    client.delete_index(&index).await?;
    result
}

#[test]
fn breakdown_preserves_integer_ranks_and_tie_order() {
    use sigmie::analytics::{Breakdown, Direction, Scopes};
    let widget = Breakdown {
        bucket_aliases: &[],
        group_type: None,
        name: "rank",
        date_field: "date",
        from: "2024-01-01",
        to: "2024-02-01",
        group_by: "code",
        metric: Metric::CountDocumentsWith("date"),
        limit: 10u32.try_into().unwrap(),
        direction: Direction::Descending,
    };
    let counts = [
        ("a", 9007199254740992_u64),
        ("z", 9007199254740993),
        ("10", 1),
        ("2", 1),
    ];
    let buckets = counts.map(|(key, count)| json!({"key":key,"metric":{"doc_count":count},"doc_count":count}));
    let ranked = widget.extract(&Scopes::default(), &json!({"rank":{"groups":{"buckets":buckets}}}));
    let keys: Vec<_> = ranked["rows"].as_array().unwrap().iter().map(|r| &r["key"]).collect();
    assert_eq!(json!(keys), json!(["z", "a", "10", "2"]));
}

#[test]
fn composite_breakdown_keys_and_labels_match_php() {
    use sigmie::analytics::{Direction, MultiBreakdown, Scopes};
    use sigmie::search::{Field, Properties};
    let props = Properties::new([Field::new("product", "category"), Field::new("channel", "category")]);
    let scopes = Scopes::default();
    let widget = MultiBreakdown {
        name: "pairs",
        date_field: "date",
        from: "2024-01-01",
        to: "2024-02-01",
        group_by: &["product", "channel"],
        metric: Metric::Sum("amount"),
        limit: 10u32.try_into().unwrap(),
        direction: Direction::Descending,
    };
    let body = widget.aggregation(&scopes, &props).unwrap();
    assert_eq!(
        body["pairs"]["aggs"]["groups"]["multi_terms"]["terms"],
        json!([{"field":"product.keyword"},{"field":"channel.keyword"}])
    );
    let data = |values: Value| json!({"pairs":{"groups":{"buckets":[{"key":values,"key_as_string":"ignored","doc_count":2,"metric":{"value":240}}]}}});
    let row = &widget.extract(&scopes, &props, &data(json!(["A", "online"]))).unwrap()["rows"][0];
    assert_eq!(
        row,
        &json!({"key":{"product":"A","channel":"online"},"key_values":["A","online"],"label":"A / online","value":240,"count":2})
    );
    for (keys, values, expected) in [
        (&["0", "1"][..], json!(["A", "online"]), json!({"0":"A","1":"online"})),
        (&["0"][..], json!(["A"]), json!({"0":"A"})),
    ] {
        let w = MultiBreakdown {
            group_by: keys,
            ..widget
        };
        assert_eq!(
            w.extract(&scopes, &props, &data(values)).unwrap()["rows"][0]["key"],
            expected
        );
    }
    for (key, label) in [
        (json!(true), "true"),
        (json!(false), "false"),
        (json!(0), "0"),
        (json!(1), "1"),
        (json!(1.2345678901234567), "1.2345678901234567"),
        (json!(-0.0), "-0"),
        (json!(1e-5), "1.0e-5"),
        (json!(1.2e17), "1.2e+17"),
    ] {
        let row = &widget.extract(&scopes, &props, &data(json!([key, "online"]))).unwrap()["rows"][0];
        assert_eq!(row["key_values"][0], key);
        assert_eq!(row["label"], format!("{label} / online"));
    }
    let scopes = Scopes {
        nested: vec!["items".into()],
        ..Default::default()
    };
    let mixed = MultiBreakdown {
        group_by: &["product", "items.color"],
        ..widget
    };
    assert!(mixed.aggregation(&scopes, &props).is_err());
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn union_breakdown_combines_fields_once_per_document() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{Dashboard, Direction, MultiBreakdown, Widget};
    use sigmie::engine::{Document, Refresh};
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-union-{}-{nonce}", std::process::id());
    client.create_index(&index,&json!({"number_of_replicas":0}),&json!({"properties":{
        "date":{"type":"date"},"amount":{"type":"integer"},"champion":{"type":"keyword"},"runner_up":{"type":"keyword"}
    }})).await?;
    let result = async {
        let collection = client.collection(&index).with_refresh(Refresh::Immediate);
        let docs = [
            (100, "Germany", "France"),
            (50, "Spain", "Germany"),
            (200, "Germany", "Italy"),
            (30, "France", "Spain"),
            (70, "Italy", "Germany"),
        ]
        .map(|(amount, first, second)| {
            Document::new(json!({"date":"2024-01-01","amount":amount,"champion":first,"runner_up":second}))
        });
        collection.merge(&docs).await?;
        let mut dashboard = Dashboard::default();
        for (name, metric) in [
            ("appearances", Metric::CountDocumentsWith("date")),
            ("totals", Metric::Sum("amount")),
        ] {
            dashboard.add(Widget::UnionBreakdown(MultiBreakdown {
                name,
                date_field: "date",
                from: "2024-01-01",
                to: "2024-01-04",
                group_by: &["champion", "runner_up"],
                metric,
                limit: 10u32.try_into()?,
                direction: Direction::Descending,
            }));
        }
        let output = dashboard.execute(&client, &index).await?;
        let appearances = &output["appearances"];
        assert_eq!(appearances["type"], "union_breakdown");
        let counts: std::collections::BTreeMap<_, _> = appearances["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["key"].as_str().unwrap(), r["value"].as_u64().unwrap()))
            .collect();
        assert_eq!(
            counts,
            std::collections::BTreeMap::from([("Germany", 4), ("France", 2), ("Italy", 2), ("Spain", 2)])
        );
        let totals = output["totals"]["rows"].as_array().unwrap();
        for (row, (key, value)) in
            totals
                .iter()
                .zip([("Germany", 420.), ("Italy", 270.), ("France", 130.), ("Spain", 80.)])
        {
            assert_eq!(row["key"], key);
            assert_eq!(row["value"], value);
        }
        collection
            .merge(&[Document::new(json!({"date":"2024-01-02","amount":25,
            "champion":["Germany","Germany"],"runner_up":"Germany"}))])
            .await?;
        let output = dashboard.execute(&client, &index).await?;
        let germany = &output["totals"]["rows"][0];
        assert_eq!(germany["key"], "Germany");
        assert_eq!(germany["value"], 445.);
        assert_eq!(
            germany["population"],
            json!({"field":"amount","value_count":5,"document_count":5})
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    client.delete_index(&index).await?;
    result
}

fn grouped_metrics_fixture<'a>(
    name: &'a str,
    group_by: &'a str,
    metrics: &'a [sigmie::analytics::GroupedMetric<'a>],
) -> sigmie::analytics::GroupedMetrics<'a> {
    use sigmie::analytics::{Direction, GroupedMetrics};
    GroupedMetrics {
        name,
        date_field: "created_at",
        from: "2024-01-01",
        to: "2024-01-04",
        group_by,
        metrics,
        sort_metric: "count",
        limit: 10.try_into().unwrap(),
        direction: Direction::Descending,
        min_count: None,
        bucket_aliases: &[],
        aliases_only: false,
    }
}

fn grouped_row_keys(widget: &Value) -> Vec<&str> {
    widget["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["key"].as_str().unwrap())
        .collect()
}

async fn grouped_metrics_index(
    label: &str,
    mappings: &Value,
) -> Result<(sigmie::engine::Client, String), Box<dyn std::error::Error>> {
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-grouped-{label}-{}-{nonce}", std::process::id());
    client
        .create_index(
            &index,
            &json!({"number_of_shards":3,"number_of_replicas":0}),
            &json!({"properties":mappings}),
        )
        .await?;
    Ok((client, index))
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn grouped_metrics_ranks_sales_and_merges_alias_populations() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{Dashboard, Direction, GroupedMetric, GroupedMetrics, Widget};
    use sigmie::engine::{Document, Refresh};
    use sigmie::search::Properties;

    let mappings = json!({"created_at":{"type":"date"},"amount":{"type":"integer"},
        "product":{"type":"text","fields":{"keyword":{"type":"keyword"}}}});
    let (client, index) = grouped_metrics_index("sales", &mappings).await?;
    let result = async {
        let collection = client.collection(&index).with_refresh(Refresh::Immediate);
        let docs: Vec<_> = [(1, 100, "A"), (1, 50, "B"), (2, 200, "A"), (3, 30, "B"), (3, 70, "A")]
            .into_iter()
            .enumerate()
            .map(|(i, (day, amount, product))| {
                Document::new(json!({"created_at":format!("2024-01-{day:02}"),"amount":amount,"product":product}))
                    .with_id(format!("sale-{i}"))
            })
            .collect();
        collection.merge(&docs).await?;
        assert_eq!(
            client.search(&index, &json!({"size":0})).await?.raw()["_shards"]["successful"],
            3
        );

        let avg = GroupedMetric {
            key: "avg_amount",
            label: Some("Average amount"),
            metric: Some(Metric::Avg("amount")),
        };
        let count = GroupedMetric {
            key: "count",
            label: Some("Count"),
            metric: None,
        };
        let orders = GroupedMetric {
            key: "orders",
            label: Some("Orders"),
            metric: None,
        };
        let revenue = GroupedMetric {
            key: "revenue",
            label: None,
            metric: Some(Metric::Sum("amount")),
        };
        let count_and_avg = [count, avg];
        let revenue_only = [revenue];
        let missing = [GroupedMetric {
            key: "avg",
            label: None,
            metric: Some(Metric::Avg("unmapped")),
        }];
        let mut dashboard = Dashboard::default();
        dashboard.properties = Properties::from_raw(&mappings);
        let configurations: [(_, &[_], _, _); 6] = [
            ("ranked", &count_and_avg, "count", 2),
            ("custom_count", &[orders, avg], "orders", 2),
            ("fallback_count", &[avg, orders], "count", 2),
            ("fallback_metric", &revenue_only, "count", 2),
            ("default_metrics", &[], "count", 2),
            ("minimum", &count_and_avg, "count", 3),
        ];
        for (name, metrics, sort_metric, min_count) in configurations {
            dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
                sort_metric,
                min_count: Some(min_count),
                ..grouped_metrics_fixture(name, "product", metrics)
            }));
        }
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
            sort_metric: "avg",
            ..grouped_metrics_fixture("unmeasured", "product", &missing)
        }));
        let base = dashboard.execute(&client, &index).await?;

        let aliases: &[(&str, &[Value])] = &[("Failed", &[json!("Cancelled by Driver"), json!("Incomplete")])];
        let collision_metrics = [
            "key",
            "key_as_string",
            "doc_count",
            "limit",
            "pipeline_limit",
            "pipeline_limit_pipeline",
            "population_0",
            "metric_6b6579",
            "_key",
            "_count",
            "amount.sum",
        ]
        .map(|key| GroupedMetric { key, ..revenue });
        let mut dashboard = Dashboard::default();
        dashboard.properties = Properties::from_raw(&mappings);
        for key in ["key", "_key", "_count", "limit", "amount.sum"] {
            dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
                sort_metric: key,
                limit: 1.try_into()?,
                ..grouped_metrics_fixture(key, "product", &collision_metrics)
            }));
        }
        let rankings = dashboard.execute(&client, &index).await?;

        collection
            .merge(&[
                Document::new(json!({"created_at":"2024-01-02","product":"Cancelled by Driver"})).with_id("cancel-0"),
                Document::new(json!({"created_at":"2024-01-02","product":"Cancelled by Driver"})).with_id("cancel-1"),
                Document::new(json!({"created_at":"2024-01-02","product":"Incomplete","amount":10}))
                    .with_id("incomplete"),
                Document::new(json!({"created_at":"2024-01-02","product":"missing"})),
            ])
            .await?;
        let mut dashboard = Dashboard::default();
        dashboard.properties = Properties::from_raw(&mappings);
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
            bucket_aliases: aliases,
            ..grouped_metrics_fixture("aliased", "product", &count_and_avg)
        }));
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
            bucket_aliases: aliases,
            aliases_only: true,
            min_count: Some(4),
            ..grouped_metrics_fixture("no_alias", "product", &count_and_avg)
        }));
        let median = [GroupedMetric {
            key: "metric_present",
            label: None,
            metric: Some(Metric::Median("amount")),
        }];
        let max = [GroupedMetric {
            key: "biggest",
            label: None,
            metric: Some(Metric::Max("amount")),
        }];
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
            sort_metric: "metric_present",
            limit: 1.try_into()?,
            ..grouped_metrics_fixture("median", "product", &median)
        }));
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
            sort_metric: "biggest",
            limit: 1.try_into()?,
            direction: Direction::Ascending,
            ..grouped_metrics_fixture("lowest_max", "product", &max)
        }));
        let aliased = dashboard.execute(&client, &index).await?;

        let singletons: Vec<_> = (1..=101)
            .map(|id| {
                Document::new(json!({
                    "created_at":"2024-01-02","product":format!("singleton-{id}"),"amount":1000
                }))
                .with_id(format!("singleton-{id}"))
            })
            .collect();
        collection.merge(&singletons).await?;
        let mut dashboard = Dashboard::default();
        dashboard.properties = Properties::from_raw(&mappings);
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
            sort_metric: "revenue",
            limit: 1.try_into()?,
            min_count: Some(2),
            ..grouped_metrics_fixture("eligible", "product", &revenue_only)
        }));
        let eligible = dashboard.execute(&client, &index).await?;
        Ok::<_, Box<dyn std::error::Error>>((base, rankings, aliased, eligible))
    }
    .await;
    client.delete_index(&index).await?;
    let (base, rankings, aliased, eligible) = result?;

    let ranked = &base["ranked"];
    assert_eq!(ranked["type"], "grouped_metrics");
    assert_eq!(ranked["group_by"], "product.keyword");
    assert_eq!(grouped_row_keys(ranked), ["A", "B"]);
    let first = &ranked["rows"][0];
    assert_eq!(first["count"], 3);
    assert_eq!(first["value"], 3);
    assert_eq!(first["metrics"]["count"], 3);
    assert_eq!(first["metrics"]["avg_amount"].as_f64(), Some(123.33333333333333));
    assert_eq!(
        first["metric_populations"],
        json!({
            "count":{"document_count":3,"value_count":3,"field":""},
            "avg_amount":{"document_count":3,"value_count":3,"field":"amount"}
        })
    );
    assert_eq!(ranked["rows"][1]["metrics"], json!({"count":2,"avg_amount":40.0}));
    for name in ["custom_count", "fallback_count"] {
        assert_eq!(base[name]["sort_metric"], "orders");
        assert_eq!(grouped_row_keys(&base[name]), ["A", "B"]);
        assert_eq!(base[name]["rows"][0]["metrics"]["orders"], 3);
        assert_eq!(base[name]["rows"][1]["metrics"]["orders"], 2);
    }
    assert_eq!(base["fallback_metric"]["sort_metric"], "revenue");
    assert_eq!(base["fallback_metric"]["rows"][0]["metrics"]["revenue"], 370.0);
    assert_eq!(base["default_metrics"]["sort_metric"], "count");
    assert_eq!(base["default_metrics"]["rows"][0]["metrics"]["count"], 3);
    assert_eq!(grouped_row_keys(&base["minimum"]), ["A"]);

    for key in ["key", "_key", "_count", "limit", "amount.sum"] {
        let row = &rankings[key]["rows"][0];
        assert_eq!(row["key"], "A");
        assert_eq!(row["count"], 3);
        assert_eq!(row["value"], 370.0);
        for metric in row["metrics"].as_object().unwrap().values() {
            assert_eq!(metric, 370.0);
        }
        assert_eq!(row["metric_populations"]["key"]["value_count"], 3);
    }
    let rows = aliased["aliased"]["rows"].as_array().unwrap();
    let failed = rows.iter().find(|row| row["key"] == "Failed").unwrap();
    assert_eq!(failed["count"], 3);
    assert_eq!(failed["metrics"]["avg_amount"], 10.0);
    assert_eq!(
        failed["metric_populations"]["avg_amount"],
        json!({"document_count":3,"value_count":1,"field":"amount"})
    );
    assert_eq!(
        failed["source_keys"],
        json!(["Failed", "Cancelled by Driver", "Incomplete"])
    );
    assert!(
        rows.iter()
            .all(|row| row["key"] != "Cancelled by Driver" && row["key"] != "Incomplete")
    );
    assert_eq!(aliased["no_alias"]["rows"], json!([]));
    assert_eq!(aliased["no_alias"]["bucket_aliases_only"], true);
    assert_eq!(grouped_row_keys(&aliased["median"]), ["A"]);
    assert_eq!(grouped_row_keys(&aliased["lowest_max"]), ["Incomplete"]);
    assert_eq!(grouped_row_keys(&base["unmeasured"]), ["A", "B"]);
    assert!(
        base["unmeasured"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["value"].is_null())
    );
    assert_eq!(grouped_row_keys(&eligible["eligible"]), ["A"]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn grouped_metrics_counts_documents_and_values_in_their_scopes() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{Dashboard, Direction, Geo, GroupedMetric, GroupedMetrics, Widget};
    use sigmie::engine::{Document, Refresh};
    use sigmie::search::{Properties, query};

    let mappings = json!({
        "plan":{"type":"keyword"},"created_at":{"type":"date"},"mrr":{"type":"integer"},
        "tickets":{"type":"nested","properties":{"category":{"type":"keyword"},"status":{"type":"keyword"},"hours":{"type":"integer"},"point":{"type":"geo_point"}}},
        "subscriptions":{"type":"nested","properties":{"product":{"type":"keyword"},"amount":{"type":"integer"}}}
    });
    let (client, index) = grouped_metrics_index("nested", &mappings).await?;
    let result = async {
        let collection = client.collection(&index).with_refresh(Refresh::Immediate);
        collection.merge(&[
            Document::new(json!({"created_at":"2024-01-01","plan":"enterprise","mrr":100,"tickets":[
                {"category":"billing","status":"open","hours":2,"point":{"lat":52.52,"lon":13.4}},
                {"category":"billing","status":"closed","hours":3,"point":{"lat":52.52,"lon":13.4}},
                {"category":"bug","status":"open","hours":1,"point":{"lat":48.86,"lon":2.35}}],
                "subscriptions":[{"product":"crm","amount":30}]})),
            Document::new(json!({"created_at":"2024-01-02","plan":"starter","mrr":20,"tickets":[
                {"category":"billing","status":"closed","hours":5,"point":{"lat":52.52,"lon":13.4}}],
                "subscriptions":[{"product":"crm","amount":10},{"product":"bi","amount":5}]})),
            Document::new(json!({"created_at":"2024-01-03","plan":"enterprise","mrr":50,"tickets":[],"subscriptions":[{"product":"bi","amount":7}]})),
        ]).await?;
        let configured=sigmie::SigmieIndex::new(client.clone(),&index,Properties::from_raw(&mappings))?;
        let mut report=configured.analytics();
        let kpi=|name,metric|Widget::Kpi(Kpi{name,date_field:"created_at",from:"2024-01-01",to:"2024-01-04",metric});
        let breakdown=|name,group_by,metric,direction|Widget::Breakdown(sigmie::analytics::Breakdown{name,date_field:"created_at",from:"2024-01-01",to:"2024-01-04",bucket_aliases:&[],group_type:None,group_by,metric,limit:10u32.try_into().unwrap(),direction});
        report.add(kpi("hours",Metric::Sum("tickets.hours"))).add(kpi("customers",Metric::CountDocumentsWith("created_at"))).add(kpi("tickets",Metric::CountValues("tickets.category")));
        for (name,expr) in [
            ("open_hours","tickets.status:'open'"),
            ("closed_customers","NOT tickets.status:'open'"),
            ("mixed","tickets.status:'open' OR plan:'starter'"),
            ("mixed_branches","(tickets.status:'open' AND plan:'enterprise') OR (tickets.hours:5 AND plan:'starter')"),
            ("item_alternatives","tickets.status:'open' OR tickets.category:'bug'"),
        ] {
            report.add_filtered_string(kpi(name,Metric::Sum("tickets.hours")),expr)?;
        }
        let count=Metric::CountDocumentsWith("created_at");
        let sum=Metric::Sum("tickets.hours");
        for (name,field,metric,direction) in [
            ("by_customer","tickets.category",count,Direction::Descending),("mrr","tickets.category",Metric::Sum("mrr"),Direction::Descending),
            ("by_hours","tickets.category",sum,Direction::Descending),("subscriptions","tickets.category",Metric::Sum("subscriptions.amount"),Direction::Descending),
            ("ascending","tickets.category",Metric::Sum("mrr"),Direction::Ascending),("avg","tickets.category",Metric::Avg("tickets.hours"),Direction::Descending),("plans","plan",sum,Direction::Ascending),
        ] {report.add(breakdown(name,field,metric,direction));}
        report.add(Widget::Geo(Geo {
            name: "geo_hours", date_field: "created_at", from: "2024-01-01", to: "2024-01-04",
            field: "tickets.point", precision: 3, size: Some(1.try_into()?), metric: sum,
        }));
        let all_widgets=report.execute(&client,&index).await?;
        report.filter_string("tickets.status:'open'")?;
        let open_widgets=report.execute(&client,&index).await?;
        let mut raw=configured.analytics();
        raw.add(kpi("hours",sum));
        raw.filters.push(json!({"nested":{"path":"tickets","query":{"term":{"tickets.status":"open"}}}}));
        let raw_widgets=raw.execute(&client,&index).await?;
        let metrics = [
            GroupedMetric {key:"customers",label:None,metric:None},
            GroupedMetric {key:"mrr",label:None,metric:Some(Metric::Sum("mrr"))},
            GroupedMetric {key:"hours",label:None,metric:Some(Metric::Sum("tickets.hours"))},
            GroupedMetric {key:"crm",label:None,metric:Some(Metric::Sum("subscriptions.amount"))},
        ];
        let group = grouped_metrics_fixture("categories","tickets.category",&metrics);
        let aliases: &[(&str,&[Value])] = &[("Active",&[json!("billing"),json!("bug")])];
        let mut dashboard = Dashboard::default();
        dashboard.properties = Properties::from_raw(&mappings);
        dashboard.scopes.nested = vec!["tickets".into(),"subscriptions".into()];
        dashboard.scopes.items.insert("subscriptions".into(),query::term("subscriptions.product",json!("crm")));
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {sort_metric:"mrr",direction:Direction::Ascending,..group}));
        dashboard.add(Widget::GroupedMetrics(GroupedMetrics {name:"customers",sort_metric:"customers",..group}));
        let unfiltered = dashboard.execute(&client,&index).await?;
        let mut filtered = Dashboard::default();
        filtered.properties = dashboard.properties;
        filtered.scopes = dashboard.scopes;
        filtered.scopes.items.insert("tickets".into(),query::term("tickets.status",json!("open")));
        filtered.add(Widget::GroupedMetrics(GroupedMetrics {sort_metric:"crm",bucket_aliases:aliases,..group}));
        let filtered = filtered.execute(&client,&index).await?;
        Ok::<_,Box<dyn std::error::Error>>((unfiltered,filtered,all_widgets,open_widgets,raw_widgets))
    }.await;
    client.delete_index(&index).await?;
    let (unfiltered, filtered, all, open, raw) = result?;
    for (name, expected) in [
        ("hours", 11.),
        ("customers", 3.),
        ("tickets", 4.),
        ("open_hours", 3.),
        ("closed_customers", 5.),
        ("mixed", 11.),
        ("mixed_branches", 11.),
        ("item_alternatives", 3.),
    ] {
        assert_eq!(all[name]["value"].as_f64(), Some(expected), "{name}");
    }
    assert_eq!(open["hours"]["value"].as_f64(), Some(3.));
    assert_eq!(open["hours"]["count"], 1);
    assert_eq!(raw["hours"]["value"].as_f64(), Some(6.));
    assert_eq!(
        all["geo_hours"]["buckets"],
        json!([{"geohash":"u33","value":10.0,"count":3}])
    );
    let pairs = |widget: &Value, key: &str| {
        widget["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["key"].as_str().unwrap().to_string(), r[key].as_f64().unwrap()))
            .collect::<Vec<_>>()
    };
    for (widget, column, a, b) in [
        (&all["by_customer"], "value", 2., 1.),
        (&all["by_customer"], "count", 3., 1.),
        (&all["mrr"], "value", 120., 100.),
        (&all["by_hours"], "value", 10., 1.),
        (&all["subscriptions"], "value", 45., 30.),
        (&open["by_customer"], "value", 1., 1.),
        (&open["by_hours"], "value", 2., 1.),
    ] {
        assert_eq!(pairs(widget, column), [("billing".into(), a), ("bug".into(), b)]);
    }
    assert_eq!(grouped_row_keys(&all["ascending"]), ["bug", "billing"]);
    assert_eq!(grouped_row_keys(&all["avg"]), ["billing", "bug"]);
    assert_eq!(
        pairs(&all["plans"], "value"),
        [("starter".into(), 5.), ("enterprise".into(), 6.)]
    );
    assert_eq!(grouped_row_keys(&unfiltered["categories"]), ["bug", "billing"]);
    assert_eq!(grouped_row_keys(&unfiltered["customers"]), ["billing", "bug"]);
    let rows = &unfiltered["categories"]["rows"];
    assert_eq!(
        rows[0]["metrics"],
        json!({"customers":1,"mrr":100.0,"hours":1.0,"crm":30.0})
    );
    assert_eq!(
        rows[1],
        json!({"key":"billing","count":3,"value":120.0,
        "metrics":{"customers":2,"mrr":120.0,"hours":10.0,"crm":40.0},
        "metric_populations":{
            "customers":{"document_count":2,"value_count":2,"field":""},
            "mrr":{"document_count":2,"value_count":2,"field":"mrr"},
            "hours":{"document_count":3,"value_count":3,"field":"tickets.hours"},
            "crm":{"document_count":2,"value_count":2,"field":"subscriptions.amount"}
        }})
    );
    assert_eq!(grouped_row_keys(&filtered["categories"]), ["Active"]);
    assert_eq!(filtered["categories"]["rows"][0]["count"], 2);
    assert_eq!(
        filtered["categories"]["rows"][0]["metrics"],
        json!({"customers":1,"mrr":100.0,"hours":3.0,"crm":30.0})
    );
    assert_eq!(
        filtered["categories"]["rows"][0]["metric_populations"]["customers"],
        json!({"document_count":1,"value_count":1,"field":""})
    );
    Ok(())
}

#[test]
fn grouped_metrics_preserves_nulls_integer_ranks_and_native_ties() {
    use sigmie::analytics::{Dashboard, Direction, GroupedMetric, GroupedMetrics, Widget};

    let metrics = [
        GroupedMetric {
            key: "orders",
            label: Some("0"),
            metric: None,
        },
        GroupedMetric {
            key: " avg ",
            label: Some("   "),
            metric: Some(Metric::Avg("amount")),
        },
    ];
    let lone = [metrics[1]];
    let zero = [GroupedMetric {
        key: "0",
        label: Some("Orders"),
        metric: None,
    }];
    let blank = [GroupedMetric {
        key: " ",
        label: None,
        metric: Some(Metric::Sum("amount")),
    }];
    let aliases: &[(&str, &[Value])] = &[("0", &[json!("none")])];
    let mut dashboard = Dashboard::default();
    dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
        sort_metric: "avg",
        ..grouped_metrics_fixture("descending", "product", &metrics)
    }));
    dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
        sort_metric: "avg",
        direction: Direction::Ascending,
        ..grouped_metrics_fixture("ascending", "product", &lone)
    }));
    dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
        sort_metric: "0",
        min_count: Some(0),
        bucket_aliases: aliases,
        ..grouped_metrics_fixture("zero", "product", &zero)
    }));
    dashboard.add(Widget::GroupedMetrics(grouped_metrics_fixture(
        "ties", "product", &blank,
    )));
    let request = dashboard.request().unwrap();
    assert_eq!(request["aggs"]["zero"]["aggs"]["groups"]["terms"]["min_doc_count"], 0);
    let response = dashboard
        .format_response(&json!({"aggregations":{
            "descending":{"groups":{"buckets":[
                {"key":"A","doc_count":4,"avg":{"value":null}},
                {"key":"B","doc_count":2,"avg":{"value":10}},
                {"key":"C","doc_count":1,"avg":{"value":3}}
            ]}},
            "ascending":{"groups":{"buckets":[
                {"key":"A","doc_count":4,"avg":{"value":null}},
                {"key":"B","doc_count":2,"avg":{"value":10}},
                {"key":"C","doc_count":1,"avg":{"value":3}}
            ]}},
            "zero":{"groups":{"buckets":[
                {"key":"a","doc_count":9007199254740992u64},
                {"key":"z","doc_count":9007199254740993u64}
            ]},"alias_0":{"doc_count":0}},
            "ties":{"groups":{"buckets":[
                {"key":2,"doc_count":1},{"key":10,"doc_count":1},
                {"key":"10","doc_count":1},{"key":"2","doc_count":1},
                {"key":true,"doc_count":1},{"key":false,"doc_count":1},
                {"key":1.2345678901234567,"doc_count":1}
            ]}}
        }}))
        .unwrap();

    assert_eq!(grouped_row_keys(&response["descending"]), ["B", "C", "A"]);
    assert_eq!(grouped_row_keys(&response["ascending"]), ["C", "B", "A"]);
    for name in ["descending", "ascending"] {
        assert_eq!(response[name]["rows"][2]["value"], Value::Null);
        assert_eq!(response[name]["rows"][2]["metrics"]["avg"], Value::Null);
        assert_eq!(response[name]["rows"][2]["metric_populations"]["avg"]["value_count"], 0);
    }
    assert_eq!(response["descending"]["rows"][2]["metrics"]["orders"], 4);
    assert_eq!(
        response["descending"]["metrics"],
        json!([
            {"key":"orders","label":"0","metric":"count","field":""},
            {"key":"avg","label":"avg","metric":"avg","field":"amount"}
        ])
    );
    assert_eq!(grouped_row_keys(&response["zero"]), ["z", "a", "0"]);
    assert_eq!(response["zero"]["bucket_aliases"], json!({"0":["none"]}));
    assert_eq!(response["zero"]["rows"][0]["metrics"], json!({"0":9007199254740993u64}));
    assert_eq!(
        response["zero"]["rows"][0]["metric_populations"],
        json!({
            "0":{"document_count":9007199254740993u64,"value_count":9007199254740993u64,"field":""}
        })
    );
    assert_eq!(
        grouped_row_keys(&response["ties"]),
        ["2", "10", "10", "2", "true", "false", "1.2345678901234567"]
    );
    assert_eq!(
        response["ties"]["metrics"],
        json!([{"key":"count","label":"Count","metric":"count","field":""}])
    );
}

#[test]
fn grouped_metrics_keeps_metric_aggregations_and_trimmed_alias_values() {
    use sigmie::analytics::{Dashboard, GroupedMetric, GroupedMetrics, Widget};

    let count = GroupedMetric {
        key: "orders",
        label: None,
        metric: None,
    };
    let names = [
        "key",
        "metric_6b6579",
        "population_0",
        "limit",
        "pipeline_limit",
        "pipeline_limit_pipeline",
        "metric_present",
        "pipeline_metric_present",
    ];
    let metrics = names.map(|key| GroupedMetric {
        key,
        label: None,
        metric: Some(Metric::Avg("amount")),
    });
    let count_only = [count];
    let count_key = [GroupedMetric {
        key: "count",
        ..metrics[0]
    }];
    let aliases: &[(&str, &[Value])] = &[
        ("EU", &[json!("Germany")]),
        (" EU", &[json!("France")]),
        ("Inactive", &[json!(false), json!(true)]),
    ];
    let mut dashboard = Dashboard::default();
    dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
        sort_metric: "key",
        ..grouped_metrics_fixture("collisions", "product", &metrics)
    }));
    dashboard.add(Widget::GroupedMetrics(GroupedMetrics {
        sort_metric: "orders",
        bucket_aliases: aliases,
        ..grouped_metrics_fixture("trimmed", "product", &count_only)
    }));
    dashboard.add(Widget::GroupedMetrics(grouped_metrics_fixture(
        "custom_count",
        "product",
        &count_key,
    )));
    let request = dashboard.request().unwrap();

    let terms = &request["aggs"]["collisions"]["aggs"]["groups"];
    assert_eq!(
        terms["terms"]["order"],
        json!([{"pipeline_metric_present_pipeline":"desc"},{"metric_6b6579_metric":"desc"}])
    );
    let aggs = &terms["aggs"];
    assert_eq!(aggs["metric_6b6579_metric"], json!({"avg":{"field":"amount"}}));
    assert_eq!(aggs["metric_6b6579"], json!({"avg":{"field":"amount"}}));
    assert_eq!(aggs["population_0"], json!({"avg":{"field":"amount"}}));
    assert_eq!(
        aggs["population_0_population"],
        json!({"value_count":{"field":"amount"}})
    );
    assert_eq!(aggs["limit"], json!({"avg":{"field":"amount"}}));
    assert_eq!(aggs["pipeline_limit_pipeline_pipeline"]["bucket_sort"]["size"], 10);
    assert_eq!(
        request["aggs"]["custom_count"]["aggs"]["groups"]["terms"]["order"],
        json!([{"metric_present":"desc"},{"count":"desc"}])
    );

    let aggs = &request["aggs"]["trimmed"]["aggs"];
    assert_eq!(aggs["groups"]["terms"]["order"], json!({"_count":"desc"}));
    assert_eq!(
        aggs["groups"]["terms"]["exclude"],
        json!(["EU", "Germany", "France", "Inactive", false, true])
    );
    assert_eq!(
        aggs["alias_0"]["filter"]["terms"]["product"],
        json!(["EU", "Germany", "France"])
    );
    assert_eq!(
        aggs["alias_1"]["filter"]["terms"]["product"],
        json!(["Inactive", false, true])
    );
    let response = dashboard
        .format_response(&json!({"aggregations":{"trimmed":{"alias_0":{"doc_count":2}}}}))
        .unwrap();
    assert_eq!(response["trimmed"]["rows"][0]["key"], "EU");
    assert_eq!(
        response["trimmed"]["rows"][0]["source_keys"],
        json!(["EU", "Germany", "France"])
    );
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn grouped_metrics_supports_mapped_terms_and_explicit_field_counts() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{Breakdown, Dashboard, Direction, GroupedMetric, GroupedMetrics, Widget};
    use sigmie::engine::{Document, Refresh};
    use sigmie::search::Properties;

    let mappings = json!({
        "created_at":{"type":"date","format":"strict_date_optional_time_nanos"},
        "group":{"type":"keyword"},
        "code":{"type":"keyword"},
        "status":{"type":"integer"},"number":{"type":"integer"},"active":{"type":"boolean"},
        "amount":{"type":"integer"},"rank_amount":{"type":"integer"},
        "rank_group":{"type":"keyword"},"rank_value":{"type":"integer"},
        "normalized":{"type":"keyword","normalizer":"lowercase"},
        "category":{"type":"text","fields":{"keyword":{"type":"keyword","normalizer":"lowercase"}}},
        "message":{"type":"text","fields":{"keyword":{"type":"keyword","ignore_above":2}}},
        "padded":{"type":"keyword"},"tied_text":{"type":"keyword"},"tied_number":{"type":"integer"}
    });
    let (client, index) = grouped_metrics_index("terms", &mappings).await?;
    let result = async {
        let collection = client.collection(&index).with_refresh(Refresh::Immediate);
        collection.merge(&[
            Document::new(json!({"created_at":["2024-01-01","2024-01-02"],"group":"a","rank_amount":1,"rank_group":"present","rank_value":7,
                "status":200,"number":1,"active":false,"normalized":"ΟΣ","category":"A",
                "amount":[2,2,3],"message":"a long message","padded":"a","tied_text":"2","tied_number":10})),
            Document::new(json!({"created_at":"2024-01-01","group":"a","rank_amount":2,
                "status":201,"number":2,"normalized":"οσ","message":"ok","padded":" a " })),
            Document::new(json!({"created_at":"2024-01-01","group":"b","rank_amount":100,"code":["x","y"],
                "status":404,"number":3,"active":true,"normalized":"other","category":"b",
                "amount":[4,5],"padded":" a ","tied_text":"10","tied_number":2})),
            Document::new(json!({"created_at":"2024-01-02","group":"z","rank_amount":50,"rank_group":"missing"})),
        ]).await?;
        let aliases: [(&str,&[(&str,&[Value])],bool); 9] = [
            ("normalized",&[("Merged",&[json!("ΟΣ")])],false),
            ("category",&[("Combined",&[json!("A")])],false),
            ("padded",&[("Padded",&[json!(" a ")])],false),
            ("status",&[("Success",&[json!(200),json!(201)])],false),
            ("number",&[("10",&[json!(1),json!(2)])],true),
            ("overflow",&[("99999999999999",&[json!(1)])],true),
            ("opening",&[("Opening day",&[json!("2024-01-01")])],true),
            ("dates",&[("Opening day",&[json!("2024-01-01")])],false),
            ("boolean_alias",&[("Enabled",&[json!(true)])],false),
        ];
        let mut dashboard = Dashboard::default();
        dashboard.properties = Properties::from_raw(&mappings);
        for (name,bucket_aliases,aliases_only) in aliases {
            let group_by = match name {
                "overflow" => "number",
                "opening" | "dates" => "created_at",
                "boolean_alias" => "active",
                _ => name,
            };
            dashboard.add(Widget::GroupedMetrics(GroupedMetrics {bucket_aliases,aliases_only,to:"2024-01-02",
                ..grouped_metrics_fixture(name,group_by,&[])}));
        }
        for field in ["active","tied_text","tied_number"] {
            dashboard.add(Widget::GroupedMetrics(grouped_metrics_fixture(field,field,&[])));
        }
        let category_aliases: &[(&str, &[Value])] = &[("Combined", &[json!("A")])];
        dashboard.add(Widget::Breakdown(Breakdown {
            name: "category_breakdown", date_field: "created_at", from: "2024-01-01", to: "2024-01-02",
            group_by: "category", metric: Metric::CountDocumentsWith("created_at"), limit: 10.try_into()?,
            direction: Direction::Descending, bucket_aliases: category_aliases, group_type: None,
        }));
        let counts = [
            [GroupedMetric {key:"codes",label:None,metric:Some(Metric::CountValues("code"))}],
            [GroupedMetric {key:"message",label:None,metric:Some(Metric::CountValues("message"))}],
            [GroupedMetric {key:"values",label:None,metric:Some(Metric::CountValues("amount"))}],
            [GroupedMetric {key:"_count",label:None,metric:Some(Metric::Sum("rank_amount"))}],
            [GroupedMetric {key:"_key",label:None,metric:Some(Metric::Sum("rank_amount"))}],
            [GroupedMetric {key:"biggest",label:None,metric:Some(Metric::Max("rank_value"))}],
        ];
        for (i,metric) in counts.iter().enumerate() {
            let key = metric[0].key;
            let group_by = if key == "biggest" { "rank_group" } else { "group" };
            let direction = if i == counts.len() - 1 { Direction::Ascending } else { Direction::Descending };
            dashboard.add(Widget::GroupedMetrics(GroupedMetrics {sort_metric:key,limit:1.try_into()?,direction,
                ..grouped_metrics_fixture(key,group_by,metric)}));
        }
        Ok::<_,Box<dyn std::error::Error>>(dashboard.execute(&client,&index).await?)
    }.await;
    client.delete_index(&index).await?;
    let output = result?;

    assert_eq!(grouped_row_keys(&output["normalized"]), ["Merged", "other"]);
    assert_eq!(output["normalized"]["rows"][0]["count"], 2);
    assert_eq!(grouped_row_keys(&output["category"]), ["b", "Combined"]);
    assert_eq!(output["category"]["group_by"], "category.keyword");
    assert_eq!(grouped_row_keys(&output["category_breakdown"]), ["b", "Combined"]);
    assert_eq!(output["category_breakdown"]["group_by"], "category.keyword");
    assert_eq!(grouped_row_keys(&output["padded"]), ["Padded", "a"]);
    assert_eq!(output["padded"]["rows"][0]["count"], 2);
    assert_eq!(grouped_row_keys(&output["status"]), ["Success", "404"]);
    assert_eq!(output["status"]["rows"][0]["count"], 2);
    assert_eq!(output["status"]["rows"][0]["source_keys"], json!(["200", "201"]));
    assert_eq!(grouped_row_keys(&output["number"]), ["10"]);
    assert_eq!(output["number"]["rows"][0]["count"], 2);
    assert_eq!(grouped_row_keys(&output["overflow"]), ["99999999999999"]);
    assert_eq!(output["overflow"]["rows"][0]["source_keys"], json!(["1"]));
    assert_eq!(grouped_row_keys(&output["opening"]), ["Opening day"]);
    assert_eq!(output["opening"]["rows"][0]["count"], 3);
    assert_eq!(
        grouped_row_keys(&output["dates"]),
        ["Opening day", "2024-01-02T00:00:00.000Z"]
    );
    assert_eq!(grouped_row_keys(&output["active"]), ["false", "true"]);
    assert_eq!(grouped_row_keys(&output["boolean_alias"]), ["false", "Enabled"]);
    assert_eq!(output["boolean_alias"]["rows"][1]["source_keys"], json!([true]));
    assert_eq!(grouped_row_keys(&output["tied_text"]), ["10", "2"]);
    assert_eq!(grouped_row_keys(&output["tied_number"]), ["2", "10"]);

    assert_eq!(grouped_row_keys(&output["codes"]), ["b"]);
    assert_eq!(output["codes"]["rows"][0]["metrics"]["codes"], 2);
    assert_eq!(
        output["codes"]["rows"][0]["metric_populations"]["codes"],
        json!({"document_count":1,"value_count":2,"field":"code"})
    );
    assert_eq!(grouped_row_keys(&output["message"]), ["a"]);
    assert_eq!(output["message"]["rows"][0]["metrics"]["message"], 2);
    assert_eq!(
        output["message"]["rows"][0]["metric_populations"]["message"]["field"],
        "message"
    );
    assert_eq!(grouped_row_keys(&output["values"]), ["a"]);
    assert_eq!(output["values"]["rows"][0]["metrics"]["values"], 3);
    assert_eq!(grouped_row_keys(&output["_count"]), ["b"]);
    assert_eq!(grouped_row_keys(&output["_key"]), ["b"]);
    assert_eq!(grouped_row_keys(&output["biggest"]), ["present"]);
    Ok(())
}

#[test]
fn analytics_request_matches_php_contract() {
    use sigmie::analytics::{AnalyticsRequest, AnalyticsRequestError};

    let mut fixtures = include_str!("../parity/analytics/request.jsonl").lines();
    let contract: Value = serde_json::from_str(fixtures.next().unwrap()).unwrap();
    assert_eq!(json!(AnalyticsRequest::KEYS), contract["keys"]);
    assert_eq!(json!(AnalyticsRequest::WIDGETS), contract["widgets"]);
    assert_eq!(AnalyticsRequest::INTERVAL_PATTERN, contract["interval_pattern"]);

    for fixture in fixtures {
        let fixture: Value = serde_json::from_str(fixture).unwrap();
        let name = fixture["case"].as_str().unwrap();
        if fixture.get("php_only").is_some() {
            continue;
        }

        let input: Vec<(String, Value)> = serde_json::from_value(fixture["input"].clone()).unwrap();
        match fixture.get("portable_error").or_else(|| fixture.get("error")) {
            Some(expected) => {
                let error: AnalyticsRequestError = AnalyticsRequest::from_array(input).expect_err(name);
                assert_eq!(error.to_string(), expected.as_str().unwrap(), "{name}");
            }
            None => {
                let request = AnalyticsRequest::from_array(input).unwrap_or_else(|error| panic!("{name}: {error}"));
                let expected = fixture["normalized"].as_object().unwrap();
                assert_eq!(request.to_array(), expected, "{name}");
                assert!(request.to_array().keys().is_sorted(), "{name}");
                assert_eq!(request.fingerprint(), fixture["fingerprint"], "{name}");
            }
        }
    }
}

#[test]
fn bucket_aliases_keep_the_same_fingerprint_for_native_and_encoded_unsigned_ids() {
    use sigmie::analytics::AnalyticsRequest;

    let aliases = json!([{"label":"Last", "values":[u64::MAX]}]);
    for value in [Value::String(aliases.to_string()), aliases] {
        let request = json!({"widget":"breakdown", "date_field":"date", "group_by":"code", "metric":"count", "bucket_aliases":value});
        let request = AnalyticsRequest::from_array(request.as_object().unwrap().clone()).unwrap();
        assert_eq!(
            request.fingerprint(),
            "11a204815ddda4cde109de5d1212f25c4eeb9cfe501dc5a69850cfde109fae77"
        );
    }
}

#[test]
fn bucket_aliases_reject_out_of_range_decimals_in_native_or_encoded_lists() {
    use sigmie::analytics::AnalyticsRequest;

    let aliases = r#"[{"label":"large","values":[1e400]}]"#;
    let encoded = Value::String(aliases.to_owned());
    let native = serde_json::from_str::<Value>(aliases).ok();
    for aliases in [Some(encoded), native].into_iter().flatten() {
        let request = json!({"widget":"table", "date_field":"date", "bucket_aliases":aliases});
        let error = AnalyticsRequest::from_array(request.as_object().unwrap().clone()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Analytics argument [bucket_aliases] must contain only finite numbers."
        );
    }
}

#[path = "analytics/recipe.rs"]
mod recipe;

#[path = "analytics/tool.rs"]
mod tool;

#[test]
fn previous_calendar_windows_and_rolling_durations() {
    use chrono::{Duration, NaiveDateTime, TimeZone};
    use chrono_tz::Tz;
    use sigmie::analytics::Period::*;
    let noon = |date: &str, zone: Tz| {
        let local = NaiveDateTime::parse_from_str(date, "%Y-%m-%d %H:%M").unwrap();
        zone.from_local_datetime(&local).single().unwrap()
    };
    for (name, date, expected) in [
        ("America/Havana", "2024-11-03", "2024-11-03T00:00:00-04:00"),
        ("Asia/Amman", "2021-10-29", "2021-10-29T00:00:00+03:00"),
        ("Antarctica/Casey", "2023-03-09", "2023-03-09T00:00:00+11:00"),
    ] {
        let at = noon(&format!("{date} 12:00"), name.parse().unwrap());
        let start = Today.resolve(at).unwrap().0;
        assert_eq!(start.to_rfc3339(), expected);
        assert_eq!(Today.resolve(at - Duration::days(1)).unwrap().1, start);
        assert_eq!(Yesterday.resolve(at + Duration::days(1)).unwrap().0, start);
    }
    for (place, at, expected) in [
        ("America/Havana", "2015-12-12 12:00", "2015-11-01T00:00:00-04:00"),
        ("America/Asuncion", "2017-10-15 12:00", "2017-09-01T00:00:00-04:00"),
    ] {
        let local = noon(at, place.parse().unwrap());
        let (from, to) = ThisMonth.resolve(local).unwrap();
        let prior = ThisMonth.previous_start(from, to).unwrap();
        assert_eq!(prior.to_rfc3339(), expected);
        assert_eq!(LastMonth.resolve(local), Some((prior, from)));
    }
    let at = noon("2024-04-07 12:00", chrono_tz::Europe::London);
    let (from, to) = Last7Days.resolve(at).unwrap();
    let previous = Last7Days.previous_start(from, to).unwrap();
    assert_eq!(to - from, Duration::days(7));
    assert_eq!(from - previous, to - from);
}

#[test]
fn refreshed_dashboards_and_deltas_preserve_independent_scopes() {
    use sigmie::{
        analytics::{Dashboard, Widget},
        search::{Field, Properties},
    };
    let mut report = Dashboard::default();
    report.properties = Properties::new([
        Field::new("product", "category"),
        Field::new("status", "keyword"),
        Field::new("created_at", "date"),
    ]);
    let from = "2024-01-01T00:00:00+00:00";
    let to = "2024-02-01T00:00:00+00:00";
    let before = "2023-12-01T00:00:00+00:00";
    let kpi = |name, metric| Kpi {
        name,
        date_field: "created_at",
        from,
        to,
        metric,
    };
    report.add(Widget::Kpi(kpi("first", Metric::CountDocumentsWith("product"))));
    let first = report.request().unwrap();
    assert_eq!(first["query"]["bool"]["filter"][0], json!({"match_all":{}}));
    assert_eq!(
        first["aggs"]["first"]["aggs"]["metric"]["filter"]["exists"]["field"],
        "product"
    );
    report
        .add(Widget::Kpi(kpi("second", Metric::Sum("amount"))))
        .filter_string("product:'A'")
        .unwrap();
    let second = report.request().unwrap();
    assert_eq!(second, report.request().unwrap());
    assert_eq!(second["aggs"].as_object().unwrap().len(), 2);
    assert_eq!(first["aggs"].as_object().unwrap().len(), 1);
    assert!(second["query"].to_string().contains("product.keyword"));
    assert!(second["query"].to_string().contains("\"A\""));
    let paid = json!({"term":{"status":{"value":"paid"}}});
    report.add_filtered(
        Widget::Delta(kpi("revenue", Metric::Sum("amount")), before, from),
        paid.clone(),
    );
    report.add(Widget::Kpi(kpi("revenue_current", Metric::CountValues("created_at"))));
    report.add(Widget::Kpi(kpi("revenue_previous", Metric::Sum("amount"))));
    report
        .add_filtered_string(
            Widget::Delta(kpi("refunds", Metric::CountDocumentsWith("created_at")), before, from),
            "status:'refunded'",
        )
        .unwrap();
    let aggs = &report.request().unwrap()["aggs"];
    assert_eq!(aggs["revenue"]["filter"], paid);
    for (period, a, b) in [("current", from, to), ("previous", before, from)] {
        let w = &aggs["revenue"]["aggs"][period];
        let clauses = &w["filter"]["bool"]["filter"];
        assert_eq!(clauses[0]["range"]["created_at"]["gte"], a);
        assert_eq!(clauses[0]["range"]["created_at"]["lt"], b);
        assert_eq!(clauses[1], paid);
        assert_eq!(w["aggs"]["metric"], json!({"sum":{"field":"amount"}}));
    }
    assert_eq!(
        aggs["revenue_current"]["aggs"]["metric"],
        json!({"value_count":{"field":"created_at"}})
    );
    assert_eq!(
        aggs["revenue_previous"]["aggs"]["metric"],
        json!({"sum":{"field":"amount"}})
    );
    let refunds = aggs["refunds"]["aggs"]["previous"]["filter"].to_string();
    assert!(refunds.contains("refunded") && refunds.contains(before) && refunds.contains(from));
    assert!(!aggs["refunds"]["filter"].to_string().contains(to));
    let result=report.format_response(&json!({"aggregations":{"revenue":{"current":{"metric":{"value":40}},"previous":{"metric":{"value":80}}},"revenue_current":{"metric":{"value":4}},"revenue_previous":{"metric":{"value":90}}}})).unwrap();
    assert_eq!(
        (
            result["revenue"]["value"].as_i64(),
            result["revenue"]["previous"].as_i64()
        ),
        (Some(40), Some(80))
    );
    assert_eq!(result["revenue_current"]["value"], 4);
    assert_eq!(result["revenue_previous"]["value"], 90);
}

#[test]
fn filters_recompile_after_the_dashboard_mapping_changes() {
    use sigmie::{
        analytics::{Dashboard, Widget},
        search::{Field, Properties},
    };
    let mut report = Dashboard::default();
    report.properties = Properties::new([Field::new("status", "keyword")]);
    let kpi = |name| {
        Widget::Kpi(Kpi {
            name,
            date_field: "created_at",
            from: "2024-01-01",
            to: "2024-02-01",
            metric: Metric::CountDocumentsWith("created_at"),
        })
    };
    report.add(kpi("events")).filter_string("status:'paid'").unwrap();
    report.add_filtered_string(kpi("filtered"), "status:'paid'").unwrap();
    let first = report.request().unwrap();
    assert!(first["query"].to_string().contains("\"status\""));
    assert!(!first["query"].to_string().contains("status.keyword"));
    report.filters.push(json!({"term":{"plan":"monthly"}}));
    report.properties = Properties::new([Field::raw(
        "status",
        json!({"type":"text","fields":{"keyword":{"type":"keyword"}}}),
    )]);
    let second = report.request().unwrap();
    assert!(second["query"].to_string().contains("monthly"));
    assert!(second["query"].to_string().contains("status.keyword"));
    assert!(
        second["aggs"]["filtered"]["filter"]
            .to_string()
            .contains("status.keyword")
    );
}

#[test]
fn utility_analytics_totals_and_rows_keep_counts_null_deltas_and_ranking() {
    use sigmie::analytics::{Breakdown, Direction, Scopes};
    use sigmie::search::aggregation::Aggregation;

    let kpi = Kpi {
        name: "revenue",
        date_field: "created_at",
        from: "2026-06-01",
        to: "2026-06-02",
        metric: Metric::Sum("price"),
    };
    for (previous, change) in [(100, json!(50.0)), (0, Value::Null)] {
        let data = json!({"revenue":{"current":{"metric":{"value":150}},"previous":{"metric":{"value":previous}}}});
        assert_eq!(kpi.extract_delta(&data)["change_pct"], change);
    }
    let median = Kpi {
        name: "median",
        metric: Metric::Median("price"),
        ..kpi
    };
    assert_eq!(
        median.extract(&json!({"median":{"metric":{"values":{"50.0":12.5}}}}))["value"],
        12.5
    );

    let histogram = Histogram {
        name: "histogram",
        date_field: kpi.date_field,
        from: kpi.from,
        to: kpi.to,
        field: "price",
        interval: 5.try_into().unwrap(),
        metric: Some(Metric::CountDocumentsWith("id")),
    };
    let histogram_data =
        json!({"histogram":{"buckets":{"buckets":[{"key":10,"doc_count":5,"metric":{"doc_count":2}}]}}});
    assert_eq!(
        histogram.extract(&histogram_data).unwrap()["series"][0],
        json!({"label":10,"value":2,"count":5})
    );

    let scopes = Scopes::default();
    let mut ranks = Breakdown {
        name: "ranks",
        bucket_aliases: &[],
        group_type: None,
        date_field: kpi.date_field,
        from: kpi.from,
        to: kpi.to,
        group_by: "category",
        metric: kpi.metric,
        limit: 5.try_into().unwrap(),
        direction: Direction::Ascending,
    };
    for (direction, beta, expected) in [
        (Direction::Ascending, 1, "alpha"),
        (Direction::Ascending, 2, "alpha"),
        (Direction::Descending, 2, "beta"),
    ] {
        ranks.direction = direction;
        let data = json!({"ranks":{"groups":{"buckets":[
            {"key":"alpha","doc_count":2,"metric":{"value":1}},
            {"key":"beta","doc_count":1,"metric":{"value":beta}}
        ]}}});
        assert_eq!(ranks.extract(&scopes, &data)["rows"][0]["key"], expected);
    }
    assert_eq!(
        Aggregation::auto_date_histogram("created_at", 10, "day")
            .option("missing", json!(0))
            .to_raw()["auto_date_histogram"]["missing"],
        0
    );
}

#[test]
fn numeric_aliases_exclude_exact_valid_terms() {
    use sigmie::{
        analytics::{Breakdown, Direction, Scopes},
        search::Field,
    };
    let code = Field::new("code", "double");
    for (label, values, expected) in [
        ("Valid", vec![json!(7), json!([9]), json!(" ")], "7"),
        ("Close", vec![json!(1.2345678901234567)], "1.2345678901234567"),
    ] {
        let ignored = [json!(8)];
        let aliases = [(" ", ignored.as_slice()), (label, values.as_slice())];
        let rank = Breakdown {
            name: "rank",
            date_field: "date",
            from: "2024-01-01",
            to: "2024-02-01",
            bucket_aliases: &aliases,
            group_type: Some(&code),
            group_by: "code",
            metric: Metric::CountDocumentsWith("date"),
            limit: 10u32.try_into().unwrap(),
            direction: Direction::Descending,
        };
        let raw = rank.aggregation(&Scopes::default());
        let aggs = &raw["rank"]["aggs"];
        assert_eq!(aggs.as_object().unwrap().len(), 2);
        assert_eq!(aggs["groups"]["terms"]["exclude"], json!([expected]));
        assert_eq!(aggs["alias_0"]["filter"]["terms"]["code"], json!([expected]));
    }
}

#[test]
fn shared_analytics_windows_recompile_hits_widgets_and_comparisons() {
    use chrono::{DateTime, FixedOffset, TimeZone};
    use sigmie::analytics::{AnalyticsWindow, Dashboard, Period, Widget, WindowFormat};
    let date = |s: &str| DateTime::parse_from_rfc3339(s).unwrap();
    let mut report = Dashboard::default();
    let kpi = |name| Kpi {
        name,
        date_field: "date",
        from: "2024-01-01",
        to: "2024-02-01",
        metric: Metric::CountDocumentsWith("date"),
    };
    report
        .add(Widget::Kpi(kpi("events")))
        .add(Widget::Delta(kpi("delta"), "2023-12-01", "2024-01-01"));
    let from = date("2024-01-01T00:00:00Z");
    let to = date("2024-02-01T00:00:00Z");
    report.window = Some(("date", AnalyticsWindow::new(from, to).unwrap()));
    let snapshot = report.request().unwrap();
    let current = |body: &Value| body["post_filter"]["range"]["date"].clone();
    assert_eq!(current(&snapshot)["gte"], "2024-01-01T00:00:00+00:00");
    assert_eq!(current(&snapshot)["format"], "strict_date_optional_time_nanos");
    assert_eq!(snapshot["aggs"]["events"]["filter"], snapshot["post_filter"]);
    report
        .window
        .as_mut()
        .unwrap()
        .1
        .set_from(date("2024-01-02T00:00:00Z"))
        .unwrap();
    assert_eq!(current(&report.request().unwrap())["gte"], "2024-01-02T00:00:00+00:00");
    report
        .window
        .as_mut()
        .unwrap()
        .1
        .set_to(date("2024-01-31T00:00:00Z"))
        .unwrap();
    assert_eq!(current(&report.request().unwrap())["lt"], "2024-01-31T00:00:00+00:00");
    report.window.as_mut().unwrap().1.format = WindowFormat::Date;
    assert_eq!(current(&report.request().unwrap())["lt"], "2024-01-31");
    let now = chrono_tz::UTC.with_ymd_and_hms(2026, 11, 15, 12, 0, 0).unwrap();
    let w = &mut report.window.as_mut().unwrap().1;
    w.format = WindowFormat::Iso;
    w.range_at(Period::Today, now).unwrap();
    w.timezone_offset(FixedOffset::east_opt(9 * 3600).unwrap()).unwrap();
    assert_eq!(
        w.range_query("date")["range"]["date"]["gte"],
        "2026-11-15T00:00:00+09:00"
    );
    assert_eq!(
        w.range_query("date")["range"]["date"]["lt"],
        "2026-11-16T00:00:00+09:00"
    );
    w.range_at(Period::ThisMonth, now).unwrap();
    assert_eq!(
        w.previous_query("date")["range"]["date"]["gte"],
        "2026-10-01T00:00:00+00:00"
    );
    w.timezone_offset(FixedOffset::east_opt(9 * 3600).unwrap()).unwrap();
    assert_eq!(
        w.range_query("date")["range"]["date"]["gte"],
        "2026-11-01T00:00:00+09:00"
    );
    assert_eq!(
        w.range_query("date")["range"]["date"]["lt"],
        "2026-12-01T00:00:00+09:00"
    );
    w.set_bounds(date("2026-11-10T00:00:00Z"), date("2026-11-12T00:00:00Z"))
        .unwrap();
    assert_eq!(
        w.previous_query("date")["range"]["date"]["gte"],
        "2026-11-08T00:00:00+00:00"
    );
    assert_eq!(
        report.request().unwrap()["aggs"]["events"]["filter"],
        report.request().unwrap()["post_filter"]
    );
    let override_window = AnalyticsWindow::new(from, to).unwrap();
    report.window_for("events", override_window);
    let updated = report.request().unwrap();
    assert_eq!(updated["aggs"]["events"]["filter"], snapshot["post_filter"]);
    assert_ne!(updated["post_filter"], snapshot["post_filter"]);
    let w = &mut report.window.as_mut().unwrap().1;
    w.format = WindowFormat::UnixSeconds;
    assert!(
        report.request().unwrap()["aggs"]["delta"]["aggs"]["current"]["filter"]["range"]["date"]
            .get("format")
            .is_none()
    );
    assert_eq!(current(&snapshot)["lt"], "2024-02-01T00:00:00+00:00");
    report.window = None;
    assert_eq!(
        report.request().unwrap()["aggs"]["events"]["filter"],
        snapshot["post_filter"]
    );
}

#[test]
fn dashboard_delta_uses_elapsed_time_for_a_widget_period_override() {
    use chrono::TimeZone;
    use sigmie::analytics::{AnalyticsWindow, Dashboard, Period, Widget};

    let mut month = AnalyticsWindow::default();
    month
        .range_at(
            Period::ThisMonth,
            chrono_tz::UTC.with_ymd_and_hms(2024, 2, 15, 12, 0, 0).unwrap(),
        )
        .unwrap();
    let delta = |name| {
        Widget::Delta(
            Kpi {
                name,
                date_field: "date",
                from: "2024-02-01",
                to: "2024-03-01",
                metric: Metric::CountDocumentsWith("date"),
            },
            "2024-01-01",
            "2024-02-01",
        )
    };
    let mut dashboard = Dashboard::default();
    dashboard.window = Some(("date", month.clone()));
    dashboard.add(delta("dashboard_period")).add(delta("widget_period"));
    dashboard.window_for("widget_period", month);
    let aggs = &dashboard.request().unwrap()["aggs"];
    let previous_start = |name: &str| &aggs[name]["aggs"]["previous"]["filter"]["range"]["date"]["gte"];
    assert_eq!(previous_start("dashboard_period"), "2024-01-01T00:00:00+00:00");
    assert_eq!(previous_start("widget_period"), "2024-01-03T00:00:00+00:00");
}

#[test]
fn fractional_analytics_windows_preserve_precision_and_offset() {
    use chrono::{DateTime, TimeZone};
    use sigmie::analytics::{AnalyticsWindow, Dashboard, Widget, WindowFormat};
    let date = |s: &str| DateTime::parse_from_rfc3339(s).unwrap();
    let mut report = Dashboard::default();
    let kpi = |name| Kpi {
        name,
        date_field: "at",
        from: "2024-01-01",
        to: "2024-02-01",
        metric: Metric::CountDocumentsWith("at"),
    };
    report
        .add(Widget::Kpi(kpi("event")))
        .add(Widget::Delta(kpi("delta"), "2023-12-01", "2024-01-01"));
    for (from, to, format, prev, lo, hi) in [
        (
            "2024-01-01T00:00:00.250Z",
            "2024-01-01T00:00:00.900Z",
            WindowFormat::Milliseconds,
            "2023-12-31T23:59:59.600+00:00",
            "2024-01-01T00:00:00.250+00:00",
            "2024-01-01T00:00:00.900+00:00",
        ),
        (
            "2024-01-01T00:00:00Z",
            "2024-01-03T00:00:00Z",
            WindowFormat::Milliseconds,
            "2023-12-30T00:00:00.000+00:00",
            "2024-01-01T00:00:00.000+00:00",
            "2024-01-03T00:00:00.000+00:00",
        ),
        (
            "2024-01-01T00:00:00.000250Z",
            "2024-01-01T00:00:00.000900Z",
            WindowFormat::Iso,
            "2023-12-31T23:59:59.999600+00:00",
            "2024-01-01T00:00:00.000250+00:00",
            "2024-01-01T00:00:00.000900+00:00",
        ),
        (
            "2024-01-01T12:00:00.125250Z",
            "2024-01-01T12:00:00.750Z",
            WindowFormat::Iso,
            "2024-01-01T11:59:59.500500+00:00",
            "2024-01-01T12:00:00.125250+00:00",
            "2024-01-01T12:00:00.750+00:00",
        ),
    ] {
        let mut window = AnalyticsWindow::new(date(from), date(to)).unwrap();
        window.format = format;
        report.window = Some(("at", window));
        let body = report.request().unwrap();
        assert_eq!(body["post_filter"], body["aggs"]["event"]["filter"]);
        let hit = &body["post_filter"]["range"]["at"];
        assert_eq!(hit["gte"], lo);
        assert_eq!(hit["lt"], hi);
        let previous = &body["aggs"]["delta"]["aggs"]["previous"]["filter"]["range"]["at"];
        assert_eq!(previous["gte"], prev);
        assert_eq!(previous["lt"], lo);
    }
    let mut ending = AnalyticsWindow::ending_at(date("2024-01-31T12:00:00.750Z")).unwrap();
    ending.format = WindowFormat::Milliseconds;
    assert_eq!(
        ending.range_query("at")["range"]["at"]["gte"],
        "2024-01-01T12:00:00.750+00:00"
    );
    assert_eq!(
        ending.range_query("at")["range"]["at"]["lt"],
        "2024-01-31T12:00:00.750+00:00"
    );
    let paris = chrono_tz::Europe::Paris
        .with_ymd_and_hms(1900, 1, 1, 12, 0, 0)
        .unwrap()
        .fixed_offset();
    let historic = AnalyticsWindow::new(paris, paris + chrono::Duration::days(1)).unwrap();
    assert_eq!(
        historic.range_query("at")["range"]["at"]["gte"],
        "1900-01-01T11:50:39+00:00"
    );
    let default = AnalyticsWindow::default();
    let range = default.range_query("at");
    assert!(range["range"]["at"]["gte"].as_str().unwrap().ends_with("+00:00"));
    assert!(range["range"]["at"]["lt"].as_str().unwrap().ends_with("+00:00"));
}

#[test]
fn mapped_object_breakdowns_use_complete_keyword_paths() {
    use sigmie::{
        analytics::{Breakdown, Dashboard, Direction, Widget},
        search::Properties,
    };
    let text = json!({"type":"text","fields":{"keyword":{"type":"keyword"}}});
    let mut report = Dashboard::default();
    report.properties =
        Properties::from_raw(&json!({"date":{"type":"date"},"contact":{"properties":{"name":text,"role":text}}}));
    for (name, field) in [("by_name", "contact.name"), ("by_role", "contact.role")] {
        report.add(Widget::Breakdown(Breakdown {
            name,
            date_field: "date",
            from: "2024-01-01",
            to: "2024-02-01",
            bucket_aliases: &[],
            group_type: None,
            group_by: field,
            metric: Metric::CountDocumentsWith("date"),
            limit: 10u32.try_into().unwrap(),
            direction: Direction::Descending,
        }));
    }
    let body = report.request().unwrap();
    assert_eq!(
        body["aggs"]["by_name"]["aggs"]["groups"]["terms"]["field"],
        "contact.name.keyword"
    );
    assert_eq!(
        body["aggs"]["by_role"]["aggs"]["groups"]["terms"]["field"],
        "contact.role.keyword"
    );
}

#[test]
fn percentile_json_preserves_requested_order_and_close_decimal_keys() {
    use sigmie::analytics::{Dashboard, Widget};
    for (cuts, values, expected) in [
        (
            vec![90., 12.5, 100., 0.],
            json!({"0.0":5,"12.5":7,"90.0":12,"100.0":20}),
            r#""percentiles":{"90":12,"12.5":7,"100":20,"0":5}"#,
        ),
        (
            vec![50.00000000000001, 50.],
            json!({"50.0":3,"50.00000000000001":4}),
            r#""percentiles":{"50.00000000000001":4,"50":3}"#,
        ),
        (
            vec![0.00001, 50.],
            json!({"1.0E-5":1,"50.0":3}),
            r#""percentiles":{"1.0e-5":1,"50":3}"#,
        ),
    ] {
        let mut report = Dashboard::default();
        report.add(Widget::Summary(NumericSummary {
            name: "duration",
            date_field: "date",
            from: "2024-01-01",
            to: "2024-02-01",
            field: "amount",
            kind: SummaryKind::Percentiles(&cuts),
        }));
        let raw = json!({"aggregations":{"duration":{"metric":{"values":values}}}});
        let encoded = report.format_response_json(&raw).unwrap();
        assert!(encoded.contains(expected), "{encoded}");
        assert_eq!(
            serde_json::from_str::<Value>(&encoded).unwrap(),
            report.format_response(&raw).unwrap()
        );
    }
}

#[test]
fn dashboard_returns_hit_metadata_and_preserves_widget_order() {
    use sigmie::analytics::{Dashboard, Widget};

    let kpi = |name| {
        Widget::Kpi(Kpi {
            name,
            date_field: "date",
            from: "2024-01-01",
            to: "2024-01-02",
            metric: Metric::Sum("amount"),
        })
    };
    let mut report = Dashboard::default();
    report.add(kpi("z")).add(kpi("a")).add(kpi("z"));
    let hit = json!({"_id":"1","_source":{"0":"paid"}});
    let raw = json!({"took":5,"timed_out":false,"hits":{"total":{"value":1,"relation":"eq"},"hits":[hit]}});
    let result = report.format_response_with_hits(&raw).unwrap();
    assert_eq!(result["took"], 5);
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["hits"], raw["hits"]);
    assert_eq!(
        result["widgets"].as_object().unwrap().keys().collect::<Vec<_>>(),
        ["z", "a"]
    );
    let encoded = report.format_response_json(&raw).unwrap();
    assert!(encoded.starts_with(r#"{"z":"#), "{encoded}");
}

#[test]
fn dashboard_formats_incomplete_supplied_responses_like_php() {
    use sigmie::analytics::{Dashboard, Widget};

    let oracle: Value = serde_json::from_str(include_str!("../parity/analytics/windows.json")).unwrap();
    let mut report = Dashboard::default();
    report.add(Widget::Kpi(Kpi {
        name: "value",
        date_field: "date",
        from: "2024-01-01",
        to: "2024-01-02",
        metric: Metric::Sum("amount"),
    }));

    for (name, case) in oracle["status"].as_object().unwrap() {
        let response = &case["payload"];
        assert_eq!(
            report.format_response_with_hits(response).unwrap(),
            case["offline"],
            "{name}"
        );
        assert_eq!(
            report.format_response(response).unwrap(),
            case["offline"]["widgets"],
            "{name}"
        );
        let json = report.format_response_json(response).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&json).unwrap(),
            case["offline"]["widgets"],
            "{name}"
        );
    }

    let result = report
        .format_response_with_hits(&json!({"hits":null,"took":null,"timed_out":null}))
        .unwrap();
    assert_eq!(result["hits"], json!([]));
    assert_eq!(result["took"], Value::Null);
    assert_eq!(result["timed_out"], false);
}

#[test]
fn dashboard_rejects_unreadable_nested_fields_from_its_mapping() {
    use sigmie::{
        analytics::{Dashboard, Widget},
        search::Properties,
    };

    let mut report = Dashboard::default();
    report.properties = Properties::from_raw(&json!({
        "date":{"type":"date"},
        "tickets":{"type":"nested","properties":{
            "replies":{"type":"nested","properties":{"minutes":{"type":"integer"}}}
        }}
    }));
    let kpi = |date_field, field| {
        Widget::Kpi(Kpi {
            name: "total",
            date_field,
            from: "2024-01-01",
            to: "2024-01-02",
            metric: Metric::Sum(field),
        })
    };
    report.add(kpi("tickets.unmapped_date", "amount"));
    assert_eq!(
        report.request().unwrap_err(),
        "Analytics timeline [tickets.unmapped_date] is inside nested documents. The timeline must be a date field of the document."
    );
    report.add(kpi("date", "tickets.replies.minutes"));
    assert_eq!(
        report.request().unwrap_err(),
        "Analytics field [tickets.replies.minutes] is in nested documents inside other nested documents. Widgets read one nested level."
    );
}

#[test]
fn dashboard_maps_text_dimensions_and_distinct_metrics() {
    use sigmie::{
        analytics::{Dashboard, GroupedTrend, Heatmap, Retention, Widget},
        search::Properties,
    };

    let mut report = Dashboard::default();
    report.properties = Properties::from_raw(&json!({
        "date":{"type":"date"},
        "label":{"type":"text","fields":{"keyword":{"type":"keyword"}}}
    }));
    let trend = Trend {
        name: "grouped",
        date_field: "date",
        from: "2024-01-01T00:00:00Z".parse().unwrap(),
        to: "2024-01-02T00:00:00Z".parse().unwrap(),
        metric: Metric::Unique("label"),
        interval: Interval::Day,
        time_zone: None,
        min_doc_count: 0,
    };
    let (from, to) = ("2024-01-01", "2024-01-02");
    report.add(Widget::Kpi(Kpi {
        name: "unique",
        date_field: "date",
        from,
        to,
        metric: Metric::Unique("label"),
    }));
    report.add(Widget::Heatmap(Heatmap {
        name: "heatmap",
        date_field: "date",
        from,
        to,
        row_field: "label",
        col_field: "label",
        metric: Metric::CountDocumentsWith("date"),
        row_limit: 1.try_into().unwrap(),
        col_limit: 1.try_into().unwrap(),
    }));
    report.add(Widget::Retention(Retention {
        name: "retention",
        date_field: "date",
        from: trend.from,
        to: trend.to,
        cohort_field: "date",
        id_field: "label",
        interval: Interval::Day,
        cohort_time_zone: None,
        time_zone: None,
    }));
    report.add(Widget::GroupedTrend(GroupedTrend {
        trend,
        group_by: "label",
        limit: 1.try_into().unwrap(),
    }));
    let body = report.request().unwrap();
    for (name, path) in [
        ("unique", "/aggs/metric/cardinality/field"),
        ("grouped", "/aggs/groups/terms/field"),
        ("grouped", "/aggs/groups/aggs/series/aggs/metric/cardinality/field"),
        ("heatmap", "/aggs/rows/terms/field"),
        ("heatmap", "/aggs/rows/aggs/cols/terms/field"),
        ("retention", "/aggs/cohorts/aggs/size/cardinality/field"),
    ] {
        assert_eq!(
            body["aggs"][name].pointer(path),
            Some(&json!("label.keyword")),
            "{name}{path}"
        );
    }
    let results = report.format_response(&json!({})).unwrap();
    assert_eq!(results["unique"]["field"], "label.keyword");
    assert_eq!(results["grouped"]["group_by"], "label.keyword");
    assert_eq!(results["heatmap"]["row_field"], "label.keyword");
}

fn php_custom_windows() -> serde_json::Map<String, Value> {
    let oracle: Value = serde_json::from_str(include_str!("../parity/analytics/windows.json")).unwrap();
    oracle["windows"].as_object().unwrap().clone()
}

fn dashboard_with_custom_format(case: &Value) -> sigmie::analytics::Dashboard<'static> {
    use sigmie::analytics::{AnalyticsWindow, Dashboard, Widget, WindowFormat};
    use sigmie::search::Properties;

    let from = case["from"].as_str().unwrap().parse().unwrap();
    let to = case["to"].as_str().unwrap().parse().unwrap();
    let mut window = AnalyticsWindow::new(from, to).unwrap();
    if let Some(zone) = case["zone"].as_str() {
        window.timezone(zone.parse().unwrap()).unwrap();
    }
    window.format = WindowFormat::custom(case["format"].as_str().unwrap()).unwrap();
    let mut dashboard = Dashboard::default();
    dashboard.properties = Properties::from_raw(&case["mapping"]);
    dashboard.window = Some(("date", window.clone()));
    dashboard.window_for("delta", window);
    dashboard.search(|options| {
        options.insert("size".into(), json!(20));
    });
    dashboard.add(Widget::Delta(
        Kpi {
            name: "delta",
            metric: Metric::Sum("amount"),
            date_field: "date",
            from: "",
            to: "",
        },
        "",
        "",
    ));
    dashboard.add(Widget::Trend(Trend {
        name: "trend",
        metric: Metric::CountDocumentsWith("date"),
        date_field: "date",
        from,
        to,
        interval: match case["interval"].as_str().unwrap() {
            "Day" => Interval::Day,
            "Hour" => Interval::Hour,
            "Month" => Interval::Month,
            interval => panic!("unexpected fixture interval {interval}"),
        },
        time_zone: None,
        min_doc_count: 0,
    }));
    dashboard
}

#[test]
fn custom_window_requests_match_php_ranges_and_histogram_clipping() {
    use sigmie::analytics::WindowFormat;

    for (name, case) in php_custom_windows() {
        let request = dashboard_with_custom_format(&case).request().unwrap();
        let current = &request["post_filter"]["range"]["date"];
        let previous = &request["aggs"]["delta"]["aggs"]["previous"]["filter"]["range"]["date"];
        for (range, expected) in [(current, &case["post_filter"]), (previous, &case["previous"])] {
            assert_eq!(range, &json!({"gte":expected["gte"],"lt":expected["lt"]}), "{name}");
        }
        let histogram = &request["aggs"]["trend"]["aggs"]["series"]["date_histogram"];
        assert_eq!(histogram["script"]["params"], case["trend"], "{name}");
        assert_eq!(histogram["extended_bounds"], case["extended_bounds"], "{name}");
        assert_eq!(histogram["time_zone"], case["histogram_time_zone"], "{name}");
    }
    assert!(WindowFormat::custom("Y-m-d\\").is_err());
    assert!(WindowFormat::custom("Y\0m").is_err());
}

#[test]
fn custom_window_patterns_match_php_render_and_parse() {
    use chrono::{DateTime, Duration, FixedOffset};
    use sigmie::analytics::{AnalyticsWindow, WindowFormat};

    let oracle: Value = serde_json::from_str(include_str!("../parity/analytics/windows.json")).unwrap();
    for case in oracle["patterns"].as_array().unwrap() {
        let (seconds, micros) = (case["timestamp"].as_i64().unwrap(), case["micros"].as_u64().unwrap());
        let from = DateTime::from_timestamp(seconds, micros as u32 * 1000)
            .unwrap()
            .fixed_offset();
        let mut window = AnalyticsWindow::new(from, from + Duration::days(1)).unwrap();
        let zone = case["zone"].as_str().unwrap();
        if let Ok(named) = zone.parse() {
            window.timezone(named).unwrap();
        } else {
            let offset = case["offset"].as_i64().unwrap() as i32;
            window.timezone_offset(FixedOffset::east_opt(offset).unwrap()).unwrap();
        }
        let format = case["format"].as_str().unwrap();
        window.format = WindowFormat::custom(format).unwrap_or_else(|error| panic!("{zone} {format}: {error}"));
        assert_eq!(
            window.range_query("date")["range"]["date"]["gte"],
            case["text"],
            "{zone} {format}"
        );
        let (bound, _) = window.bounds();
        assert_eq!(
            (json!(bound.timestamp()), json!(bound.timestamp_subsec_micros())),
            (case["bound_timestamp"].clone(), case["bound_micros"].clone()),
            "{zone} {format}"
        );
    }
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn custom_window_dashboard_hits_and_widgets_match_php() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::engine::{Document, Refresh};

    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    for (i, (name, case)) in php_custom_windows().into_iter().enumerate() {
        let index = format!("sigmie-custom-windows-{}-{nonce}-{i}", std::process::id());
        client
            .create_index(
                &index,
                &json!({"number_of_shards":1,"number_of_replicas":0}),
                &json!({"properties":case["mapping"]}),
            )
            .await?;
        let result = async {
            let docs: Vec<_> = case["docs"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(i, doc)| Document::new(doc.clone()).with_id((i + 1).to_string()))
                .collect();
            client
                .collection(&index)
                .with_refresh(Refresh::Immediate)
                .merge(&docs)
                .await?;
            dashboard_with_custom_format(&case)
                .execute_with_hits(&client, &index)
                .await
        }
        .await;
        client.delete_index(&index).await?;
        let result = result?;
        let mut ids: Vec<_> = result["hits"]["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["_id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(json!(ids), case["ids"], "{name}");
        let diff = json_fixture::diff_with(&case["widgets"], &result["widgets"], "", &|_, e, a| {
            json_fixture::php_integral_float(e, a)
        });
        assert!(diff.is_none(), "{name}: {diff:?}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn dashboard_calendar_days_align_hits_and_time_buckets() -> Result<(), Box<dyn std::error::Error>> {
    use chrono::TimeZone;
    use sigmie::{
        SigmieIndex,
        analytics::{AnalyticsWindow, Period, Widget},
        engine::{Document, Refresh},
        search::Properties,
    };

    let mappings = json!({"date":{"type":"date","meta":{"type":"date"}},"amount":{"type":"integer"}});
    let (client, name) = grouped_metrics_index("dashboard-days", &mappings).await?;
    let result = async {
        client
            .collection(&name)
            .with_refresh(Refresh::Immediate)
            .merge(&[
                Document::new(json!({"date":"2024-01-01","amount":7})),
                Document::new(json!({"date":"2024-01-02","amount":12})),
            ])
            .await?;
        let index = SigmieIndex::new(client.clone(), &name, Properties::from_raw(&mappings))?;
        let from = "2024-01-01T00:00:00Z".parse()?;
        let to = "2024-01-02T00:00:00Z".parse()?;
        let mut window = AnalyticsWindow::new(from, to)?;
        window.range_at(
            Period::Today,
            chrono_tz::America::New_York
                .with_ymd_and_hms(2024, 1, 1, 12, 0, 0)
                .unwrap(),
        )?;
        let mut dashboard = index.analytics();
        dashboard.window = Some(("date", window));
        dashboard.search(|request| {
            request.insert("size".into(), json!(10));
        });
        dashboard.add(Widget::Trend(Trend {
            name: "daily",
            date_field: "date",
            from,
            to,
            metric: Metric::Sum("amount"),
            interval: Interval::Day,
            time_zone: Some("America/New_York"),
            min_doc_count: 0,
        }));
        Ok::<_, Box<dyn std::error::Error>>(dashboard.execute_with_hits(&client, &name).await?)
    }
    .await;
    client.delete_index(&name).await?;
    let result = result?;
    assert_eq!(result["hits"]["total"]["value"], 1, "{result}");
    assert_eq!(result["hits"]["hits"][0]["_source"]["date"], "2024-01-01");
    let series = result["widgets"]["daily"]["series"].as_array().unwrap();
    assert_eq!(series.len(), 1);
    assert_eq!(series[0]["label"], "2024-01-01T00:00:00.000Z");
    assert_eq!(series[0]["value"].as_f64(), Some(7.));
    Ok(())
}

#[test]
fn nested_item_filters_propagate_from_raw_dashboard_and_widget_filters() {
    use sigmie::{
        analytics::{Dashboard, Kpi, Metric, Widget},
        search::{Field, Properties, query},
    };
    let props = Properties::new([
        Field::new("created_at", "date"),
        Field::container(
            "items",
            "nested",
            Properties::new([Field::new("tenant_id", "keyword"), Field::new("amount", "integer")]),
        ),
    ]);
    let scope = query::nested("items", query::term("items.tenant_id", "acme"));
    let widget_filter = query::nested("items", query::range("items.amount", [(">", json!(5))]));
    let mut dashboard = Dashboard::default();
    dashboard.properties = props;
    dashboard.filters.push(scope.clone());
    dashboard.add(Widget::Kpi(Kpi {
        name: "total",
        date_field: "created_at",
        from: "2026-01-01",
        to: "2026-02-01",
        metric: Metric::Sum("items.amount"),
    }));
    dashboard.add_filtered(
        Widget::Kpi(Kpi {
            name: "large",
            date_field: "created_at",
            from: "2026-01-01",
            to: "2026-02-01",
            metric: Metric::Sum("items.amount"),
        }),
        widget_filter,
    );

    let req = dashboard.request().unwrap();
    // Global raw nested filter must appear inside nested.items -> items.
    let total_items = req
        .pointer("/aggs/total/aggs/nested.items/aggs/items/filter")
        .expect("global nested filter must propagate to nested.items");
    assert_eq!(total_items, &query::term("items.tenant_id", "acme"));

    // Per-widget raw nested filter (add_filtered) must combine with global item filter inside nested.items -> items.
    let large_items = req
        .pointer("/aggs/large/aggs/nested.items/aggs/items/filter")
        .expect("widget raw nested filter must propagate to nested.items");
    assert!(large_items.to_string().contains("items.tenant_id"), "{large_items}");
    assert!(large_items.to_string().contains("items.amount"), "{large_items}");

    let formatted = dashboard
        .format_response(&json!({
            "aggregations": {
                "total": {"doc_count": 1, "nested.items": {"doc_count": 2, "items": {"doc_count": 1, "metric": {"value": 10.0}}}},
                "large": {"doc_count": 1, "nested.items": {"doc_count": 2, "items": {"doc_count": 1, "metric": {"value": 10.0}}}}
            }
        }))
        .unwrap();
    assert_eq!(formatted["total"]["value"], 10.0);
    assert_eq!(formatted["large"]["value"], 10.0);
}

#[test]
fn retention_mixed_timezone_preserves_period_zero_and_uses_date_string() {
    use chrono::DateTime;
    use sigmie::analytics::{Interval, Retention, Scopes};

    // #9: Calendar-day Date cohort (UTC midnight) + DateTime activity in +09:00 must keep period 0.
    let from = DateTime::parse_from_rfc3339("2026-01-10T00:00:00+09:00").unwrap();
    let to = DateTime::parse_from_rfc3339("2026-01-12T00:00:00+09:00").unwrap();
    let retention = Retention {
        name: "ret",
        date_field: "event_at",
        from,
        to,
        cohort_field: "signup_date",
        id_field: "user_id",
        interval: Interval::Day,
        cohort_time_zone: None,
        time_zone: Some("+09:00"),
    };
    let extracted = retention.extract(
        &Scopes::default(),
        &json!({
            "ret": {
                "cohorts": {
                    "buckets": [{
                        "key": 1768003200000_i64,
                        "key_as_string": "2026-01-10T00:00:00.000Z",
                        "size": {"value": 5},
                        "periods": {
                            "buckets": [
                                {"key": 1767884400000_i64, "key_as_string": "2026-01-09T00:00:00.000+09:00", "users": {"value": 1}},
                                {"key": 1767970800000_i64, "key_as_string": "2026-01-10T00:00:00.000+09:00", "users": {"value": 5}},
                                {"key": 1768057200000_i64, "key_as_string": "2026-01-11T00:00:00.000+09:00", "users": {"value": 3}}
                            ]
                        }
                    }]
                }
            }
        }),
    );
    let periods = extracted["cohorts"][0]["periods"].as_array().unwrap();
    assert_eq!(periods.len(), 2, "{extracted}");
    assert_eq!(periods[0]["label"], "2026-01-10T00:00:00.000+09:00");
    assert_eq!(periods[0]["value"], 5);
    assert_eq!(periods[1]["label"], "2026-01-11T00:00:00.000+09:00");
    assert_eq!(periods[1]["value"], 3);

    // #35: Expanded-year bounds use date_string() with fractional seconds matching date_format().
    let expanded_from = chrono::NaiveDate::from_ymd_opt(10000, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .fixed_offset();
    let expanded_to = chrono::NaiveDate::from_ymd_opt(10000, 1, 2)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .fixed_offset();
    let expanded = Retention {
        from: expanded_from,
        to: expanded_to,
        ..retention
    };
    let agg = expanded.aggregation(&Scopes::default()).unwrap();
    let range = &agg["ret"]["filter"]["range"]["event_at"];
    assert_eq!(range["gte"], "+10000-01-01T00:00:00.000000+00:00");
    assert_eq!(range["lt"], "+10000-01-02T00:00:00.000000+00:00");
    assert_eq!(range["format"], "uuuu-MM-dd'T'HH:mm:ss.SSSSSSXXX");
}

#[test]
fn table_sort_validates_unmapped_direction_and_allows_geo_bracket_spaces() {
    use sigmie::{
        analytics::Table,
        engine::SourceFilter,
        search::{Field, Properties},
    };
    let empty = Properties::default();
    let make = |sort: &'static str| Table {
        name: "rows",
        date_field: "created_at",
        from: "2026-01-01",
        to: "2026-02-01",
        limit: 5,
        source: SourceFilter::default(),
        sort: Some(sort),
    };
    for bad in ["missing:bogus", ":asc", "", "   "] {
        assert!(make(bad).aggregation(&empty).is_err(), "expected error for {bad:?}");
    }
    let geo_props = Properties::new([Field::new("location", "geo_point")]);
    let agg = make("location[10, 20]:km:asc").aggregation(&geo_props).unwrap();
    assert_eq!(
        agg["rows"]["aggs"]["hits"]["top_hits"]["sort"][0]["_geo_distance"]["location"],
        json!({"lat": 10.0, "lon": 20.0})
    );
}
