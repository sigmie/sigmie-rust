use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::ControlFlow;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use flate2::{Compression, write::GzEncoder};

use serde_json::{Value, json};
use sigmie::engine::{AliasAction, Client, Document, Engine, Error, MultiSearchRequest, Refresh};

struct Request {
    line: String,
    headers: Vec<String>,
    body: String,
}

impl Request {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("JSON request body")
    }

    fn ndjson(&self) -> Vec<Value> {
        assert!(
            self.headers
                .iter()
                .any(|header| header == "content-type: application/x-ndjson\r\n")
        );
        assert!(self.body.ends_with('\n'));
        self.body
            .lines()
            .map(|line| serde_json::from_str(line).expect("NDJSON request line"))
            .collect()
    }
}

fn read_request(stream: &mut TcpStream) -> Request {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
            break;
        }
        headers.push(header);
    }
    let size = headers
        .iter()
        .find_map(|header| header.strip_prefix("content-length: "))
        .map_or(0, |size| size.trim().parse().unwrap());
    let mut body = vec![0; size];
    reader.read_exact(&mut body).unwrap();
    Request {
        line: line.trim_end().into(),
        headers,
        body: String::from_utf8(body).unwrap(),
    }
}

fn fixture(engine: Engine, responses: &[(u16, &str)]) -> (Client, JoinHandle<Vec<Request>>) {
    let responses = responses
        .iter()
        .map(|(status, body)| (*status, "", body.as_bytes().to_vec()))
        .collect();
    fixture_with_headers(engine, responses)
}

fn fixture_with_headers(
    engine: Engine,
    responses: Vec<(u16, &'static str, Vec<u8>)>,
) -> (Client, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        responses.into_iter().map(|(status, headers, body)| {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            let reason = match status {
                200 => "OK",
                201 => "Created",
                307 => "Temporary Redirect",
                400 => "Bad Request",
                403 => "Forbidden",
                404 => "Not Found",
                413 => "Content Too Large",
                429 => "Too Many Requests",
                503 => "Unavailable",
                _ => panic!("unexpected fixture status"),
            };
            write!(stream, "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len()).unwrap();
            stream.write_all(&body).unwrap();
            request
        }).collect()
    });
    (Client::new(&endpoint, engine).unwrap(), server)
}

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
async fn test_pit_search_uses_the_cluster_endpoint() {
    // SearchCorrectnessTest::test_pit_search_uses_the_cluster_endpoint
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "{}")]);
    let body = json!({ "pit": { "id": "snapshot" } });
    client.search("orders", &body).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /_search HTTP/1.1");
    assert_eq!(requests[0].json(), body);
}

#[tokio::test]
async fn test_lazy_query_uses_the_supplied_snapshot() {
    // SearchCorrectnessTest::test_lazy_query_uses_the_supplied_snapshot
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, r#"{"hits":{"hits":[]}}"#)]);
    let snapshot = json!({ "id": "snapshot", "keep_alive": "3m" });
    client
        .scan("orders", &json!({ "pit": snapshot }), "1m", |_| {
            panic!("empty page")
        })
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /_search HTTP/1.1");
    assert_eq!(requests[0].json()["pit"], snapshot);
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
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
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
    assert_eq!(
        requests[0].ndjson(),
        [json!({ "index": "missing" }), json!({})]
    );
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
        assert!(matches!(
            client.search("movies", &body).await,
            Err(Error::Engine(_))
        ));
        assert!(matches!(
            client
                .multi_search(&[MultiSearchRequest::new("movies", body)])
                .await,
            Err(Error::Engine(_))
        ));
        server.join().unwrap();
    }
}

#[tokio::test]
async fn test_search_response_preserves_the_raw_numeric_keys_and_unsigned_long_digits() {
    // HttpAddressedTest::test_unsigned_long_sort_values_preserve_every_digit
    // HttpAddressedTest::test_serializing_http_hits_preserves_numeric_search_metadata_keys
    // SearchCorrectnessTest::test_formatted_hit_sources_keep_numeric_field_names
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{
        "hits":{"total":{"value":1,"relation":"eq"},"hits":[{
          "_id":"result","_score":"Infinity","sort":[18446744073709551615],
          "_source":{"0":"zero","1":"one"},"fields":{"0":[10]},
          "inner_hits":{"top":{"hits":{"hits":[{"_source":{"0":"zero","1":"one"}}]}}}
        }]},
        "aggregations":{"product.name":{"value":7}}
    }"#,
        )],
    );
    let response = client.search("", &json!({})).await.unwrap();
    let hits = response.hits().unwrap();
    assert_eq!(hits[0].score, Some(f64::INFINITY));
    assert_eq!(hits[0].sort[0].as_u64(), Some(u64::MAX));
    assert_eq!(hits[0].fields["0"], json!([10]));
    assert_eq!(hits[0].document.source, json!({ "0": "zero", "1": "one" }));
    assert_eq!(
        hits[0].inner_hits.pointer("/top/hits/hits/0/_source/1"),
        Some(&json!("one"))
    );
    assert_eq!(response.aggregation("product.name.value"), Some(&json!(7)));
    assert_eq!(server.join().unwrap()[0].line, "POST /_search HTTP/1.1");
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
async fn test_failed_pit_close_preserves_the_search_error() {
    // SearchCorrectnessTest::test_failed_pit_close_preserves_the_search_error
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"opened"}"#),
            (200, r#"{"pit_id":"latest","timed_out":true}"#),
            (
                404,
                r#"{"error":{"type":"search_context_missing_exception"}}"#,
            ),
        ],
    );
    let result = client
        .scan("products", &json!({}), "1m", |_| {
            panic!("partial page has no hits")
        })
        .await;
    let Err(Error::Engine(error)) = result else {
        panic!("expected failed search");
    };
    assert_eq!(error.payload["timed_out"], true);
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].line,
        "POST /products/_pit?keep_alive=1m HTTP/1.1"
    );
    assert!(requests[0].body.is_empty());
    assert_eq!(requests[2].line, "DELETE /_pit HTTP/1.1");
    assert_eq!(requests[2].json(), json!({ "id": "latest" }));
}

#[tokio::test]
async fn test_failed_pit_open_stops_before_searching() {
    // SearchCorrectnessTest::test_failed_pit_open_stops_before_searching
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            404,
            r#"{"error":{"type":"index_not_found_exception","reason":"index missing"}}"#,
        )],
    );
    let error = client
        .scan("products", &json!({}), "1m", |_| panic!("PIT did not open"))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.kind(), Some("index_not_found_exception"));
    assert_eq!(
        server.join().unwrap()[0].line,
        "POST /products/_pit?keep_alive=1m HTTP/1.1"
    );
}

#[tokio::test]
async fn test_a_short_pit_page_finishes_the_scan() {
    // SearchCorrectnessTest::test_a_short_pit_page_finishes_the_scan
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"opened"}"#),
            (
                200,
                r#"{"pit_id":"full","hits":{"total":{"value":2},"hits":[{"_id":"one","sort":[1]},{"_id":"two","sort":[2]}]}}"#,
            ),
            (
                200,
                r#"{"pit_id":"short","hits":{"total":{"value":10},"hits":[{"_id":"three","sort":[3]}]}}"#,
            ),
            (200, r#"{"succeeded":true}"#),
        ],
    );
    let mut ids = Vec::new();
    client
        .scan("products", &json!({ "size": 2 }), "1m", |hit| {
            ids.push(hit.document.id.unwrap());
            ControlFlow::Continue(())
        })
        .await
        .unwrap();
    assert_eq!(ids, ["one", "two", "three"]);
    let requests = server.join().unwrap();
    assert_eq!(requests[2].json()["search_after"], json!([2]));
    assert_eq!(requests[2].json()["pit"]["id"], "full");
    assert_eq!(requests[3].json()["id"], "short");
}

#[tokio::test]
async fn test_unsuccessful_opensearch_pit_close_is_reported() {
    // HttpAddressedTest::test_unsuccessful_opensearch_pit_close_is_reported
    let (client, server) = fixture(
        Engine::OpenSearch,
        &[
            (200, r#"{"pit_id":"snapshot"}"#),
            (
                200,
                r#"{"pits":[{"pit_id":"snapshot","successful":false}]}"#,
            ),
        ],
    );
    let error = client
        .open_point_in_time("movies", "1m")
        .await
        .unwrap()
        .close()
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Engine(_)));
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].line,
        "POST /movies/_search/point_in_time?keep_alive=1m&allow_partial_pit_creation=false HTTP/1.1"
    );
    assert_eq!(requests[1].line, "DELETE /_search/point_in_time HTTP/1.1");
    assert_eq!(requests[1].json(), json!({ "pit_id": ["snapshot"] }));
}

#[tokio::test]
async fn test_dot_only_ids_use_document_body_operations() {
    // AliveCollectionCorrectnessTest::test_dot_only_ids_use_document_body_operations
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"docs":[]}"#),
            (
                200,
                r#"{"items":[{"delete":{"status":200,"result":"deleted"}}]}"#,
            ),
        ],
    );
    let collection = client.collection("movies");
    assert!(!collection.has("..").await.unwrap());
    assert!(collection.remove(".").await.unwrap());
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /movies/_mget HTTP/1.1");
    assert_eq!(requests[0].json(), json!({ "docs": [{ "_id": ".." }] }));
    assert_eq!(
        requests[1].line,
        "POST /movies/_bulk?refresh=false HTTP/1.1"
    );
    assert_eq!(requests[1].ndjson(), [json!({ "delete": { "_id": "." } })]);
}

#[tokio::test]
async fn test_multiget_preserves_literal_commas_in_field_names() {
    // AliveCollectionCorrectnessTest::test_multiget_preserves_literal_commas_in_field_names
    // HttpAddressedTest::test_multi_get_keeps_sources_when_found_is_filtered_out
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"docs":[{"_source":{"last, first":"Alien"}},{"found":false}]}"#,
        )],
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
    let error = collection
        .remove_many(&["missing", "rejected"])
        .await
        .unwrap_err();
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
    let docs =
        ["bad-mapping", "conflict", "overloaded"].map(|id| Document::new(json!({})).with_id(id));
    let error = client.collection("movies").merge(&docs).await.unwrap_err();
    assert_eq!(error.status(), Some(400));
    let Error::Bulk(response) = error else {
        panic!("expected item-level errors");
    };
    let failures = response
        .failures()
        .map(|item| (item.id.as_deref().unwrap(), item.status))
        .collect::<Vec<_>>();
    assert_eq!(
        failures,
        [("bad-mapping", 400), ("conflict", 409), ("overloaded", 429)]
    );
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
    assert!(
        requests
            .iter()
            .all(|request| request.body.len() < 5 * 1024 * 1024)
    );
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
    assert_eq!(
        requests[1].line,
        "POST /movies/_delete_by_query?refresh=true HTTP/1.1"
    );
    assert_eq!(requests[1].json(), json!({ "query": { "match_all": {} } }));
}

#[tokio::test]
async fn test_index_head_distinguishes_a_cluster_error_from_a_missing_index() {
    // HttpAddressedTest::test_audit_index_head_distinguishes_a_cluster_error_from_a_missing_index
    let (client, server) = fixture(Engine::Elasticsearch, &[(404, ""), (503, "")]);
    assert!(!client.index_exists("missing").await.unwrap());
    let error = client.index_exists("movies").await.unwrap_err();
    assert_eq!(error.status(), Some(503));
    server.join().unwrap();
}

#[tokio::test]
async fn test_index_creation_reports_active_shard_timeout() {
    // HttpAddressedTest::test_index_creation_reports_active_shard_timeout
    // IndexAddressedTest::test_audit_index_create_rejects_missing_acknowledgement
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"acknowledged":true,"shards_acknowledged":false}"#),
            (200, r#"{"acknowledged":false}"#),
        ],
    );
    for index in ["first", "second"] {
        assert!(matches!(
            client.create_index(index, &json!({}), &json!({})).await,
            Err(Error::Engine(_))
        ));
    }
    server.join().unwrap();
}

#[tokio::test]
async fn test_bulk_alias_action_exposes_the_action_error() {
    // HttpAddressedTest::test_bulk_alias_action_exposes_the_action_error
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{
        "acknowledged":true,"errors":true,"action_results":[
            {"status":404,"error":{"type":"aliases_not_found_exception","reason":"missing"}}
        ]
    }"#,
        )],
    );
    let error = client
        .update_aliases(&[AliasAction::Remove {
            index: "movies".into(),
            alias: "missing".into(),
            must_exist: Some(true),
        }])
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.kind(), Some("aliases_not_found_exception"));
    assert_eq!(
        server.join().unwrap()[0].json(),
        json!({
            "actions": [{ "remove": { "index": "movies", "alias": "missing", "must_exist": true }}]
        })
    );
}

#[tokio::test]
async fn test_audit_date_math_slash_stays_inside_the_index_path_segment() {
    // HttpAddressedTest::test_audit_date_math_slash_stays_inside_the_index_path_segment
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "[]")]);
    client.list_indices("<movies-{now/d}>").await.unwrap();
    let requests = server.join().unwrap();
    assert!(
        requests[0]
            .line
            .starts_with("GET /_cat/indices/%3Cmovies-%7Bnow%2Fd%7D%3E?")
    );
}

#[tokio::test]
async fn test_json_search_rejects_a_truncated_success_response() {
    // HttpAddressedTest::test_json_search_rejects_a_truncated_success_response
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, r#"{"hits":"#)]);
    let error = client.search("movies", &json!({})).await.unwrap_err();
    assert_eq!(error.status(), Some(200));
    assert_eq!(error.kind(), Some("invalid_json_response"));
    server.join().unwrap();
}

#[tokio::test]
async fn test_sync_reindex_reports_a_timed_out_copy() {
    // HttpAddressedTest::test_sync_reindex_reports_a_timed_out_copy
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"timed_out":true,"created":10,"failures":[]}"#)],
    );
    let result = client
        .reindex(
            &json!({ "source": { "index": "source" }, "dest": { "index": "destination" } }),
            true,
        )
        .await;
    let Err(Error::Engine(error)) = result else {
        panic!("expected a timed-out reindex");
    };
    assert_eq!(error.payload["timed_out"], true);
    assert_eq!(
        server.join().unwrap()[0].line,
        "POST /_reindex?wait_for_completion=true HTTP/1.1"
    );
}

#[tokio::test]
async fn test_search_reads_an_encoded_gzip_response() {
    // HttpAddressedTest::test_search_reads_an_encoded_gzip_response
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(br#"{"hits":{"total":1,"hits":[{"_id":"one"}]}}"#)
        .unwrap();
    let (client, server) = fixture_with_headers(
        Engine::Elasticsearch,
        vec![(200, "Content-Encoding: gzip\r\n", gzip.finish().unwrap())],
    );
    let result = client.search("movies", &json!({})).await.unwrap();
    assert_eq!(result.total().unwrap().value, 1);
    assert_eq!(
        result.hits().unwrap()[0].document.id.as_deref(),
        Some("one")
    );
    assert!(
        server.join().unwrap()[0]
            .headers
            .iter()
            .any(|header| header == "accept-encoding: gzip\r\n")
    );
}

#[tokio::test]
async fn test_response_reports_invalid_gzip() {
    // HttpAddressedTest::test_response_reports_invalid_gzip
    let (client, server) = fixture_with_headers(
        Engine::Elasticsearch,
        vec![(200, "Content-Encoding: gzip\r\n", b"invalid gzip".to_vec())],
    );
    let error = client.search("movies", &json!({})).await.unwrap_err();
    assert_eq!(error.status(), Some(200));
    assert_eq!(error.kind(), Some("invalid_gzip_response"));
    server.join().unwrap();
}

#[tokio::test]
async fn test_a_rollover_with_unmet_conditions_returns_its_status() {
    // HttpAddressedTest::test_a_rollover_with_unmet_conditions_returns_its_status
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"acknowledged":false,"rolled_over":false,"old_index":"rollover-000001","new_index":"rollover-000002"}"#,
        )],
    );
    let result = client
        .rollover("rollover", &json!({ "conditions": { "max_docs": 1000 } }))
        .await
        .unwrap();
    assert_eq!(result["rolled_over"], false);
    assert_eq!(result["new_index"], "rollover-000002");
    assert_eq!(
        server.join().unwrap()[0].line,
        "POST /rollover/_rollover HTTP/1.1"
    );
}

#[tokio::test]
async fn test_update_by_query_reports_conflicts_without_item_errors() {
    // HttpAddressedTest::test_update_by_query_reports_conflicts_without_item_errors
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"timed_out":false,"version_conflicts":1,"failures":[]}"#,
        )],
    );
    let result = client
        .update_by_query(
            "movies",
            &json!({ "query": { "match_all": {} } }),
            Refresh::None,
        )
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
async fn test_opensearch_collapsed_scan_seeks_by_group() {
    // SearchCorrectnessTest::test_opensearch_collapsed_scan_seeks_by_group
    let (client, server) = fixture(
        Engine::OpenSearch,
        &[
            (200, r#"{"pit_id":"snapshot"}"#),
            (
                200,
                r#"{"hits":{"hits":[{"_id":"A","fields":{"group":["A"]},"sort":["A"]}]}}"#,
            ),
            (
                200,
                r#"{"hits":{"hits":[{"_id":"B","fields":{"group":["B"]},"sort":["B"]}]}}"#,
            ),
            (200, r#"{"hits":{"hits":[]}}"#),
            (200, r#"{"pits":[{"pit_id":"snapshot","successful":true}]}"#),
        ],
    );
    let mut ids = Vec::new();
    client
        .scan(
            "products",
            &json!({ "size": 1, "collapse": { "field": "group" }, "sort": [{ "group": "asc" }] }),
            "1m",
            |hit| {
                ids.push(hit.document.id.unwrap());
                ControlFlow::Continue(())
            },
        )
        .await
        .unwrap();
    assert_eq!(ids, ["A", "B"]);
    let requests = server.join().unwrap();
    for (request, group) in requests[2..4].iter().zip(["A", "B"]) {
        let body = request.json();
        assert!(body.get("search_after").is_none());
        assert_eq!(
            body["post_filter"].pointer("/bool/filter/0/bool/should/0/range/group"),
            Some(&json!({ "gt": group }))
        );
    }
    assert_eq!(requests[4].json(), json!({ "pit_id": ["snapshot"] }));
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
async fn test_search_template_save_reports_missing_acknowledgement() {
    // HttpAddressedTest::test_search_template_save_reports_missing_acknowledgement
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, r#"{"acknowledged":false}"#)]);
    let script = json!({ "script": { "lang": "mustache", "source": "{}" } });
    assert!(matches!(
        client.put_search_script("movies", &script).await,
        Err(Error::Engine(_))
    ));
    assert_eq!(server.join().unwrap()[0].json(), script);
}

#[tokio::test]
async fn test_template_api_sends_empty_parameters_as_an_object() {
    // HttpAddressedTest::test_template_api_sends_empty_parameters_as_an_object
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "{}")]);
    let body = json!({ "id": "popular", "params": {} });
    client.search_template("movies", &body).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /movies/_search/template HTTP/1.1");
    assert_eq!(requests[0].json(), body);
}

#[tokio::test]
async fn test_pipeline_id_with_a_slash_stays_in_one_path_segment() {
    // HttpAddressedTest::test_pipeline_id_with_a_slash_stays_in_one_path_segment
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"acknowledged":true}"#), (200, r#"{"docs":[]}"#)],
    );
    client
        .put_ingest_pipeline("reports/normalize", &json!({ "processors": [] }))
        .await
        .unwrap();
    client
        .simulate_ingest_pipeline("reports/normalize", &json!({ "docs": [] }))
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].line,
        "PUT /_ingest/pipeline/reports%2Fnormalize HTTP/1.1"
    );
    assert_eq!(
        requests[1].line,
        "POST /_ingest/pipeline/reports%2Fnormalize/_simulate HTTP/1.1"
    );
}

#[tokio::test]
async fn test_an_unfollowed_redirect_is_a_failed_request() {
    // HttpAddressedTest::test_an_unfollowed_redirect_is_a_failed_request
    let (client, server) = fixture_with_headers(
        Engine::Elasticsearch,
        vec![(307, "Location: /other\r\n", Vec::new())],
    );
    let error = client.search("movies", &json!({})).await.unwrap_err();
    assert_eq!(error.status(), Some(307));
    assert_eq!(
        server.join().unwrap()[0].line,
        "POST /movies/_search HTTP/1.1"
    );
}
