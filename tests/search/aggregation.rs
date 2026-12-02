use serde_json::{Value, json};
use sigmie::search::aggregation::{Aggregation as A, DateBound, Interval};

#[test]
fn option_shapes() {
    let order = json!({"0":{"order":"asc"}});
    assert_eq!(
        A::top_hits(1, Some(vec![order.clone()]), None).to_raw()["top_hits"]["sort"][0],
        order
    );
    assert_eq!(
        A::bucket_sort(vec![order.clone()], None, None).to_raw()["bucket_sort"]["sort"][0],
        order
    );
    for field in ["0", "metric"] {
        let raw = A::sort_bucket(field, "desc").meta("label", json!("rank")).to_raw();
        assert_eq!(raw["bucket_sort"]["sort"][field]["order"], "desc");
        assert_eq!(raw["meta"]["label"], "rank");
    }
    for a in [
        A::terms("genre"),
        A::field("max", "count"),
        A::scripted_metric("a", "b", "c", "d"),
        A::pipeline("cumulative_sum", json!("total")),
        A::sort_bucket("total", "desc"),
    ] {
        assert_eq!(a.meta("0", json!("rank")).to_raw()["meta"], json!({"0":"rank"}));
    }
    for (a, kind) in [
        (A::terms("cat"), "terms"),
        (A::multi_terms(&["a", "b"]), "multi_terms"),
        (A::union_terms(&["a", "b"]), "terms"),
    ] {
        assert_eq!(
            a.option("order", json!({"0":"desc"})).to_raw()[kind]["order"],
            json!({"0":"desc"})
        );
    }
    assert_eq!(
        A::filter(json!({"1":{"field":"a"}})).to_raw()["filter"],
        json!({"1":{"field":"a"}})
    );
    assert_eq!(
        A::scripted_metric("a", "b", "c", "d")
            .option("params", json!({"0":"paid"}))
            .to_raw()["scripted_metric"]["params"],
        json!({"0":"paid"})
    );
    let source = json!({"0":{"terms":{"field":"brand"}}});
    let page = A::composite(
        vec![source.clone()],
        5,
        Some([("status".into(), json!("active"))].into_iter().collect()),
    )
    .to_raw();
    assert_eq!(page["composite"]["sources"], json!([source]));
    assert_eq!(page["composite"]["after"], json!({"status":"active"}));
    assert_eq!(
        A::auto_date_histogram("date", 6, "day")
            .option("missing", json!(0))
            .to_raw(),
        json!({"auto_date_histogram":{"field":"date","buckets":6,"minimum_interval":"day","missing":0}})
    );
    assert_eq!(
        A::rate(Some("amount"), Some("year")).to_raw()["rate"],
        json!({"field":"amount","unit":"year"})
    );
    assert_eq!(A::rare_terms("tags", 10).to_raw()["rare_terms"]["max_doc_count"], 10);
    for (kind, field, v) in [("avg", "price", json!(1.25)), ("terms", "active", json!(false))] {
        assert_eq!(
            A::field(kind, field).option("missing", v.clone()).to_raw()[kind]["missing"],
            v
        );
    }
    assert_eq!(
        A::nested("items")
            .child("total", A::field("sum", "items.price"))
            .to_raw()["aggs"],
        json!({"total":{"sum":{"field":"items.price"}}})
    );
    for sort in [
        A::top_hits(1, Some(vec![json!({"_score":{}})]), None),
        A::bucket_sort(vec![json!({"_score":{}})], None, None),
    ] {
        assert_eq!(
            sort.to_raw().as_object().unwrap().values().next().unwrap()["sort"],
            json!([{"_score":{}}])
        );
    }
    for params in [json!({}), json!({"0":"first"})] {
        let script = json!({"source":"return 0","params":params,"options":{}});
        assert_eq!(
            A::date_histogram("date", Interval::Fixed("1d"))
                .option("script", script.clone())
                .to_raw()["date_histogram"]["script"],
            script
        );
    }
    let scripted = A::scripted_date_histogram(
        json!({"source":"return 0","params":[1],"options":[]}),
        Interval::Calendar("1d"),
    );
    assert_eq!(
        scripted.to_raw(),
        json!({"date_histogram":{
            "calendar_interval":"1d","min_doc_count":0,
            "script":{"source":"return 0","params":{"0":1},"options":{}}
        }})
    );
    for (agg, kind, key, expected) in [
        (
            A::terms("brand").option("exclude", json!(["a"])),
            "terms",
            "exclude",
            json!(["a"]),
        ),
        (
            A::range("price", [(Some(json!(1)), None)]),
            "range",
            "ranges",
            json!([{"from":1}]),
        ),
        (
            A::field("percentiles", "price").option("percents", json!([90])),
            "percentiles",
            "percents",
            json!([90]),
        ),
        (
            A::field("percentile_ranks", "price").option("values", json!([20])),
            "percentile_ranks",
            "values",
            json!([20]),
        ),
        (
            A::top_hits(1, None, Some(json!({"includes":["price"],"excludes":["brand"]}))),
            "top_hits",
            "_source",
            json!({"includes":["price"],"excludes":["brand"]}),
        ),
    ] {
        assert_eq!(agg.to_raw()[kind][key], expected);
    }
}

#[test]
fn histogram_and_date_bounds() {
    let a = A::date_histogram("created", Interval::Calendar("1w")).to_raw();
    assert_eq!(
        a["date_histogram"],
        json!({"field":"created","calendar_interval":"1w","min_doc_count":0})
    );
    let a = A::date_histogram("created", Interval::Fixed("15d"))
        .option("format", json!("yyyy-MM"))
        .to_raw();
    assert_eq!(
        a["date_histogram"],
        json!({"field":"created","fixed_interval":"15d","min_doc_count":0,"format":"yyyy-MM"})
    );
    let parse = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap();
    let bounds = A::date_histogram("created", Interval::Fixed("1d"))
        .option("format", json!("yyyy-MM-dd"))
        .date_bounds(parse("1969-12-31T23:59:59.125Z"), parse("2040-01-01T00:00:00Z"))
        .to_raw();
    assert_eq!(
        bounds["date_histogram"]["extended_bounds"],
        json!({"min":-875,"max":2208988800000i64})
    );
    let date = |year| {
        chrono::NaiveDate::from_ymd_opt(year, 4, 10)
            .unwrap()
            .and_hms_micro_opt(12, 34, 56, 123456)
            .unwrap()
            .and_utc()
            .fixed_offset()
    };
    for (year, format) in [
        (2025, "strict_date_optional_time_nanos"),
        (10000, "uuuu-MM-dd'T'HH:mm:ss.SSSSSSXXX"),
    ] {
        let date = date(year);
        let raw =
            A::date_range_filter("created", [(">=", DateBound::Date(date)), ("<", DateBound::Date(date))]).to_raw();
        let range = &raw["filter"]["range"]["created"];
        assert_eq!(range["format"], format);
        assert_eq!(range["gte"], date.to_rfc3339());
        assert_eq!(range["lt"], range["gte"]);
    }
    let raw = A::date_range_filter(
        "date",
        [
            (">=", DateBound::EpochMillis(946684800000)),
            ("<", DateBound::Date(date(10000))),
        ],
    )
    .to_raw();
    assert_eq!(
        raw["filter"]["range"]["date"],
        json!({"gte":946684800000i64,"lt":"+10000-04-10T12:34:56.123456+00:00","format":"epoch_millis||uuuu-MM-dd'T'HH:mm:ss.SSSSSSXXX"})
    );
}

#[test]
fn trend_window_preserves_instants_and_widget_keys() {
    use chrono::{FixedOffset, TimeZone};
    use sigmie::analytics::{Interval, Metric, Trend};
    let mut keys = std::collections::BTreeSet::new();
    for (year, offset) in [(1900, 561), (10000, 0)] {
        let from = FixedOffset::east_opt(offset)
            .unwrap()
            .with_ymd_and_hms(year, 1, 1, 12, 0, 0)
            .unwrap();
        let to = from + chrono::Duration::minutes(1);
        for name in ["sales[net]", "sales%5Bnet%5D", "paid>open", ""] {
            let trend = Trend {
                name,
                date_field: "date",
                from,
                to,
                metric: Metric::Sum("amount"),
                interval: Interval::Minute,
                time_zone: None,
                min_doc_count: 0,
            };
            let raw = trend.aggregation();
            let (key, body) = raw.as_object().unwrap().iter().next().unwrap();
            assert!(!key.is_empty() && !key.contains(['[', ']', '>']));
            if year == 1900 {
                assert!(keys.insert(key.clone()));
            }
            assert_eq!(trend.name, name);
            let result = trend.extract(&json!({key:{"series":{"buckets":[{"metric":{"value":7}}]}}}));
            assert_eq!(result["series"][0]["value"], 7);
            let params = &body["aggs"]["series"]["date_histogram"]["script"]["params"];
            let range = &body["filter"]["range"]["date"];
            assert_eq!(params["from"], range["gte"]);
            assert_eq!(params["to"], range["lt"]);
            if year == 10000 {
                assert_eq!(params["from"], "+10000-01-01T12:00:00.000000+00:00");
                assert_eq!(range["format"], "uuuu-MM-dd'T'HH:mm:ss.SSSSSSXXX");
            } else {
                for (key, time) in [("from", from), ("to", to)] {
                    assert_eq!(
                        chrono::DateTime::parse_from_rfc3339(params[key].as_str().unwrap()).unwrap(),
                        time
                    );
                }
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_aggregation_results() {
    use sigmie::engine::{BulkOperation, Client, Engine, Refresh};
    use sigmie::search::{Field, Properties, parse_filter, query};
    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap();
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let index = format!("sigmie-aggregation-{}-{nonce}", std::process::id());
    client
        .create_index(
            &index,
            &json!({"number_of_shards":1,"number_of_replicas":0}),
            &json!({"properties":{
                "status":{"type":"keyword"},"amount":{"type":"double"},"title":{"type":"text"},"date":{"type":"date"},
                "items":{"type":"nested","properties":{"date":{"type":"date"},"count":{"type":"long"}}}
            }}),
        )
        .await
        .unwrap();
    let c = client.clone();
    let i = index.clone();
    let outcome = tokio::spawn(async move {
        let docs = [
            ("a",json!({"amount":10,"date":"2024-01-01","status":"alpha","title":"Aggregation coverage","items":[{"date":"2019-01-01","count":2},{"date":"2018-01-01","count":9}]})),
            ("b",json!({"amount":5,"date":"2024-01-01","status":"alpha","title":"More coverage"})),
            ("c",json!({"amount":30,"date":"2024-01-02","status":"beta","title":"Term filter coverage"})),
            ("d",json!({"title":"Other"})),
        ];
        let operations: Vec<_> = docs.into_iter().map(|(id,source)|BulkOperation::Create{id:Some(id.into()),source}).collect();
        assert_eq!(c.bulk(&i,&operations,Refresh::Immediate,false).await.unwrap().failures().count(),0);
        let mut aggs = serde_json::Map::new();
        for kind in ["sum","avg","min","max","stats","value_count","cardinality"] {
            aggs.insert(kind.into(),A::field(kind,"amount").to_raw());
        }
        let by_day = A::date_histogram("date",Interval::Calendar("1d"));
        let by_group = A::terms("status").child("revenue",A::field("sum","amount"))
            .child("rank",A::sort_bucket("revenue","desc"));
        for (name,agg) in [
            ("groups",by_group),("rare",A::rare_terms("status",1)),("auto",A::auto_date_histogram("date",2,"day")),
            ("days",by_day.clone().child("sales",A::rate(Some("amount"),None)).child("inner",by_day)),
            ("nested",A::nested("items").child("scope",A::range_filter("items.date",[(">=".into(),json!("2019-01-01")),("<=".into(),json!("2019-01-01"))].into_iter().collect()).child("hist",A::date_histogram("items.date",Interval::Calendar("year")).child("highest",A::field("max","items.count"))))),
            ("ranges",A::range("amount",[(None,Some(json!(10))),(Some(json!(10)),Some(json!(30))),(Some(json!(30)),None)])),
            ("scripted_days",A::scripted_date_histogram(json!({"source":"return params.day","params":{"day":1704067200000_i64}}),Interval::Calendar("1d"))),
            ("adjusted",A::field("avg","amount").option("missing",json!(35))),
            ("cuts",A::field("percentiles","amount").option("percents",json!([50.0,90.0]))),
            ("ranks",A::field("percentile_ranks","amount").option("values",json!([2,3]))),
            ("text",A::field("significant_text","title").meta("something",json!("example"))),
            ("script",A::scripted_metric("state.n = 0","if (doc['status'].size() != 0 && doc['status'].value == params.status) {state.n++}","return state.n","long n = 0; for (s in states) { n += s } return n").option("params",json!({"status":"beta"})).meta("scope",json!("report"))),
            ("term",A::term_filter("status",json!("beta"))),
            ("priced",A::range_filter("amount",[(">=".into(),json!(10))].into_iter().collect())),
            ("missing",A::field("missing","status")),
            ("next_page",A::composite(vec![json!({"status":{"terms":{"field":"status"}}})],5,Some([("status".into(),json!("alpha"))].into_iter().collect()))),
        ] {aggs.insert(name.into(),agg.to_raw());}
        let mut request = query::Request::new();
        request.set("aggs",Value::Object(aggs));
        let result = c.search(&i,&request.to_raw()).await.unwrap();
        let val = |path| result.aggregation(path).unwrap_or_else(||panic!("missing {path}"));
        for (path,expected) in [("sum.value",45.),("avg.value",15.),("adjusted.value",20.),("min.value",5.),("max.value",30.),("stats.sum",45.),("stats.min",5.),("stats.avg",15.),("stats.max",30.),("stats.count",3.),("value_count.value",3.),("cardinality.value",3.),("groups.buckets.0.revenue.value",30.),("groups.buckets.1.revenue.value",15.),("days.buckets.0.sales.value",15.),("nested.scope.hist.buckets.0.highest.value",2.),("script.value",1.),("term.doc_count",1.),("priced.doc_count",2.),("missing.doc_count",1.)] {
            assert_eq!(val(path).as_f64(),Some(expected),"{path}");
        }
        assert_eq!(val("groups.buckets.0.key"),"beta");
        assert_eq!(val("groups.buckets.1.key"),"alpha");
        assert_eq!(val("rare.buckets").as_array().unwrap().len(),1);
        assert_eq!(val("rare.buckets.0.key"),"beta");
        assert_eq!(val("next_page.buckets.0.key.status"),"beta");
        assert_eq!(val("days.buckets.0.inner.buckets.0.doc_count"),2);
        assert_eq!(val("scripted_days.buckets.0.key"),1704067200000_i64);
        assert_eq!(val("scripted_days.buckets.0.doc_count"),4);
        assert_eq!(val("auto.buckets").as_array().unwrap().len(),2);
        assert_eq!(val("ranges.buckets").as_array().unwrap().iter().map(|b|b["doc_count"].as_u64().unwrap()).collect::<Vec<_>>(),[1,1,1]);
        assert_eq!(val("cuts.values.50.0"),10.);
        assert!(result.aggregation("cuts.values.99.0").is_none());
        for path in ["ranks.values.2.0","ranks.values.3.0","cuts.values.90.0"] {assert!(val(path).is_number());}
        assert!(result.aggregation("ranks.values.5.0").is_none());
        assert_eq!(val("script.meta.scope"),"report");
        assert_eq!(val("text.meta.something"),"example");
        assert_eq!(val("text.buckets"),&json!([]));
        assert_eq!(result.total().unwrap().value,4);
        for (text, id) in [("Aggregation", "a"), ("Term filter", "c")] {
            let hits = c.search(&i,&json!({"query":query::text("match","title",text,None)})).await.unwrap().hits().unwrap();
            assert_eq!(hits.len(),1);
            assert_eq!(hits[0].document.id.as_deref(),Some(id));
        }
        let selector = A::pipeline("bucket_selector",json!({"total":"total_count"})).option("script",json!("params.total > 0"));
        assert_eq!(selector.to_raw()["bucket_selector"]["script"],"params.total > 0");
        let page = A::bucket_sort(vec![json!({"total_count":{"order":"desc"}})],Some(1),Some(2)).to_raw();
        assert_eq!(page["bucket_sort"]["size"],2);
        assert_eq!(page["bucket_sort"]["from"],1);
        assert_eq!(A::pipeline("cumulative_sum",json!("total_count")).to_raw()["cumulative_sum"]["buckets_path"],"total_count");
        assert_eq!(A::rate(Some("amount"),Some("year")).to_raw()["rate"]["unit"],"year");
        let props = Properties::new([Field::new("status","keyword")]);
        for filter in [query::term("status","alpha"),parse_filter(&props,"status:\"alpha\"").unwrap().strict().unwrap()] {
            request.post_filter(filter);
            let res = c.search(&i,&request.to_raw()).await.unwrap();
            assert_eq!(res.total().unwrap().value,2);
            assert!(res.hits().unwrap().iter().all(|h|h.document.source["status"]=="alpha"));
            assert_eq!(res.aggregation("sum.value"),Some(&json!(45.0)));
        }
    }).await;
    client.delete_index(&index).await.unwrap();
    outcome.unwrap();
}

#[test]
fn date_alias_uses_only_valid_terms() {
    use sigmie::analytics::{Breakdown, Direction, Metric, Scopes};
    use sigmie::search::Field;
    let field = Field::raw("custom", json!({"type":"date","format":"yyyy/MM/dd"}));
    let widget = Breakdown {
        name: "days",
        date_field: "date",
        from: "2026-11-01",
        to: "2026-11-02",
        group_by: "custom",
        metric: Metric::CountValues("date"),
        limit: 10u32.try_into().unwrap(),
        direction: Direction::Descending,
        bucket_aliases: &[("Opening day", &[json!("2026/11/01")])],
        group_type: Some(&field),
    };
    let scopes = Scopes::default();
    let raw = widget.aggregation(&scopes);
    assert_eq!(raw["days"]["aggs"]["groups"]["terms"]["exclude"], json!(["2026/11/01"]));
    let result = widget.extract(
        &scopes,
        &json!({"days":{"alias_0":{"doc_count":1,"metric":{"value":1}}}}),
    );
    assert_eq!(result["rows"][0]["key"], "Opening day");
    assert_eq!(result["rows"][0]["source_keys"], json!(["2026/11/01"]));
}
