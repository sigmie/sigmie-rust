use crate::analytics_client;
use crate::json_fixture::{diff, diff_with, php_integral_float};
use serde_json::{Value, json};
use sigmie::{
    SigmieIndex,
    ai::{IndexTool, IndexTools},
    analytics::AnalyticsRequest,
    engine::{Client, Document, Engine, Refresh},
    search::{Field, Properties},
};

fn normalizers(mapping: &Value) -> Value {
    fn visit(field: &Value, n: &mut Value) {
        if let Some(name) = field["normalizer"].as_str() {
            n[name] = json!({"type":"custom","filter":["lowercase"]});
        }
        for children in ["properties", "fields"] {
            for child in field[children].as_object().into_iter().flat_map(|o| o.values()) {
                visit(child, n);
            }
        }
    }
    let mut normalizers = json!({});
    for field in mapping.as_object().unwrap().values() {
        visit(field, &mut normalizers);
    }
    normalizers
}

fn php_analytics_number(path: &str, expected: &Value, actual: &Value) -> bool {
    let path: Vec<_> = path.split('/').collect();
    let metric = matches!(
        path.as_slice(),
        [
            "",
            "ok",
            "avg" | "max" | "min" | "sum" | "value" | "previous" | "change_pct"
        ] | ["", "ok", "percentiles", _]
            | ["", "ok", "hits", "hits", _, "_score"]
            | ["", "ok", "hits", "max_score"]
            | ["", "ok", "result", "value" | "previous"]
            | ["", "ok", "result", "series", _, "value"]
            | ["", "ok", "series", _, "label" | "value"]
            | ["", "ok", "groups", _, "series", _, "value"]
            | ["", "ok", "buckets", _, "label"]
            | ["", "ok", "rows", _, "key" | "value"]
            | ["", "ok", "rows", _, "metrics", "avg_amount" | "hours"]
            | ["", "ok", "rows", _, "cells", _, "value"]
            | ["", "ok", "steps", _, "conversion" | "step_conversion"]
    );
    metric && php_integral_float(expected, actual)
}

async fn replay(client: &Client, index_name: &str, row: &Value) -> Result<Value, String> {
    let props = Properties::new(row["field_order"].as_array().unwrap().iter().map(|name| {
        let name = name.as_str().unwrap();
        Field::raw(name, row["mapping"][name].clone())
    }));
    let defs = normalizers(&row["mapping"]);
    let index = SigmieIndex::new(client.clone(), index_name, props).unwrap();
    client
        .create_index(
            index_name,
            &json!({"number_of_shards":1,"number_of_replicas":0,"analysis":{"normalizer":defs}}),
            &json!({"properties":row["mapping"]}),
        )
        .await
        .unwrap();
    let mut seed = row["docs"].as_array().unwrap().clone();
    if row["args"]["range"] == "this_month" {
        seed.last_mut().unwrap()["created_at"] = json!(
            chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
                .date_naive()
                .to_string()
        );
    }
    let docs = seed
        .into_iter()
        .enumerate()
        .map(|(i, d)| Document::new(d).with_id((i + 1).to_string()))
        .collect::<Vec<_>>();
    client
        .collection(index_name)
        .with_refresh(Refresh::Immediate)
        .merge(&docs)
        .await
        .unwrap();
    let private = row["private"].as_array().unwrap().iter().map(|v| v.as_str().unwrap());
    let tools = IndexTools::new(&index)
        .with_private_fields(private)
        .with_base_filters(row["scope"].as_str().unwrap())
        .unwrap();
    let mut result = tools
        .result(IndexTool::Analytics, &row["args"])
        .await
        .map_err(|e| e.to_string());
    if let Ok(value) = &mut result
        && let Some(hits) = value.pointer_mut("/hits/hits").and_then(Value::as_array_mut)
    {
        for hit in hits {
            hit.as_object_mut().unwrap().remove("_index");
        }
    }
    result
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn php_tool_results() {
    let client = analytics_client().unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut failures = Vec::new();
    let captured = match std::env::var("SIGMIE_TEST_ANALYTICS_ORACLE") {
        Ok(path) => std::fs::read_to_string(path).unwrap(),
        Err(std::env::VarError::NotPresent) => include_str!("../../parity/analytics/tool.jsonl").to_owned(),
        Err(error) => panic!("{error}"),
    };
    assert!(!captured.is_empty());
    for (i, line) in captured.lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let name = format!("sigmie-analytics-tool-{}-{nonce}-{i}", std::process::id());
        let res = replay(&client, &name, &row).await;
        client.delete_index(&name).await.unwrap();
        let error = match res {
            Ok(actual) => match row.get("ok") {
                Some(expected) => diff_with(expected, &actual, "/ok", &php_analytics_number),
                None => Some(format!("$/error: expected {}, got {actual}", row["error"])),
            },
            Err(error) => diff(&row["error"], &json!(error), "/error"),
        };
        if let Some(error) = error {
            failures.push(format!("{} {} {error}", i + 1, row["case"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn metadata_uses_public_fields_and_encodes_examples() {
    let client = Client::new("http://127.0.0.1:9277", Engine::Elasticsearch).unwrap();
    let props = Properties::new([
        Field::new("created_at", "date_nanos"),
        Field::new("price\"usd", "number"),
        Field::new("order\\state", "keyword"),
        Field::new("story", "long_text"),
        Field::new("salary", "double"),
        Field::new("location", "geo_point"),
        Field::raw(
            "meta",
            json!({"properties":{"observed_at":{"type":"date"},"score":{"type":"double"}}}),
        ),
    ]);
    let other = SigmieIndex::new(client.clone(), "products", props.clone()).unwrap();
    let index = SigmieIndex::new(client, "orders", props).unwrap();
    let tools = IndexTools::new(&index).with_private_fields(["salary"]);
    let mut names = std::collections::BTreeSet::new();
    for suite in [&tools, &IndexTools::new(&other)] {
        for tool in IndexTool::ALL {
            assert!(names.insert(suite.name(tool)));
        }
    }
    assert!(IndexTool::ALL.contains(&IndexTool::Analytics));
    assert_eq!(tools.name(IndexTool::Analytics), "analytics_orders");
    let schema = tools.schema(IndexTool::Analytics);
    let keys = schema["required"].as_array().unwrap();
    for key in AnalyticsRequest::KEYS {
        assert!(keys.contains(&json!(key)));
        let prop = &schema["properties"][key];
        if matches!(*key, "widget" | "date_field") {
            assert_eq!(prop["type"], "string");
        } else {
            assert!(prop["type"].as_array().unwrap().contains(&json!("null")));
        }
    }
    assert_eq!(schema["properties"]["widget"]["enum"], json!(AnalyticsRequest::WIDGETS));
    for (key, min, max) in [
        ("limit", 1, Some(100)),
        ("hit_limit", 1, Some(100)),
        ("precision", 1, Some(12)),
        ("timezone_offset", -840, Some(840)),
        ("include_hits", 0, Some(1)),
        ("bucket_aliases_only", 0, Some(1)),
        ("bucket_size", 1, None),
        ("min_count", 0, None),
        ("min_doc_count", 0, None),
    ] {
        assert_eq!(schema["properties"][key]["minimum"], min);
        assert_eq!(schema["properties"][key]["maximum"].as_i64(), max);
    }
    assert!(
        schema["properties"]["metric"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("unique"))
    );
    assert!(
        schema["properties"]["range"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("today"))
    );
    for key in ["metric", "range"] {
        assert!(
            schema["properties"][key]["enum"]
                .as_array()
                .unwrap()
                .contains(&Value::Null)
        );
    }
    for (field, phrase) in [
        ("bucket_size", "histogram_metric"),
        ("field", "keyword or numeric field for unique"),
    ] {
        assert!(
            schema["properties"][field]["description"]
                .as_str()
                .unwrap()
                .contains(phrase)
        );
    }
    let d = tools.description(IndexTool::Analytics);
    assert!(
        d.lines()
            .any(|line| line == r"Keyword fields for `group_by` / `row_field` / `col_field` / `id_field`: order\state")
    );
    assert!(d.contains("meta.observed_at") && d.contains("meta.score"));
    assert!(d.contains("Timeline fields for `date_field`: created_at"));
    for phrase in [
        "Choosing a widget",
        "daily / weekly / monthly / hourly",
        "bucket word means a series",
        "with no bucket word",
        "top N",
        "include_hits",
        "hit_filters",
        "bucket_aliases",
        "Examples (",
    ] {
        assert!(d.contains(phrase), "{phrase}");
    }
    let mut widgets = std::collections::BTreeSet::new();
    for line in d.split("Examples (").nth(1).unwrap().lines().skip(1) {
        let (label, value) = line.split_once(": ").unwrap();
        let args: Value = serde_json::from_str(value).unwrap();
        widgets.insert(args["widget"].as_str().unwrap().to_owned());
        assert_eq!(args["date_field"], "created_at");
        if label.contains("two metrics") {
            let rows: Value = serde_json::from_str(args["metrics"].as_str().unwrap()).unwrap();
            assert_eq!(rows[1]["field"], "price\"usd");
        }
        if label.contains("conversion funnel") {
            let rows: Value = serde_json::from_str(args["steps"].as_str().unwrap()).unwrap();
            assert_eq!(rows[0]["filter"], "order\\state:'a'");
        }
        if args["widget"] == "union_breakdown" {
            assert_eq!(args["group_by_fields"], "order\\state,<second_keyword_field>");
        }
        assert!(!value.contains("salary") && !value.contains("story"));
    }
    assert_eq!(widgets.len(), 18);
}

#[test]
fn recipe_recognizes_unicode_spaced_output_fields() {
    let properties = Properties::new([
        Field::new("created_at", "date"),
        Field::new("עיר", "keyword"),
        Field::new("τιμή", "double"),
    ]);
    let recipe = sigmie::analytics::QueryRecipe::from_array(&json!({
        "dataset":"events", "template":{"widget":"table","date_field":"created_at","fields":"עיר,　τιμή"}
    }))
    .unwrap();
    recipe.validate_against(&properties).unwrap();
}

#[test]
fn metric_response_edges() {
    use sigmie::analytics::{Interval, Kpi, Metric, NumericSummary, SummaryKind, Trend};
    let kpi = Kpi {
        name: "amount",
        date_field: "date",
        from: "2024-01-01",
        to: "2024-01-03",
        metric: Metric::Sum("amount"),
    };
    let value = kpi.extract(&json!({"amount":{"doc_count":2,"metric":{"value":"Infinity"}}}));
    assert_eq!(value["count"], 2);
    assert_eq!(value["value"], Value::Null);
    for (previous, current, expected) in [
        (1.0, 1e308, None),
        (1e308, -1e308, Some(-200.0)),
        (-100.0, -50.0, Some(50.0)),
        (-100.0, 100.0, Some(200.0)),
        (-100.0, -150.0, Some(-50.0)),
        (100.0, 50.0, Some(-50.0)),
    ] {
        let row = kpi.extract_delta(
            &json!({"amount":{"current":{"metric":{"value":current}},"previous":{"metric":{"value":previous}}}}),
        );
        assert_eq!(row["change_pct"], json!(expected));
    }
    let stats = NumericSummary {
        name: "amount",
        date_field: "date",
        from: kpi.from,
        to: kpi.to,
        field: "amount",
        kind: SummaryKind::Stats,
    };
    assert_eq!(
        stats.extract(
            &json!({"amount":{"stats":{"count":2,"min":1e308,"max":1e308,"avg":"Infinity","sum":"Infinity"}}})
        ),
        json!({"type":"stats","field":"amount","count":2,"min":1e308,"max":1e308,"avg":null,"sum":null})
    );
    let pct = NumericSummary {
        kind: SummaryKind::Percentiles(&[0., 1.]),
        ..stats
    };
    assert_eq!(
        pct.extract(&json!({"amount":{"metric":{"values":{"0.0":5,"1.0":9}}}}))["percentiles"],
        json!({"0":5,"1":9})
    );
    let trend = Trend {
        name: "amount",
        date_field: "date",
        from: "2024-01-01T00:00:00Z".parse().unwrap(),
        to: "2024-01-03T00:00:00Z".parse().unwrap(),
        interval: Interval::Day,
        min_doc_count: 0,
        time_zone: None,
        metric: kpi.metric,
    };
    assert_eq!(trend.extract_cumulative(&json!({"amount":{"series":{"buckets":[{"key_as_string":"day1","cumulative":{"value":1e308}},{"key_as_string":"day2","cumulative":{"value":"Infinity"}}]}}}))["series"],
        json!([{"label":"day1","value":1e308},{"label":"day2","value":null}]));
    let unique = Kpi {
        metric: Metric::Unique("product"),
        ..kpi
    };
    assert_eq!(
        unique.aggregation()["amount"]["aggs"]["metric"]["cardinality"],
        json!({"field":"product","precision_threshold":40000})
    );
}

#[test]
fn histogram_measurements_keep_occupied_bands() {
    use sigmie::analytics::{Histogram, Metric};
    let histogram = Histogram {
        name: "ratings",
        date_field: "date",
        from: "2024-01-01",
        to: "2024-01-02",
        field: "price",
        interval: 1u64.try_into().unwrap(),
        metric: Some(Metric::Avg("rating")),
    };
    assert_eq!(
        histogram.aggregation()["ratings"]["aggs"]["buckets"]["histogram"],
        json!({"field":"price","interval":1,"min_doc_count":1})
    );
    let histogram = Histogram {
        interval: 10u64.try_into().unwrap(),
        ..histogram
    };
    let result=histogram.extract(&json!({"ratings":{"buckets":{"buckets":[{"key":0,"doc_count":2,"metric":{"value":null}},{"key":10,"doc_count":0,"metric":{"value":null}},{"key":20,"doc_count":3,"metric":{"value":4.5}}]}}})).unwrap();
    assert_eq!(
        result["series"],
        json!([{"label":0,"value":null,"count":2},{"label":20,"value":4.5,"count":3}])
    );
    assert_eq!(result["rows"][0]["key"], 0);
    assert_eq!(result["rows"][1]["key"], 20);
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn analytics_windows_count_only_representable_instants() -> Result<(), Box<dyn std::error::Error>> {
    use chrono::TimeZone;
    use sigmie::analytics::{AnalyticsWindow, Interval, Kpi, Metric, Trend, Widget, WindowFormat};
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let name = format!("sigmie-window-{}-{nonce}", std::process::id());
    let mapping = json!({"day":{"type":"date","meta":{"type":"date"}},"time":{"type":"date_nanos"},"stamp":{"type":"date"},"amount":{"type":"integer"}});
    let props = Properties::new(
        mapping
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| Field::raw(key, value.clone())),
    );
    let index = SigmieIndex::new(client.clone(), &name, props)?;
    client
        .create_index(
            &name,
            &json!({"number_of_shards":1,"number_of_replicas":0}),
            &json!({"properties":mapping}),
        )
        .await?;
    let result = async {
        let docs = [
            json!({"day":"2023-12-31","amount":1,"stamp":"2024-01-01T00:00:00.000Z"}),
            json!({"day":"2024-01-01","amount":10,"stamp":"2024-01-01T00:00:00.001Z","time":"2024-01-01T00:00:00.000000001Z"}),
            json!({"day":"2024-01-31","amount":100,"stamp":["2024-01-01T23:00:00Z","2024-01-02T00:00:00Z"]}),json!({"stamp":"9999-12-31"}),json!({"day":"2024-02-01","amount":1000}),
        ].map(Document::new);
        client.collection(&name).with_refresh(Refresh::Immediate).merge(&docs).await?;
        let run = async |args:Value| { AnalyticsRequest::from_array(args.as_object().unwrap().clone())?.execute(&index).await.map_err(Box::<dyn std::error::Error>::from) };
        let delta=run(json!({"widget":"kpi_delta","date_field":"day","metric":"sum","field":"amount","from":"2024-01-01","to":"2024-02-01","timezone_offset":-300})).await?;
        let days=run(json!({"widget":"trend","date_field":"day","metric":"sum","field":"amount","from":"2024-01-01","to":"2024-02-01","timezone_offset":-300})).await?;
        let hours=run(json!({"widget":"kpi","date_field":"stamp","metric":"sum","field":"amount","from":"2024-01-01T00:00:00.000100Z","to":"2024-01-01T00:00:00.001100Z","include_hits":1})).await?;
        let mut dashboard=index.analytics();
        let historical_offset=chrono::FixedOffset::east_opt(30).unwrap();
        let instant=|s:&str| chrono::DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&historical_offset);
        dashboard.add(Widget::Trend(Trend{name:"nanos",date_field:"time",from:instant("2024-01-01T00:00:00.000000001Z"),to:instant("2024-01-01T00:00:00.000000002Z"),metric:Metric::CountDocumentsWith("time"),interval:Interval::Fixed("1ms"),time_zone:None,min_doc_count:0}));
        dashboard.add(Widget::Trend(Trend{name:"millis",date_field:"stamp",from:instant("2024-01-01T00:00:00.000100Z"),to:instant("2024-01-01T00:00:00.001100Z"),metric:Metric::Sum("amount"),interval:Interval::Fixed("1ms"),time_zone:None,min_doc_count:0}));
        let trends=dashboard.execute(&client,&name).await?;
        let mut report=index.analytics();
        let kpi=Kpi{name:"events",date_field:"stamp",from:"2024-01-01",to:"2024-01-03",metric:Metric::CountDocumentsWith("stamp")};
        let trend=|name,interval| Widget::Trend(Trend{name,date_field:"stamp",from:instant("2024-01-01T00:00:00Z"),to:instant("2024-01-03T00:00:00Z"),metric:Metric::CountDocumentsWith("stamp"),interval,time_zone:None,min_doc_count:0});
        report.add(trend("series",Interval::Hour)).add(Widget::Kpi(kpi));
        let mut window=AnalyticsWindow::new(chrono::Utc.with_ymd_and_hms(2024,1,2,12,0,0).unwrap().fixed_offset(),chrono::Utc.with_ymd_and_hms(2024,1,3,12,0,0).unwrap().fixed_offset())?;
        window.format=WindowFormat::Date;
        report.window=Some(("stamp",window));
        let date_only=report.execute(&client,&name).await?;
        report.window=Some(("stamp",AnalyticsWindow::new(chrono::Utc.with_ymd_and_hms(9999,12,31,0,0,0).unwrap().fixed_offset(),chrono::Utc.with_ymd_and_hms(10000,1,2,0,0,0).unwrap().fixed_offset())?));
        report.add(trend("series",Interval::Day));
        let expanded=report.execute(&client,&name).await?;
        Ok::<_,Box<dyn std::error::Error>>((delta,days,hours,trends,date_only,expanded))
    }.await;
    client.delete_index(&name).await?;
    let (delta, days, hours, trends, date_only, expanded) = result?;
    assert_eq!(date_only["events"]["value"], 1);
    let series = date_only["series"]["series"].as_array().unwrap();
    assert_eq!(series.len(), 24);
    assert_eq!(series[0]["value"], 1);
    assert_eq!(series.iter().map(|p| p["value"].as_u64().unwrap()).sum::<u64>(), 1);
    assert_eq!(expanded["events"]["value"], 1);
    assert_eq!(
        expanded["series"]["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["value"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 0]
    );
    assert_eq!(delta["value"].as_f64(), Some(110.0));
    assert_eq!(delta["previous"].as_f64(), Some(1.0));
    let series = days["series"].as_array().unwrap();
    let nonzero: Vec<_> = series
        .iter()
        .filter(|b| b["value"].as_f64().unwrap() != 0.)
        .map(|b| (b["label"].as_str().unwrap(), b["value"].as_f64().unwrap()))
        .collect();
    assert_eq!(
        nonzero,
        [("2024-01-01T00:00:00.000Z", 10.), ("2024-01-31T00:00:00.000Z", 100.)]
    );
    assert_eq!(hours["result"]["value"].as_f64(), Some(10.));
    assert_eq!(hours["hits"]["hits"].as_array().unwrap().len(), 1);
    assert_eq!(hours["hits"]["hits"][0]["_source"]["amount"], 10);
    assert_eq!(trends["nanos"]["series"][0]["value"], 1);
    let values: Vec<_> = trends["millis"]["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["value"].as_f64().unwrap())
        .collect();
    assert_eq!(values, [0., 10.]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn dashboard_widgets_share_sales_but_apply_their_own_filters_and_windows()
-> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{GroupedTrend, Interval, Kpi, Metric, Trend, Widget};
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let name = format!("sigmie-widget-filter-{}-{nonce}", std::process::id());
    let mapping = json!({"created_at":{"type":"date"},"amount":{"type":"integer"},"product":{"type":"keyword"}});
    let properties = Properties::new(
        mapping
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, raw)| Field::raw(name, raw.clone())),
    );
    let index = SigmieIndex::new(client.clone(), &name, properties)?;
    client
        .create_index(&name, &json!({"number_of_replicas":0}), &json!({"properties":mapping}))
        .await?;
    let result = async {
        let docs = [
            (1, 100, "A"),
            (1, 50, "B"),
            (2, 200, "A"),
            (3, 30, "B"),
            (3, 70, "A"),
        ]
        .map(|(day, amount, product)| {
            Document::new(
                json!({"created_at":format!("2024-01-{day:02}"),"amount":amount,"product":product}),
            )
        });
        client
            .collection(&name)
            .with_refresh(Refresh::Immediate)
            .merge(&docs)
            .await?;
        let mut dashboard = index.analytics();
        let kpi = |name, to| {
            Widget::Kpi(Kpi {
                name,
                date_field: "created_at",
                from: "2024-01-01",
                to,
                metric: Metric::Sum("amount"),
            })
        };
        let trend = |name| Trend {
            name,
            date_field: "created_at",
            from: "2024-01-01T00:00:00Z".parse().unwrap(),
            to: "2024-01-04T00:00:00Z".parse().unwrap(),
            metric: Metric::Sum("amount"),
            interval: Interval::Day,
            time_zone: None,
            min_doc_count: 0,
        };
        dashboard
            .add(kpi("all", "2024-01-04"))
            .add(kpi("first_day", "2024-01-02"));
        for (manual, parsed, term) in [("a", "parsed_a", "A"), ("b", "parsed_b", "B")] {
            dashboard.add_filtered(kpi(manual, "2024-01-04"), json!({"term":{"product":term}}));
            dashboard
                .add_filtered_string(kpi(parsed, "2024-01-04"), &format!("product:'{term}'"))?;
        }
        dashboard.add_filtered_string(Widget::Trend(trend("daily_a")), "product:'A'")?;
        dashboard.add(Widget::GroupedTrend(GroupedTrend {
            trend: trend("groups"),
            group_by: "product",
            limit: 10u32.try_into().unwrap(),
        }));
        let hits = AnalyticsRequest::from_array(json!({
            "widget":"kpi","date_field":"created_at","from":"2024-01-01","to":"2024-01-04",
            "metric":"sum","field":"amount","include_hits":1,"hit_limit":2,"hit_sort":"amount:desc","hit_filters":"product:'A'"
        }).as_object().unwrap().clone())?.execute(&index).await?;
        let mut facade=sigmie::analytics::Dashboard::default();
        facade.properties=index.properties().clone();
        facade.add(Widget::Breakdown(sigmie::analytics::Breakdown{name:"top",date_field:"created_at",from:"2024-01-01",to:"2024-01-04",bucket_aliases:&[],group_type:None,group_by:"product",metric:Metric::Sum("amount"),limit:10u32.try_into().unwrap(),direction:sigmie::analytics::Direction::Descending}));
        let ranked=facade.execute(&client,&name).await?;
        let mut percentiles=vec![];
        for hits in [0,1] {
            let args=json!({"widget":"percentiles","date_field":"created_at","from":"2024-01-01","to":"2024-01-04","field":"amount","percents":"90,12.5,100,0","include_hits":hits});
            percentiles.push(AnalyticsRequest::from_array(args.as_object().unwrap().clone())?.execute_json(&index).await?);
        }
        let totals = dashboard.execute(&client, &name).await?;
        dashboard
            .filters
            .push(json!({"range":{"amount":{"gte":100}}}));
        let scoped = dashboard.execute(&client, &name).await?;
        Ok::<_, Box<dyn std::error::Error>>((totals, scoped, hits,ranked,percentiles))
    }
    .await;
    client.delete_index(&name).await?;
    let (totals, scoped, hits, ranked, percentiles) = result?;
    for response in percentiles {
        let start = response.find("\"percentiles\":{").unwrap();
        let body = &response[start..];
        let positions = ["\"90\":", "\"12.5\":", "\"100\":", "\"0\":"].map(|key| body.find(key).unwrap());
        assert!(positions.is_sorted(), "{body}");
    }
    assert_eq!(ranked["top"]["rows"][0]["key"], "A");
    assert_eq!(ranked["top"]["rows"][0]["value"].as_f64(), Some(370.));
    assert_eq!(hits["result"]["value"].as_f64(), Some(450.));
    assert_eq!(hits["hits"]["total"]["value"], 3);
    assert_eq!(hits["hits"]["hits"].as_array().unwrap().len(), 2);
    assert_eq!(hits["hits"]["hits"][0]["_source"]["amount"], 200);
    assert_eq!(hits["hits"]["hits"][0]["_source"]["product"], "A");
    for (name, value) in [
        ("all", 450.),
        ("first_day", 150.),
        ("a", 370.),
        ("parsed_a", 370.),
        ("b", 80.),
        ("parsed_b", 80.),
    ] {
        assert_eq!(totals[name]["value"].as_f64(), Some(value), "{name}");
    }
    let series = |rows: &Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|point| point["value"].as_f64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(series(&totals["daily_a"]["series"]), [100., 200., 70.]);
    let groups = totals["groups"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| {
            (
                group["group"].as_str().unwrap(),
                series(&group["series"]).into_iter().sum::<f64>(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(groups["A"], 370.);
    assert_eq!(groups["B"], 80.);
    assert_eq!(scoped["all"]["value"].as_f64(), Some(300.));
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn analytics_preserves_typed_group_keys_and_finite_extrema() -> Result<(), Box<dyn std::error::Error>> {
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let name = format!("sigmie-group-keys-{}-{nonce}", std::process::id());
    let mapping = json!({"at":{"type":"date"},"day":{"type":"date"},"active":{"type":"boolean"},"first":{"type":"integer"},"second":{"type":"double"},"amount":{"type":"double"}});
    let properties = Properties::new(
        mapping
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, raw)| Field::raw(name, raw.clone())),
    );
    let index = SigmieIndex::new(client.clone(), &name, properties)?;
    client
        .create_index(&name, &json!({"number_of_replicas":0}), &json!({"properties":mapping}))
        .await?;
    let result = async {
        let docs = [
            json!({"at":"2024-01-01","day":"2024-01-02","active":false,"second":2.5,"amount":1e308}),
            json!({"at":"2024-01-01","day":"2024-01-02","active":false,"first":2,"amount":1e308}),
            json!({"at":"2024-01-01","day":"2024-01-01","active":false,"second":2.0}),
            json!({"at":"2024-01-01","active":true,"first":2,"second":2.0}),
        ]
        .map(Document::new);
        client
            .collection(&name)
            .with_refresh(Refresh::Immediate)
            .merge(&docs)
            .await?;
        let mut results = std::collections::BTreeMap::new();
        for field in ["day", "active"] {
            for (widget, arg) in [
                ("breakdown", json!({"group_by":field})),
                ("grouped_trend", json!({"group_by":field})),
                ("heatmap", json!({"row_field":field,"col_field":field})),
            ] {
                let mut args =
                    json!({"widget":widget,"date_field":"at","from":"2024-01-01","to":"2024-01-02","metric":"count"});
                args.as_object_mut().unwrap().extend(arg.as_object().unwrap().clone());
                results.insert(
                    format!("{field}_{widget}"),
                    AnalyticsRequest::from_array(args.as_object().unwrap().clone())?
                        .execute(&index)
                        .await?,
                );
            }
        }
        for (widget, arg) in [
            ("stats", json!({"field":"amount"})),
            (
                "union_breakdown",
                json!({"group_by_fields":["first","second"],"metric":"count"}),
            ),
        ] {
            let mut args = json!({"widget":widget,"date_field":"at","from":"2024-01-01","to":"2024-01-02"});
            args.as_object_mut().unwrap().extend(arg.as_object().unwrap().clone());
            results.insert(
                widget.to_string(),
                AnalyticsRequest::from_array(args.as_object().unwrap().clone())?
                    .execute(&index)
                    .await?,
            );
        }
        Ok::<_, Box<dyn std::error::Error>>(results)
    }
    .await;
    client.delete_index(&name).await?;
    let results = result?;
    let values = |rows: &Value, column: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| row[column].clone())
            .collect::<Vec<_>>()
    };
    for (field, expected) in [
        (
            "day",
            vec![json!("2024-01-02T00:00:00.000Z"), json!("2024-01-01T00:00:00.000Z")],
        ),
        ("active", vec![json!(false), json!(true)]),
    ] {
        assert_eq!(values(&results[&format!("{field}_breakdown")]["rows"], "key"), expected);
        let rows = &results[&format!("{field}_heatmap")]["rows"];
        assert_eq!(values(rows, "key"), expected);
        assert_eq!(values(&rows[0]["cells"], "key"), [expected[0].clone()]);
        assert_eq!(
            values(&results[&format!("{field}_grouped_trend")]["groups"], "group"),
            expected
        );
    }
    let stats = &results["stats"];
    assert_eq!(stats["count"], 2);
    assert_eq!(stats["min"], 1e308);
    assert_eq!(stats["max"], 1e308);
    assert_eq!(stats["sum"], Value::Null);
    assert_eq!(stats["avg"], Value::Null);
    let groups = &results["union_breakdown"]["rows"];
    assert_eq!(values(groups, "key"), [json!("2"), json!("2.5")]);
    assert_eq!(values(groups, "count"), [json!(3), json!(1)]);
    Ok(())
}

/// Execute several normalized widgets on one disposable dataset.
async fn widget_results(
    mapping: Value,
    docs: Vec<Value>,
    widgets: Vec<Value>,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let client = analytics_client()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let name = format!("sigmie-dashboard-{}-{nonce}", std::process::id());
    let properties = Properties::new(
        mapping
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, raw)| Field::raw(name, raw.clone())),
    );
    let index = SigmieIndex::new(client.clone(), &name, properties)?;
    client
        .create_index(&name, &json!({"number_of_replicas":0}), &json!({"properties":mapping}))
        .await?;
    let result = async {
        let docs = docs.into_iter().map(Document::new).collect::<Vec<_>>();
        client
            .collection(&name)
            .with_refresh(Refresh::Immediate)
            .merge(&docs)
            .await?;
        let mut results = vec![];
        for args in widgets {
            results.push(
                AnalyticsRequest::from_array(args.as_object().unwrap().clone())?
                    .execute(&index)
                    .await?,
            );
        }
        Ok(results)
    }
    .await;
    client.delete_index(&name).await?;
    result
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn structured_request_values_reach_widgets_with_php_normalization() -> Result<(), Box<dyn std::error::Error>> {
    let mapping = json!({
        "date": {"type": "date"},
        "product": {"type": "integer"},
        "amount": {"type": "integer"},
    });
    let docs = vec![
        json!({"date": "2024-01-01", "product": 0, "amount": 10}),
        json!({"date": "2024-01-01", "product": 1, "amount": 20}),
        json!({"date": "2024-01-01", "product": 2, "amount": 100}),
    ];
    let widgets = vec![
        json!({
            "widget": "funnel", "date_field": "date", "from": "2024-01-01", "to": "2024-01-02",
            "steps": [
                {"label": " Before ", "filter": "\u{0000}amount>=10\u{000b}"},
                {"label": "\tAfter\n", "filter": " amount>=20 "},
            ],
        }),
        json!({
            "widget": "grouped_metrics", "date_field": "date", "from": "2024-01-01", "to": "2024-01-02",
            "group_by": "product", "bucket_aliases_only": true,
            "metrics": [{"key": " revenue ", "label": " Revenue ", "metric": " sum ", "field": "\u{0000}amount\u{000b}"}],
            "bucket_aliases": r#"[{"label":" Combined ","values":[-0.0,1.0]}]"#,
        }),
    ];
    let results = widget_results(mapping, docs, widgets).await?;

    let steps = results[0]["steps"].as_array().unwrap();
    assert_eq!(steps[0]["label"], "Before");
    assert_eq!(steps[0]["count"], 3);
    assert_eq!(steps[1]["label"], "After");
    assert_eq!(steps[1]["count"], 2);

    let grouped = &results[1];
    assert_eq!(grouped["bucket_aliases"], json!({"Combined": [0, 1]}));
    assert_eq!(grouped["rows"][0]["key"], "Combined");
    assert_eq!(grouped["rows"][0]["value"].as_f64(), Some(30.0));
    assert_eq!(
        grouped["metrics"],
        json!([
            {"key": "revenue", "label": "Revenue", "metric": "sum", "field": "amount"},
        ])
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn calendar_windows_select_the_same_instants_in_each_widget() -> Result<(), Box<dyn std::error::Error>> {
    use chrono::{Datelike, Months};
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).date_naive();
    let last_month = now.with_day(1).unwrap().checked_sub_months(Months::new(1)).unwrap();
    let docs = vec![
        json!({"named":now.to_string(),"amount":100}),
        json!({"named":last_month.to_string(),"amount":40}),
        json!({"named":now.checked_sub_months(Months::new(24)).unwrap().to_string(),"amount":999}),
        json!({"at":["2024-01-01T20:00:00Z","2024-01-03T11:00:00Z","2024-01-04T00:00:00Z"],"amount":10,"category":"A"}),
        json!({"at":["2024-01-02T15:00:00Z","2024-01-03T20:00:00Z"],"amount":20,"category":"A"}),
        json!({"hours":["2024-01-01T23:00:00Z","2024-01-02T00:00:00Z"]}),
        json!({"at":"2024-05-01T16:00:00Z","amount":100}),
    ];
    let mut widgets = vec![];
    for widget in ["kpi", "kpi_delta"] {
        widgets
            .push(json!({"widget":widget,"date_field":"named","range":"this_month","metric":"sum","field":"amount"}));
    }
    for widget in ["trend", "grouped_trend"] {
        let mut args = json!({"widget":widget,"date_field":"at","from":"2024-01-02T12:00:00Z","to":"2024-01-03T12:00:00Z","metric":"sum","field":"amount"});
        if widget == "grouped_trend" {
            args["group_by"] = json!("category");
        }
        widgets.push(args);
    }
    for offset in [0, 540] {
        widgets.push(json!({"widget":"trend","date_field":"at","from":"2024-04-30","to":"2024-05-03","timezone_offset":offset,"metric":"sum","field":"amount"}));
    }
    widgets.push(json!({"widget":"kpi","date_field":"hours","from":"2024-01-02","to":"2024-01-03","metric":"count"}));
    widgets.push(json!({"widget":"trend","date_field":"hours","from":"2024-01-02","to":"2024-01-03","interval":"hour","metric":"count"}));
    let out=widget_results(json!({"named":{"type":"date"},"at":{"type":"date"},"hours":{"type":"date"},"amount":{"type":"integer"},"category":{"type":"keyword"}}),docs,widgets).await?;
    assert_eq!(out[0]["value"].as_f64(), Some(100.));
    assert_eq!(out[1]["value"].as_f64(), Some(100.));
    assert_eq!(out[1]["previous"].as_f64(), Some(40.));
    assert_eq!(out[1]["change_pct"].as_f64(), Some(150.));
    let values = |series: &Value| {
        series
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["value"].as_f64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(values(&out[2]["series"]), [20., 10.]);
    assert_eq!(values(&out[3]["groups"][0]["series"]), [20., 10.]);
    for (widget, date) in [(&out[4], "2024-05-01"), (&out[5], "2024-05-02")] {
        assert!(
            widget["series"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["value"].as_f64() == Some(100.) && b["label"].as_str().unwrap().starts_with(date))
        );
    }
    assert_eq!(out[6]["value"], 1);
    let series = values(&out[7]["series"]);
    assert_eq!(series.len(), 24);
    assert_eq!(series[0], 1.);
    assert_eq!(series.iter().sum::<f64>(), 1.);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn aliases_merge_before_ranking_and_preserve_counts() -> Result<(), Box<dyn std::error::Error>> {
    let mut docs = vec![];
    for (product, amount) in [
        ("A", 100),
        ("B", 50),
        ("A", 200),
        ("B", 30),
        ("A", 70),
        ("B", 250),
        ("C", 180),
        ("Old C", 170),
    ] {
        docs.push(json!({"date":"2024-01-01","product":product,"amount":amount}));
    }
    docs.extend([
        json!({"date":"2024-01-01","blank":"","left":"a","right":"a","code":"present"}),
        json!({"date":"2024-01-01","blank":"","left":"a"}),
        json!({"date":"2024-01-01","blank":"other"}),
    ]);
    let widgets=[
        json!({"widget":"breakdown","group_by":"product","field":"amount","metric":"sum","limit":2,"bucket_aliases":[{"label":"Combined C","values":["C","Old C"]}]}),
        json!({"widget":"breakdown","group_by":"blank","metric":"count","bucket_aliases":[{"label":"Blank","values":[""]}]}),
        json!({"widget":"breakdown","group_by":"left","metric":"count","field":"code"}),
        json!({"widget":"union_breakdown","group_by_fields":["left","right"],"metric":"count","field":"code"}),
    ].into_iter().map(|mut args|{args["date_field"]=json!("date");args["from"]=json!("2024-01-01");args["to"]=json!("2024-01-02");args}).collect();
    let results=widget_results(json!({"date":{"type":"date"},"product":{"type":"keyword"},"blank":{"type":"keyword"},"left":{"type":"keyword"},"right":{"type":"keyword"},"code":{"type":"keyword"},"amount":{"type":"integer"}}),docs,widgets).await?;
    let ranked = results[0]["rows"].as_array().unwrap();
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0]["key"], "A");
    assert_eq!(ranked[0]["value"].as_f64(), Some(370.));
    assert_eq!(ranked[1]["key"], "Combined C");
    assert_eq!(ranked[1]["value"].as_f64(), Some(350.));
    assert_eq!(ranked[1]["source_keys"], json!(["Combined C", "C", "Old C"]));
    assert_eq!(
        ranked[1]["population"],
        json!({"document_count":2,"value_count":2,"field":"amount"})
    );
    let blank = results[1]["rows"].as_array().unwrap();
    assert_eq!(blank.len(), 2);
    assert_eq!((&blank[0]["key"], &blank[0]["count"]), (&json!("Blank"), &json!(2)));
    assert_eq!((&blank[1]["key"], &blank[1]["count"]), (&json!("other"), &json!(1)));
    for group in &results[2..] {
        assert_eq!(group["rows"][0]["value"], 1);
        assert_eq!(
            group["rows"][0]["population"],
            json!({"document_count":2,"value_count":1,"field":"code"})
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL engine endpoint"]
async fn count_uses_documents_across_rankings_and_pipelines() -> Result<(), Box<dyn std::error::Error>> {
    let docs = vec![
        json!({"at":["2024-01-01T00:00:00Z","2024-01-01T01:00:00Z","2024-01-01T02:00:00Z"],"group":"a","other":"a"}),
        json!({"at":"2024-01-01","group":"b","other":"b"}),
        json!({"at":"2024-01-02","group":"b","other":"b"}),
    ];
    let widgets = [
        json!({"widget":"kpi"}),
        json!({"widget":"breakdown","group_by":"group","limit":1}),
        json!({"widget":"multi_breakdown","group_by_fields":["group","other"],"limit":1}),
        json!({"widget":"union_breakdown","group_by_fields":["group","other"],"limit":1}),
        json!({"widget":"cumulative"}),
    ]
    .into_iter()
    .map(|mut args| {
        args["date_field"] = json!("at");
        args["metric"] = json!("count");
        args["from"] = json!("2024-01-01");
        args["to"] = json!("2024-01-03");
        args
    })
    .collect();
    let results = widget_results(
        json!({"at":{"type":"date"},"group":{"type":"keyword"},"other":{"type":"keyword"}}),
        docs,
        widgets,
    )
    .await?;
    assert_eq!(results[0]["value"], 3);
    assert_eq!(results[1]["rows"][0]["key"], "b");
    assert_eq!(results[2]["rows"][0]["key_values"], json!(["b", "b"]));
    assert_eq!(results[3]["rows"][0]["key"], "b");
    assert_eq!(
        results[4]["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["value"].as_f64().unwrap())
            .collect::<Vec<_>>(),
        [2., 3.]
    );
    Ok(())
}

#[tokio::test]
async fn nested_widget_validation_describes_the_unreadable_field() {
    let properties = Properties::from_raw(
        &json!({"date":{"type":"date"},"plan":{"type":"keyword"},"tickets":{"type":"nested","properties":{"category":{"type":"keyword"},"agent":{"type":"keyword"},"hours":{"type":"integer"},"opened_at":{"type":"date"},"replies":{"type":"nested","properties":{"minutes":{"type":"integer"},"message":{"type":"text","fields":{"keyword":{"type":"keyword"}}}}}}},"subscriptions":{"type":"nested","properties":{"product":{"type":"keyword"}}}}),
    );
    let index = SigmieIndex::new(
        Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap(),
        "orders",
        properties,
    )
    .unwrap();
    for (mut args, message) in [
        (
            json!({"widget":"kpi","metric":"sum","field":"tickets.replies.minutes"}),
            "Analytics field [tickets.replies.minutes] is in nested documents inside other nested documents. Widgets read one nested level.",
        ),
        (
            json!({"widget":"kpi","metric":"count","field":"tickets.replies.message.keyword"}),
            "Analytics field [tickets.replies.message.keyword] is in nested documents inside other nested documents. Widgets read one nested level.",
        ),
        (
            json!({"widget":"kpi","date_field":"tickets.opened_at"}),
            "Analytics timeline [tickets.opened_at] is inside nested documents. The timeline must be a date field of the document.",
        ),
        (
            json!({"widget":"kpi","date_field":"tickets.closed_at"}),
            "Analytics timeline [tickets.closed_at] is inside nested documents. The timeline must be a date field of the document.",
        ),
        (
            json!({"widget":"multi_breakdown","group_by_fields":["plan","tickets.category"]}),
            "Multi breakdown fields [plan, tickets.category] are not in the same documents. One multi_terms aggregation reads the fields of one document or of one nested item.",
        ),
        (
            json!({"widget":"union_breakdown","group_by_fields":["tickets.category","subscriptions.product"]}),
            "Union breakdown fields [tickets.category, subscriptions.product] are not in the same documents. One terms aggregation reads the fields of one document or of one nested item.",
        ),
        (
            json!({"widget":"grouped_trend","metric":"sum","field":"tickets.hours","group_by":"tickets.category"}),
            "Grouped trend field [tickets.hours] is in the nested items of its group [tickets.category]. The timeline between them leaves those items, and Elasticsearch cannot return to them.",
        ),
        (
            json!({"widget":"heatmap","metric":"sum","row_field":"tickets.category","col_field":"plan","field":"tickets.hours"}),
            "Heatmap field [tickets.hours] is in the nested items of its row [tickets.category]. The column [plan] between them leaves those items, and Elasticsearch cannot return to them.",
        ),
        (
            json!({"widget":"retention","cohort_field":"tickets.opened_at","id_field":"tickets.agent"}),
            "Retention id field [tickets.agent] is in the nested items of its cohort [tickets.opened_at]. The timeline between them leaves those items, and Elasticsearch cannot return to them.",
        ),
    ] {
        if args.get("date_field").is_none() {
            args["date_field"] = json!("date");
        }
        if args.get("metric").is_none() && args["widget"] != "retention" {
            args["metric"] = json!("count");
        }
        let request = AnalyticsRequest::from_array(args.as_object().unwrap().clone()).unwrap();
        assert_eq!(request.execute(&index).await.unwrap_err().to_string(), message);
    }
}
