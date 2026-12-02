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
async fn analytics_execution_keeps_php_search_completeness_and_diagnostics() {
    use sigmie::{analytics::Dashboard, search::MultiSearch};

    let oracle: Value = serde_json::from_str(include_str!("../../parity/analytics/windows.json")).unwrap();
    for (case, expected) in oracle["status"].as_object().unwrap() {
        let payload = &expected["payload"];
        let direct = payload.to_string();
        let batch = json!({"responses":[payload]}).to_string();
        let (client, server) = fixture(Engine::Elasticsearch, &[(200, &direct), (200, &direct), (200, &batch)]);
        let dashboard = Dashboard::default();
        let mut multi = MultiSearch::new();
        multi.new_analytics("orders", "dashboard", |_| {});

        let combined = dashboard.execute_with_hits(&client, "orders").await;
        if expected["dashboard"].is_null() {
            let result = combined.as_ref().unwrap();
            assert_eq!(result["hits"], payload["hits"]);
            assert_eq!(result["took"], payload["took"]);
            assert_eq!(result["timed_out"], expected["formatted"]);
        }
        let outcomes = [
            ("dashboard", combined.map(|_| ())),
            ("search", client.search("orders", &json!({"size":1})).await.map(|_| ())),
            ("batch", multi.execute(&client).await.map(|_| ())),
        ];
        for (path, result) in outcomes {
            match result {
                Ok(()) => assert!(expected[path].is_null(), "{case} {path}: expected an error"),
                Err(Error::Engine(error)) => {
                    assert_eq!(json!(error.status), expected[path], "{case} {path}");
                    assert_eq!(&error.payload, payload, "{case} {path}");
                }
                Err(error) => panic!("{case} {path}: {error}"),
            }
        }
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
        assert!(output.entries().iter().all(|entry| entry.context().is_none()));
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
    replaced["responses"][2]["hits"]["hits"][0]["sort"] = json!([u64::MAX]);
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
    assert!(php.entries().iter().all(|entry| entry.context().is_none()));
    assert_eq!(next.hits(), actual.hits());
    assert_eq!(actual, next);
    assert_eq!(first.entries()[1].hits()[0]["_id"], "old");
    assert_eq!(next.entries()[1].hits()[0]["_id"], "new");
    assert_eq!(next.entries()[1].value(), &replaced["responses"][2]);
    assert_eq!(php.entries()[1].value()["processing_time_ms"], 3);
    assert_eq!(php.entries()[1].hits()[0]["sort"], json!([u64::MAX.to_string()]));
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
            "custom":[{"_id":"first"},{"_id":"second"},{"_id":"new","fields":[],"sort":[u64::MAX]}],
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

#[tokio::test]
async fn batch_search_contexts_survive_execution_and_both_replay_formats() {
    use sigmie::SigmieIndex;
    use sigmie::search::{Field, MultiSearch, Properties};
    use sigmie::semantic::{SemanticField, SemanticInput, SemanticQuery, VectorField};

    let response = json!({"responses":[
        {"hits":{"hits":[{"_id":"first"}]}},
        {"hits":{"hits":[{"_id":"second"}]}},
        {"aggregations":{}},
        {"hits":{"hits":[{"_id":"third"}]}},
        {"hits":{"hits":[{"_id":"fourth"}]}}
    ]});
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &response.to_string())]);
    let properties = Properties::new([
        Field::new("title", "text"),
        Field::new("genre", "keyword").disjunctive(),
    ]);
    let index = SigmieIndex::new(client, "books", properties)
        .unwrap()
        .with_semantic_fields([SemanticField::new("title", [VectorField::accuracy(1, 2).unwrap()])]);
    let mut batch = MultiSearch::new();
    let mut keyword = index.search_request();
    keyword.query("atlas").size = 2;
    batch.add(index.name(), "keyword", keyword.clone());
    keyword.query("guide").offset(3).size = 5;

    let mut inputs = [SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))];
    let atlas = index
        .prepare_semantic_search(&inputs, |search, _| {
            search.query("volumes").offset(6).size = 3;
            search.facets = "genre".into();
            search.selection = "genre:fiction".into();
        })
        .await
        .unwrap();
    inputs[0].input = SemanticInput::Vector(vec![0., 1.]);
    let guide = index
        .prepare_semantic_search(&inputs, |search, _| {
            search.query("manuals").offset(12).size = 4;
        })
        .await
        .unwrap();
    batch
        .semantic(index.name(), "semantic", atlas)
        .add(index.name(), "keyword", keyword)
        .semantic(index.name(), "semantic", guide);

    let executed = batch.execute(index.client()).await.unwrap();
    let captured = batch.format_response(Engine::Elasticsearch, &response).unwrap();
    let php = batch.format_php_response(Engine::Elasticsearch, &response).unwrap();
    assert_eq!(executed, captured);
    assert_eq!(executed, php);
    let entries = executed.entries();
    assert_eq!(entries.len(), 4);
    for (entry, (text, size, from, id)) in entries.iter().zip([
        ("atlas", 2, 0, "first"),
        ("volumes", 3, 6, "second"),
        ("guide", 5, 3, "third"),
        ("manuals", 4, 12, "fourth"),
    ]) {
        let context = entry.context().unwrap();
        assert_eq!(context.queries.last().unwrap().text, text);
        assert_eq!((context.size, context.from), (size, from));
        assert_eq!(entry.hits()[0]["_id"], id);
    }
    assert_eq!(entries[0].context().unwrap().queries.len(), 1);
    assert_eq!(entries[1].context().unwrap().facet_fields, ["genre"]);
    assert_eq!(entries[1].context().unwrap().facet_filter, "(genre:fiction)");
    assert_eq!(entries[2].context().unwrap().queries.len(), 2);
    for index in [0, 2] {
        assert!(entries[index].context().unwrap().semantic_queries.is_empty());
        assert_eq!(entries[index].value()["semantic"], false);
    }
    for (index, vector) in [(1, vec![1., 0.]), (3, vec![0., 1.])] {
        assert_eq!(
            entries[index].context().unwrap().semantic_queries[0].input,
            SemanticInput::Vector(vector)
        );
        assert_eq!(entries[index].value()["semantic"], true);
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /_msearch HTTP/1.1");
    let slots = requests[0].ndjson();
    assert_eq!(slots.len(), 10);
    assert_eq!(slots[3]["knn"][0]["query_vector"], json!([1., 0.]));
    assert_eq!(slots[9]["knn"][0]["query_vector"], json!([0., 1.]));
}
