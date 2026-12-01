use serde_json::{Value, json};
use sigmie::{
    SigmieIndex,
    ai::{IndexTool, IndexTools},
    analytics::AnalyticsRequest,
    engine::{Client, Document, Engine, Refresh},
    search::{Field, Properties},
};

fn same(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|e| same(v, e)))
        }
        (Value::Number(a), Value::Number(b)) => a == b || a.as_f64() == b.as_f64(),
        _ => actual == expected,
    }
}

fn normalizers(props: &Properties, normalizers: &mut Value) {
    fn visit(field: &Value, n: &mut Value) {
        if let Some(name) = field["normalizer"].as_str() {
            n[name] = json!({"type":"custom","filter":["lowercase"]});
        }
        for children in ["properties", "fields"] {
            for child in field[children]
                .as_object()
                .into_iter()
                .flat_map(|o| o.values())
            {
                visit(child, n);
            }
        }
    }
    for f in &props.0 {
        visit(&f.mapping, normalizers);
    }
}

async fn replay(client: &Client, index_name: &str, row: &Value) -> Result<Value, String> {
    let props = Properties::new(row["field_order"].as_array().unwrap().iter().map(|name| {
        let name = name.as_str().unwrap();
        Field::raw(name, row["mapping"][name].clone())
    }));
    let mut defs = json!({});
    normalizers(&props, &mut defs);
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
    let private = row["private"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap());
    let tools = IndexTools::new(&index)
        .with_private_fields(private)
        .with_base_filters(row["scope"].as_str().unwrap())
        .unwrap();
    let mut result = tools
        .result(IndexTool::Analytics, &row["args"])
        .await
        .map_err(|e| e.to_string());
    if let Ok(value) = &mut result
        && let Some(hits) = value
            .pointer_mut("/hits/hits")
            .and_then(Value::as_array_mut)
    {
        for hit in hits {
            hit.as_object_mut().unwrap().remove("_index");
        }
    }
    result
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL Elasticsearch endpoint"]
async fn php_tool_results() {
    let endpoint = std::env::var("SIGMIE_TEST_URL").unwrap();
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut failures = Vec::new();
    for (i, line) in include_str!("../../parity/analytics/tool.jsonl")
        .lines()
        .enumerate()
    {
        let row: Value = serde_json::from_str(line).unwrap();
        let name = format!("sigmie-analytics-tool-{}-{nonce}-{i}", std::process::id());
        let res = replay(&client, &name, &row).await;
        client.delete_index(&name).await.unwrap();
        let ok = match &res {
            Ok(actual) => row.get("ok").is_some_and(|expected| same(actual, expected)),
            Err(e) => row["error"].as_str() == Some(e.as_str()),
        };
        if !ok {
            failures.push(format!(
                "{} {}\nactual {res:?}\nexpected {}",
                i + 1,
                row["case"],
                row.get("ok").unwrap_or(&row["error"])
            ));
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
    assert_eq!(
        schema["properties"]["widget"]["enum"],
        json!(AnalyticsRequest::WIDGETS)
    );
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
    assert!(d.lines().any(|line| line
        == r"Keyword fields for `group_by` / `row_field` / `col_field` / `id_field`: order\state"));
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
            assert_eq!(
                args["group_by_fields"],
                "order\\state,<second_keyword_field>"
            );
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
    })).unwrap();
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
        let row=kpi.extract_delta(&json!({"amount":{"current":{"metric":{"value":current}},"previous":{"metric":{"value":previous}}}}));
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
    assert_eq!(stats.extract(&json!({"amount":{"stats":{"count":2,"min":1e308,"max":1e308,"avg":"Infinity","sum":"Infinity"}}})),
        json!({"type":"stats","field":"amount","count":2,"min":1e308,"max":1e308,"avg":null,"sum":null}));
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
        interval: 1u32.try_into().unwrap(),
        metric: Some(Metric::Avg("rating")),
    };
    assert_eq!(
        histogram.aggregation()["ratings"]["aggs"]["buckets"]["histogram"],
        json!({"field":"price","interval":1,"min_doc_count":1})
    );
    let histogram = Histogram {
        interval: 10u32.try_into().unwrap(),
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
#[ignore = "requires a disposable SIGMIE_TEST_URL Elasticsearch endpoint"]
async fn analytics_windows_count_only_representable_instants()
-> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{Interval, Metric, Trend, Widget};
    let client = Client::new(&std::env::var("SIGMIE_TEST_URL")?, Engine::Elasticsearch)?;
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
            json!({"day":"2024-01-31","amount":100}),json!({"day":"2024-02-01","amount":1000}),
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
        Ok::<_,Box<dyn std::error::Error>>((delta,days,hours,trends))
    }.await;
    client.delete_index(&name).await?;
    let (delta, days, hours, trends) = result?;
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
        [
            ("2024-01-01T00:00:00.000Z", 10.),
            ("2024-01-31T00:00:00.000Z", 100.)
        ]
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
#[ignore = "requires a disposable SIGMIE_TEST_URL Elasticsearch endpoint"]
async fn dashboard_widgets_share_sales_but_apply_their_own_filters_and_windows()
-> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{GroupedTrend, Interval, Kpi, Metric, Trend, Widget};
    let client = Client::new(&std::env::var("SIGMIE_TEST_URL")?, Engine::Elasticsearch)?;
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
        .create_index(
            &name,
            &json!({"number_of_replicas":0}),
            &json!({"properties":mapping}),
        )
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
        let totals = dashboard.execute(&client, &name).await?;
        dashboard
            .filters
            .push(json!({"range":{"amount":{"gte":100}}}));
        let scoped = dashboard.execute(&client, &name).await?;
        Ok::<_, Box<dyn std::error::Error>>((totals, scoped, hits))
    }
    .await;
    client.delete_index(&name).await?;
    let (totals, scoped, hits) = result?;
    assert_eq!(hits["result"]["value"].as_f64(),Some(450.));
    assert_eq!(hits["hits"]["total"]["value"],3);
    assert_eq!(hits["hits"]["hits"].as_array().unwrap().len(),2);
    assert_eq!(hits["hits"]["hits"][0]["_source"]["amount"],200);
    assert_eq!(hits["hits"]["hits"][0]["_source"]["product"],"A");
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
#[ignore = "requires a disposable SIGMIE_TEST_URL Elasticsearch endpoint"]
async fn analytics_preserves_typed_group_keys_and_finite_extrema()
-> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(&std::env::var("SIGMIE_TEST_URL")?, Engine::Elasticsearch)?;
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
        .create_index(
            &name,
            &json!({"number_of_replicas":0}),
            &json!({"properties":mapping}),
        )
        .await?;
    let result=async {
        let docs=[
            json!({"at":"2024-01-01","day":"2024-01-02","active":false,"second":2.5,"amount":1e308}),
            json!({"at":"2024-01-01","day":"2024-01-02","active":false,"first":2,"amount":1e308}),
            json!({"at":"2024-01-01","day":"2024-01-01","active":false,"second":2.0}),
            json!({"at":"2024-01-01","active":true,"first":2,"second":2.0}),
        ].map(Document::new);
        client.collection(&name).with_refresh(Refresh::Immediate).merge(&docs).await?;
        let mut results=std::collections::BTreeMap::new();
        for field in ["day","active"] {
            for (widget,arg) in [
                ("breakdown",json!({"group_by":field})),("grouped_trend",json!({"group_by":field})),("heatmap",json!({"row_field":field,"col_field":field})),
            ] {
                let mut args=json!({"widget":widget,"date_field":"at","from":"2024-01-01","to":"2024-01-02","metric":"count"});
                args.as_object_mut().unwrap().extend(arg.as_object().unwrap().clone());
                results.insert(format!("{field}_{widget}"),AnalyticsRequest::from_array(args.as_object().unwrap().clone())?.execute(&index).await?);
            }
        }
        for (widget,arg) in [("stats",json!({"field":"amount"})),("union_breakdown",json!({"group_by_fields":["first","second"],"metric":"count"}))] {
            let mut args=json!({"widget":widget,"date_field":"at","from":"2024-01-01","to":"2024-01-02"});
            args.as_object_mut().unwrap().extend(arg.as_object().unwrap().clone());
            results.insert(widget.to_string(),AnalyticsRequest::from_array(args.as_object().unwrap().clone())?.execute(&index).await?);
        }
        Ok::<_,Box<dyn std::error::Error>>(results)
    }.await;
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
            vec![
                json!("2024-01-02T00:00:00.000Z"),
                json!("2024-01-01T00:00:00.000Z"),
            ],
        ),
        ("active", vec![json!(false), json!(true)]),
    ] {
        assert_eq!(
            values(&results[&format!("{field}_breakdown")]["rows"], "key"),
            expected
        );
        let rows = &results[&format!("{field}_heatmap")]["rows"];
        assert_eq!(values(rows, "key"), expected);
        assert_eq!(values(&rows[0]["cells"], "key"), [expected[0].clone()]);
        assert_eq!(
            values(
                &results[&format!("{field}_grouped_trend")]["groups"],
                "group"
            ),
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
