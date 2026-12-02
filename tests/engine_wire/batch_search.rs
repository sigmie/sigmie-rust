use std::net::TcpListener;

use serde_json::{Value, json};
use sigmie::engine::{Client, Engine, Error, MultiSearchRequest};

use crate::loopback::fixture;

#[tokio::test]
async fn test_pit_multi_search_omits_the_index() {
    // SearchCorrectnessTest::test_pit_multi_search_omits_the_index
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"responses":[{"hits":{"total":0,"hits":[]}}]}"#)],
    );
    let body = json!({ "pit": { "id": "snapshot" } });
    let results = client
        .multi_search(&[MultiSearchRequest::new("orders", body.clone())])
        .await
        .unwrap();
    assert_eq!(results[0].total().unwrap().value, 0);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /_msearch HTTP/1.1");
    assert_eq!(requests[0].ndjson(), [json!({}), body]);
}

#[tokio::test]
async fn test_empty_multi_search_returns_no_results_without_sending_a_request() {
    // SearchCorrectnessTest::test_empty_multi_search_returns_no_results_without_sending_a_request
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        Engine::Elasticsearch,
    )
    .unwrap();
    assert!(client.multi_search(&[]).await.unwrap().is_empty());
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[tokio::test]
async fn test_multi_search_surfaces_a_failed_new_search_item() {
    // SearchCorrectnessTest::test_multi_search_surfaces_a_failed_new_search_item
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"responses":[{"status":404,"error":{"type":"index_not_found_exception"}}]}"#,
        )],
    );
    let error = client
        .multi_search(&[MultiSearchRequest::new("missing", json!({}))])
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.kind(), Some("index_not_found_exception"));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].ndjson(), [json!({ "index": "missing" }), json!({})]);
}

#[tokio::test]
async fn test_direct_search_and_multi_search_reject_partial_hits() {
    // HttpAddressedTest::test_direct_search_rejects_partial_hits
    // HttpAddressedTest::test_multi_search_rejects_partial_hits
    let failures = [
        r#""timed_out":true"#,
        r#""_clusters":{"total":2,"partial":1,"successful":1}"#,
        r#""_clusters":{"total":2,"failed":1,"successful":1}"#,
        r#""_shards":{"total":2,"successful":1,"failed":1}"#,
        r#""_shards":{"total":2,"successful":1,"failed":0}"#,
    ];
    for failure in failures {
        let payload = format!("{{{failure},\"hits\":{{\"total\":0,\"hits\":[]}}}}");
        let multi = format!("{{\"responses\":[{payload}]}}");
        let (client, server) = fixture(Engine::Elasticsearch, &[(200, &payload), (200, &multi)]);
        let body = json!({ "query": { "match_all": {} } });
        assert!(matches!(client.search("movies", &body).await, Err(Error::Engine(_))));
        assert!(matches!(
            client.multi_search(&[MultiSearchRequest::new("movies", body)]).await,
            Err(Error::Engine(_))
        ));
        server.join().unwrap();
    }
}

#[tokio::test]
async fn analytics_batch_keeps_widget_results_and_raw_rows() {
    use sigmie::analytics::{Table, Widget};
    use sigmie::search::MultiSearch;

    let first = json!({"_id":"row","_source":{"0":"paid","details":{"0":"online"}}});
    let second = json!({"_id":"raw","_source":{"0":"paid"}});
    let analytics = json!({
        "aggregations":{"orders":{"hits":{"hits":{"hits":[first]}}}},
        "hits":{"hits":[first]}
    });
    let raw = json!({"responses":[analytics,{"hits":{"hits":[second]}}]});
    let body = raw.to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &body)]);
    let mut batch = MultiSearch::new();
    batch.new_analytics("sales", "orders", |dashboard| {
        dashboard.add(Widget::Table(Table {
            name: "orders",
            date_field: "date",
            from: "2026-01-01",
            to: "2027-01-01",
            limit: 1,
            source: Default::default(),
            sort: None,
        }));
        dashboard.search(|options| {
            options.insert("size".into(), json!(1));
        });
        let mut both = analytics.clone();
        both["hits"]["hits"].as_array_mut().unwrap().push(second.clone());
        let combined = dashboard.format_response_with_hits(&both).unwrap();
        assert_eq!(combined["widgets"]["orders"]["rows"][0]["document"], first["_source"]);
        assert_eq!(combined["hits"]["hits"][0]["_source"], first["_source"]);
        assert_eq!(combined["hits"]["hits"][1]["_source"], second["_source"]);
    });
    batch.raw("sales", "orders", json!({"size":1}));

    let result = batch.execute(&client).await.unwrap();
    let reformatted = batch.format_response(Engine::Elasticsearch, &raw).unwrap();
    assert_eq!(result, reformatted);
    for output in [result, reformatted] {
        assert_eq!(
            output.entries()[0].value()["orders"]["rows"][0]["document"],
            first["_source"]
        );
        assert_eq!(output.entries()[0].hits(), [first.clone()]);
        assert_eq!(output.entries()[1].value(), &raw["responses"][1]);
        assert_eq!(output.hits(), [&first, &second]);
        assert_eq!(output.grouped_hits(), json!({"orders":[first, second]}));
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[0].ndjson()[1]["size"], 1);
    assert_eq!(
        requests[0].ndjson()[1]["aggs"]["orders"]["aggs"]["hits"]["top_hits"]["size"],
        1
    );
}

#[tokio::test]
async fn batch_custom_formatters_receive_their_slices_and_keep_raw_hits() {
    use sigmie::search::MultiSearch;
    let original = json!({"responses":[
        {"took":1,"hits":{"hits":[{"_id":"first"}]}},
        {"took":2,"hits":{"hits":[{"_id":"second"}]}},
        {"took":3,"hits":{"hits":[{"_id":"old"}]}},
        {"took":4}
    ]});
    let mut replaced = original.clone();
    replaced["responses"][2]["hits"]["hits"][0]["_id"] = json!("new");
    replaced["responses"][2]["hits"]["hits"][0]["fields"] = json!([]);
    let history = replaced.to_string();
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, &history),
            (
                200,
                r#"{"responses":[{"status":400,"error":{"reason":"bad query"}},{},{},{}]}"#,
            ),
            (503, r#"{"error":{"reason":"broken request"}}"#),
        ],
    );
    let raw = |name| MultiSearchRequest::new(name, json!({"query":{"match_all":{}}}));
    let mut batch = MultiSearch::new();
    batch
        .custom("custom", [raw("first"), raw("second")], |slices| {
            Ok(Value::Array(slices.iter().map(|slice| slice["took"].clone()).collect()))
        })
        .raw(
            "products",
            "custom",
            json!({"query":{"match_all":{}},"script_fields":[],"runtime_mappings":[{"type":"long"}]}),
        )
        .custom("scalar", [raw("scalar")], |_| Ok(json!("matches")));
    let first = batch.format_response(Engine::Elasticsearch, &original).unwrap();
    let next = batch.format_response(Engine::Elasticsearch, &replaced).unwrap();
    let actual = batch.execute(&client).await.unwrap();
    let php = batch.format_php_response(Engine::Elasticsearch, &replaced).unwrap();
    assert_eq!(next.hits(), actual.hits());
    assert_eq!(actual, next);
    assert_eq!(first.entries()[1].hits()[0]["_id"], "old");
    assert_eq!(next.entries()[1].hits()[0]["_id"], "new");
    assert_eq!(next.entries()[1].value(), &replaced["responses"][2]);
    assert_eq!(php.entries()[1].value()["processing_time_ms"], 3);
    assert_eq!(
        next.entries().iter().map(|entry| entry.name()).collect::<Vec<_>>(),
        ["custom", "custom", "scalar"]
    );
    assert_eq!(next.entries()[0].value(), &json!([1, 2]));
    assert_eq!(next.entries()[2].value(), &json!("matches"));
    assert!(next.entries()[2].hits().is_empty());
    assert_eq!(
        next.grouped_hits(),
        json!({
            "custom":[{"_id":"first"},{"_id":"second"},{"_id":"new","fields":[]}],
            "scalar":[]
        })
    );
    assert_eq!(php.grouped_hits()["custom"][2]["fields"], json!({}));
    for raw in [
        json!({"error":{"reason":"broken request"}}),
        json!({"responses":[{"status":400,"error":{"reason":"bad query"}},{},{},{}]}),
    ] {
        assert!(batch.format_response(Engine::Elasticsearch, &raw).is_err());
    }
    let first_error = batch.execute(&client).await.err().unwrap();
    assert_eq!(first_error.status(), Some(400));
    assert_eq!(first_error.reason(), Some("bad query"));
    let second_error = batch.execute(&client).await.err().unwrap();
    assert_eq!(second_error.status(), Some(503));
    assert_eq!(second_error.reason(), Some("broken request"));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].ndjson()[1]["query"], json!({"match_all":{}}));
    assert_eq!(requests[0].ndjson()[5]["script_fields"], json!({}));
    assert_eq!(
        requests[0].ndjson()[5]["runtime_mappings"],
        json!({"0":{"type":"long"}})
    );
    let extra_slot = json!({"responses":[{},{},{},{},{}]});
    assert!(batch.format_response(Engine::Elasticsearch, &extra_slot).is_err());
}
