use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sigmie::engine::{Document, Engine, Error, Refresh};

use crate::loopback::fixture;

#[test]
fn document_models_round_trip_the_source_and_report_conversion_errors() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Product<'a> {
        #[serde(rename = "product_name")]
        name: &'a str,
        serial: u64,
    }

    let product = Product {
        name: "Trail backpack",
        serial: u64::MAX,
    };
    let document = Document::from_model(&product).unwrap().with_id("pack");
    assert_eq!(
        document.to_raw(),
        json!({"_id":"pack","_source":{"product_name":"Trail backpack","serial":u64::MAX}})
    );
    assert_eq!(document.deserialize::<Product<'_>>().unwrap(), product);
    assert!(matches!(
        Document::from_model([1, 2]),
        Err(Error::InvalidDocumentSource)
    ));

    let invalid_map = std::collections::BTreeMap::from([((0, 0), "invalid key")]);
    let error = Document::from_model(invalid_map).unwrap_err();
    assert!(matches!(error, Error::DocumentSerialization(_)));
    assert!(std::error::Error::source(&error).is_some());

    let incomplete = Document::new(json!({"product_name":"Trail backpack"}));
    let error = incomplete.deserialize::<Product<'_>>().unwrap_err();
    assert!(matches!(error, Error::DocumentDeserialization(_)));
    assert!(std::error::Error::source(&error).is_some());
}

#[tokio::test]
async fn match_assertions_cap_total_hits_and_reject_missing_totals() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"hits":{"total":{"value":1,"relation":"gte"},"hits":[]}}"#),
            (200, r#"{"hits":{"hits":[]}}"#),
        ],
    );
    let index = sigmie::testing::IndexAssertions::new(&client, "movies");
    let clauses = [json!({"term":{"category":"classic"}})];
    index.assert_match(&clauses, true).await.unwrap();
    assert!(matches!(
        index.assert_match(&clauses, false).await,
        Err(Error::InvalidResponse(_))
    ));
    for request in server.join().unwrap() {
        assert_eq!(request.line, "POST /movies/_search HTTP/1.1");
        assert_eq!(
            request.json(),
            json!({"query":{"bool":{"filter":clauses}},"size":0,"track_total_hits":1})
        );
    }
}

#[tokio::test]
async fn test_source_paths_try_shorter_prefixes_when_the_leaf_is_absent() {
    // SearchCorrectnessTest::test_source_paths_try_shorter_prefixes_when_the_leaf_is_absent
    let doc = Document::new(json!({
        "book.author": { "rank": 1, "year": null },
        "book": { "author": { "name": "Ada", "year": 2000 } },
    }));
    assert_eq!(doc.get("book.author.name"), Some(&json!("Ada")));
    assert_eq!(doc.get("book.author.year"), Some(&Value::Null));
}

#[tokio::test]
async fn test_dot_only_ids_use_document_body_operations() {
    // AliveCollectionCorrectnessTest::test_dot_only_ids_use_document_body_operations
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"docs":[]}"#),
            (200, r#"{"items":[{"delete":{"status":200,"result":"deleted"}}]}"#),
        ],
    );
    let collection = client.collection("movies");
    assert!(!collection.has("..").await.unwrap());
    assert!(collection.remove(".").await.unwrap());
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /movies/_mget HTTP/1.1");
    assert_eq!(requests[0].json(), json!({ "docs": [{ "_id": ".." }] }));
    assert_eq!(requests[1].line, "POST /movies/_bulk?refresh=false HTTP/1.1");
    assert_eq!(requests[1].ndjson(), [json!({ "delete": { "_id": "." } })]);
}

#[tokio::test]
async fn test_multiget_preserves_literal_commas_in_field_names() {
    // AliveCollectionCorrectnessTest::test_multiget_preserves_literal_commas_in_field_names
    // HttpAddressedTest::test_multi_get_keeps_sources_when_found_is_filtered_out
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"docs":[{"_source":{"last, first":"Alien"}},{"found":false}]}"#)],
    );
    let docs = client
        .collection("movies")
        .only(["last, first"])
        .get_many(&["found", "missing"])
        .await
        .unwrap();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].get("last, first"), Some(&json!("Alien")));
    assert_eq!(
        server.join().unwrap()[0].json()["docs"][0]["_source"],
        json!({ "includes": ["last, first"] })
    );
}

#[tokio::test]
async fn test_bulk_delete_surfaces_an_item_failure_after_a_missing_document() {
    // AliveCollectionCorrectnessTest::test_bulk_delete_surfaces_an_item_failure_after_a_missing_document
    // AliveCollectionCorrectnessTest::test_bulk_delete_returns_false_for_a_missing_document
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (
                200,
                r#"{"errors":false,"items":[{"delete":{"status":404,"result":"not_found"}}]}"#,
            ),
            (
                200,
                r#"{"errors":true,"items":[{"delete":{"status":404,"result":"not_found"}},{"delete":{"status":429,"error":{"type":"es_rejected_execution_exception","reason":"write queue is full"}}}]}"#,
            ),
        ],
    );
    let collection = client.collection("movies");
    assert!(!collection.remove_many(&["missing"]).await.unwrap());
    let error = collection.remove_many(&["missing", "rejected"]).await.unwrap_err();
    assert_eq!(error.status(), Some(429));
    assert_eq!(error.kind(), Some("es_rejected_execution_exception"));
    let Error::Bulk(response) = error else {
        panic!("expected item-level error");
    };
    assert_eq!(
        response.failures().next().unwrap().error["reason"],
        "write queue is full"
    );
    server.join().unwrap();
}

#[tokio::test]
async fn test_merge_exposes_every_failed_item_with_its_status_and_id() {
    // AliveCollectionCorrectnessTest::test_merge_exposes_every_failed_item_with_its_status_and_id
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"errors":true,"items":[
      {"update":{"_id":"bad-mapping","status":400,"error":{"type":"strict_dynamic_mapping_exception"}}},
      {"update":{"_id":"conflict","status":409,"error":{"type":"version_conflict_engine_exception"}}},
      {"update":{"_id":"overloaded","status":429,"error":{"type":"es_rejected_execution_exception"}}}
    ]}"#,
        )],
    );
    let docs = ["bad-mapping", "conflict", "overloaded"].map(|id| Document::new(json!({})).with_id(id));
    let error = client.collection("movies").merge(&docs).await.unwrap_err();
    assert_eq!(error.status(), Some(400));
    let Error::Bulk(response) = error else {
        panic!("expected item-level errors");
    };
    let failures = response
        .failures()
        .map(|item| (item.id.as_deref().unwrap(), item.status))
        .collect::<Vec<_>>();
    assert_eq!(failures, [("bad-mapping", 400), ("conflict", 409), ("overloaded", 429)]);
    server.join().unwrap();
}

#[tokio::test]
async fn test_bulk_write_preserves_generated_id_when_a_replica_fails() {
    // AliveCollectionCorrectnessTest::test_bulk_write_preserves_generated_id_when_a_replica_fails
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"errors":false,"items":[{"create":{"status":201,"_id":"generated","_index":"movies-01","_shards":{"total":2,"successful":1,"failed":1}}}]}"#,
        )],
    );
    let error = client
        .collection("movies")
        .add(Document::new(json!({})))
        .await
        .unwrap_err();
    let Error::Bulk(response) = error else {
        panic!("expected failed replica in bulk response");
    };
    let item = response.failures().next().unwrap();
    assert_eq!(item.id.as_deref(), Some("generated"));
    assert_eq!(item.index.as_deref(), Some("movies-01"));
    assert_eq!(item.raw["_shards"]["failed"], 1);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].ndjson(), [json!({ "create": {} }), json!({})]);
}

#[tokio::test]
async fn test_merge_retries_only_the_rejected_batch_on_a_smaller_server_limit() {
    // AliveCollectionCorrectnessTest::test_merge_retries_only_the_rejected_batch_on_a_smaller_server_limit
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (413, r#"{"error":"content_too_long"}"#),
            (
                200,
                r#"{"items":[{"create":{"status":201,"_id":"first","_index":"movies"}}]}"#,
            ),
            (
                200,
                r#"{"items":[{"create":{"status":201,"_id":"second","_index":"movies"}}]}"#,
            ),
        ],
    );
    let docs = ["first", "second"].map(|title| Document::new(json!({ "title": title })));
    let response = client.collection("movies").merge(&docs).await.unwrap();
    assert_eq!(
        response
            .items
            .iter()
            .map(|item| item.id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    let requests = server.join().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.ndjson().len())
            .collect::<Vec<_>>(),
        [4, 2, 2]
    );
    assert_eq!(requests[1].ndjson()[1]["title"], "first");
    assert_eq!(requests[2].ndjson()[1]["title"], "second");
}

#[tokio::test]
async fn test_merge_batches_large_documents_and_reports_failures_across_batches() {
    // AliveCollectionCorrectnessTest::test_merge_batches_large_documents_and_reports_failures_across_batches
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (
                200,
                r#"{"items":[{"update":{"status":400,"_id":"first","error":{"type":"mapper_parsing_exception"}}}]}"#,
            ),
            (
                200,
                r#"{"items":[{"create":{"status":201,"_id":"generated","_index":"movies-01"}}]}"#,
            ),
            (
                200,
                r#"{"items":[{"update":{"status":400,"_id":"last","error":{"type":"mapper_parsing_exception"}}}]}"#,
            ),
        ],
    );
    let body = "a".repeat(3 * 1024 * 1024);
    let docs = [
        Document::new(json!({ "body": body })).with_id("first"),
        Document::new(json!({ "body": body, "title": "generated" })),
        Document::new(json!({ "body": body })).with_id("last"),
    ];
    let error = client.collection("movies").merge(&docs).await.unwrap_err();
    let Error::Bulk(response) = error else {
        panic!("expected failed items");
    };
    assert_eq!(
        response
            .failures()
            .map(|item| item.id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["first", "last"]
    );
    assert_eq!(response.items[1].id.as_deref(), Some("generated"));
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| request.body.len() < 5 * 1024 * 1024));
}

#[tokio::test]
async fn test_clear_refreshes_pending_writes_before_selecting_documents() {
    // AliveCollectionCorrectnessTest::test_clear_refreshes_pending_writes_before_selecting_documents
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "{}"), (200, "{}")]);
    client
        .collection("movies")
        .with_refresh(Refresh::WaitFor)
        .clear()
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /movies/_refresh HTTP/1.1");
    assert_eq!(requests[1].line, "POST /movies/_delete_by_query?refresh=true HTTP/1.1");
    assert_eq!(requests[1].json(), json!({ "query": { "match_all": {} } }));
}

#[tokio::test]
async fn test_update_by_query_reports_conflicts_without_item_errors() {
    // HttpAddressedTest::test_update_by_query_reports_conflicts_without_item_errors
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"timed_out":false,"version_conflicts":1,"failures":[]}"#)],
    );
    let result = client
        .update_by_query("movies", &json!({ "query": { "match_all": {} } }), Refresh::None)
        .await;
    let Err(Error::Engine(error)) = result else {
        panic!("expected failed update");
    };
    assert_eq!(error.payload["version_conflicts"], 1);
    assert_eq!(
        server.join().unwrap()[0].line,
        "POST /movies/_update_by_query?refresh=false HTTP/1.1"
    );
}

#[tokio::test]
async fn test_bulk_errors_filtered_to_item_reasons_raise_the_item_error() {
    // HttpAddressedTest::test_bulk_errors_filtered_to_item_reasons_raise_the_item_error
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"items":[{"create":{"error":{"type":"version_conflict_engine_exception"}}}]}"#,
        )],
    );
    let error = client
        .collection("movies")
        .add(Document::new(json!({})))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), Some("version_conflict_engine_exception"));
    server.join().unwrap();
}

#[tokio::test]
async fn an_interrupted_bulk_keeps_previously_confirmed_item_results() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (413, r#"{"error":"content_too_long"}"#),
            (
                200,
                r#"{"items":[{"create":{"status":201,"_id":"first","_index":"movies"}}]}"#,
            ),
            (503, r#"{"error":{"type":"unavailable_shards_exception"}}"#),
        ],
    );
    let docs = ["first", "second"].map(|title| Document::new(json!({ "title": title })));
    let error = client.collection("movies").merge(&docs).await.unwrap_err();
    assert_eq!(error.status(), Some(503));
    assert_eq!(error.kind(), Some("unavailable_shards_exception"));
    let Error::BulkInterrupted { partial, .. } = error else {
        panic!("expected interrupted bulk");
    };
    assert_eq!(partial.items.len(), 1);
    assert_eq!(partial.items[0].id.as_deref(), Some("first"));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
async fn bulk_and_delete_by_query_failures_cannot_look_successful() {
    // HttpAddressedTest::test_bulk_with_only_the_error_flag_rejects_failed_writes
    // HttpAddressedTest::test_clear_reports_delete_by_query_failures
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"errors":true}"#),
            (
                200,
                r#"{"failures":[{"status":409,"cause":{"type":"version_conflict_engine_exception"}}],"deleted":0}"#,
            ),
        ],
    );
    let bulk = sigmie::engine::BulkOperation::Delete { id: "missing".into() };
    assert!(client.bulk("movies", &[bulk], Refresh::None, false).await.is_err());
    let error = client
        .delete_by_query("movies", &json!({"match_all":{}}), Refresh::Immediate)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), Some("version_conflict_engine_exception"));
    assert_eq!(error.status(), Some(409));
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn single_document_preserves_the_engine_payload_too_large_error() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            413,
            r#"{"error":{"type":"content_too_long_exception","reason":"too large"},"status":413}"#,
        )],
    );
    let error = client
        .collection("movies")
        .add(Document::new(json!({"title":"large"})))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(413));
    assert_eq!(error.kind(), Some("content_too_long_exception"));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[test]
fn dotted_document_projection_collects_values_across_lists_and_objects() {
    let source = Document::new(json!({"orders":[
        {"product.code":"A"},
        {"product":{"code":["B","C"]}},
        {"product":{"code":null}},
        {"product":false},
        {"other":"unrelated"}
    ],"details":{"0":"paid"}}));
    assert_eq!(
        source.values_at("orders.product.code"),
        [&json!("A"), &json!("B"), &json!("C")]
    );
    assert_eq!(source.values_at("details"), [&json!({"0":"paid"})]);
    assert!(source.values_at("orders.product.missing").is_empty());
}

#[tokio::test]
async fn multi_get_errors_report_the_item_status_for_reads_and_patches() {
    use sigmie::search::{Field, Properties};
    use sigmie::semantic::{FieldKind, SemanticField};

    for (status, expected) in [(None, 0), (Some(403), 403)] {
        let mut item = json!({"_id":"1","error":{"type":"security_exception","reason":"access denied"}});
        if let Some(status) = status {
            item["status"] = json!(status);
        }
        let body = json!({"docs":[item]}).to_string();
        let (client, server) = fixture(Engine::Elasticsearch, &[(200, &body), (200, &body)]);
        let read = client
            .multi_get("movies", &json!({"ids":["1"]}), None)
            .await
            .unwrap_err();
        let mut label = SemanticField::new("label", []);
        label.kind = FieldKind::Combo(vec!["title".into()]);
        let patch = client
            .collection("movies")
            .with_properties(Properties::new([Field::new("title", "keyword")]))
            .with_semantic_fields([label])
            .merge(&[Document::new(json!({"title":"Alien"})).with_id("1")])
            .await
            .unwrap_err();
        for error in [read, patch] {
            assert_eq!(error.status(), Some(expected));
            assert_eq!(error.kind(), Some("security_exception"));
        }
        assert_eq!(server.join().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn multi_get_sends_source_fields_and_explicit_realtime() {
    // HttpAddressedTest::test_mget_sends_list_parameters_as_comma_separated_values
    let response = r#"{"docs":[]}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, response)]);
    let body = json!({"docs":[{"_id":"1","_source":{"includes":["title","year"]}}]});
    assert!(client.multi_get("movies", &body, Some(false)).await.unwrap().is_empty());
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /movies/_mget?realtime=false HTTP/1.1");
    assert_eq!(requests[0].json(), body);
}
