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
    let (endpoint, server) = serve(responses);
    (Client::new(&endpoint, engine).unwrap(), server)
}

fn serve(responses: Vec<(u16, &'static str, Vec<u8>)>) -> (String, JoinHandle<Vec<Request>>) {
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
                500 => "Internal Server Error",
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
    (endpoint, server)
}

#[tokio::test]
async fn node_rotation_shares_health_across_clones_and_keeps_http_errors_live() {
    let (first, a) = serve(vec![(503, "", b"{}".to_vec()), (200, "", br#"{"node":"a"}"#.to_vec())]);
    let (second, b) = serve(vec![(200, "", br#"{"node":"b"}"#.to_vec())]);
    let offline = tokio::net::TcpSocket::new_v4().unwrap();
    offline.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let settings = format!("{}, {}/Elastic, {}", offline.local_addr().unwrap(), first.replace("http:", "HTTP:"), second);
    let client = Client::from_hosts(settings.split(','), Engine::Elasticsearch).unwrap();
    assert!(matches!(client.info().await, Err(Error::Transport(cause)) if cause.is_connect()));
    assert!(!client.clone().is_connected().await);
    assert_eq!(client.info().await.unwrap()["node"], "b");
    assert_eq!(client.clone().info().await.unwrap()["node"], "a");
    assert!(a.join().unwrap().iter().all(|request| request.line == "GET /Elastic/ HTTP/1.1"));
    assert_eq!(b.join().unwrap()[0].line, "GET / HTTP/1.1");
}

#[tokio::test]
async fn separate_clients_keep_their_own_failed_nodes_and_transport_causes() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let http = reqwest::Client::new();
    let a = Client::with_http_client(&address, Engine::Elasticsearch, http.clone()).unwrap();
    let b = Client::with_http_client(&address, Engine::Elasticsearch, http).unwrap();
    for client in [a, b] {
        assert!(matches!(client.info().await, Err(Error::Transport(cause)) if cause.is_connect()));
        assert!(matches!(client.info().await, Err(Error::NoLiveNodes)));
    }
}

#[tokio::test]
async fn interrupted_response_body_keeps_the_node_available() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(&listener.local_addr().unwrap().to_string(), Engine::Elasticsearch).unwrap();
    let server = thread::spawn(move || {
        for body in ["{", "{}"] {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{body}").unwrap();
        }
    });
    assert!(matches!(client.info().await, Err(Error::Transport(cause)) if !cause.is_connect()));
    assert!(client.is_connected().await);
    server.join().unwrap();
}

#[tokio::test]
async fn named_index_validates_every_alias_target_before_deletion() {
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, ""), (200, r#"{"a":{"aliases":{"catalog":{}}},"b":{"aliases":{"catalog":{}}}}"#),
        (200, r#"{"acknowledged":true}"#), (200, r#"{"acknowledged":true}"#),
        (200, r#"{"a":{"aliases":{"catalog":{}}},"z":{"aliases":{"unrelated":{}}}}"#),
    ]);
    let index = sigmie::SigmieIndex::new(client, "catalog", sigmie::search::Properties::default()).unwrap();
    assert!(index.exists().await.unwrap());
    index.delete().await.unwrap();
    assert!(matches!(index.delete().await, Err(Error::InvalidResponse(_))));
    let requests = server.join().unwrap();
    assert_eq!(requests.iter().map(|r| r.line.as_str()).collect::<Vec<_>>(), [
        "HEAD /catalog HTTP/1.1", "GET /catalog HTTP/1.1",
        "DELETE /a HTTP/1.1", "DELETE /b HTTP/1.1", "GET /catalog HTTP/1.1",
    ]);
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

fn packed_update() -> Value {
    json!({
        "source": "source",
        "dest": "dest",
        "old_alias": "movies",
        "new_alias": "movies",
        "requested_replicas": 0,
        "task": "node:1",
        "owns_update_lock": true
    })
}

#[tokio::test]
async fn lifecycle_retirement_retry_preserves_recreated_index() {
    // IndexAddressedTest::test_retry_after_lost_delete_response_preserves_recreated_source
    // IndexUpdateTest::test_lifecycle_wait_can_be_retried_after_the_task_result_expires
    // IndexUpdateTest::test_lifecycle_finish_resumes_cleanup_after_promotion
    let retired = ".sigmie-retired-1d5e6a1edddf2cb59b7bbc0218e03c305de6c11485a2aa0d3bafc7466b4b8e3c";
    let marked = json!({"source":{"aliases":{retired:{"is_hidden":true}}}}).to_string();
    let live = r#"{"dest":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, live),
            (200, &marked),
            (429, r#"{"error":{"type":"process_cluster_event_timeout_exception"}}"#),
            (200, live),
            (200, r#"{"source":{"aliases":{"replacement":{}}}}"#),
            (200, live),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    assert_eq!(task.finish().await.err().unwrap().status(), Some(429));
    let live = task.wait_and_finish(0).await.unwrap();
    assert_eq!(live.metadata().name, "dest");
    let requests = server.join().unwrap();
    assert_eq!(
        requests.iter().map(|request| request.line.as_str()).collect::<Vec<_>>(),
        [
            "GET /_alias/movies HTTP/1.1",
            "GET /source HTTP/1.1",
            "DELETE /source HTTP/1.1",
            "GET /_alias/movies HTTP/1.1",
            "GET /source HTTP/1.1",
            "GET /movies HTTP/1.1",
        ],
    );
}

#[tokio::test]
async fn lifecycle_terminal_task_failure_reports_unblock_failure() {
    // IndexUpdateTest::test_lifecycle_update_preserves_the_reindex_error_when_unblocking_also_fails
    let owner = ".sigmie-update-source-1d5e6a1edddf2cb59b7bbc0218e03c305de6c11485a2aa0d3bafc7466b4b8e3c";
    let source = json!({"source":{"aliases":{owner:{"is_hidden":true}}}}).to_string();
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"completed":true,"response":{"failures":[{"status":400,"cause":{"type":"mapper_parsing_exception"}}],"timed_out":false}}"#),
            (200, &source),
            (403, r#"{"error":{"type":"security_exception"}}"#),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    let error = task.is_completed().await.unwrap_err();
    match error {
        Error::LifecycleRecovery { cause, recovery } => {
            assert_eq!(cause.kind(), Some("mapper_parsing_exception"));
            assert_eq!(recovery.kind(), Some("security_exception"));
        }
        error => panic!("expected both failures, got {error:?}"),
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[2].line, format!("PUT /{owner}/_settings HTTP/1.1"));
    assert_eq!(requests[2].json(), json!({"index":{"blocks.write":false}}));
}

#[tokio::test]
async fn lifecycle_missing_or_malformed_task_leaves_source_blocked() {
    // IndexUpdateTest::test_lifecycle_missing_task_status_keeps_source_blocked_for_retry
    // IndexAddressedTest::test_task_status_requires_a_boolean_completion_flag
    // IndexAddressedTest::test_wait_and_finish_propagates_a_task_permission_error
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (404, r#"{"error":{"type":"resource_not_found_exception"}}"#),
            (200, r#"{"completed":"false"}"#),
            (404, r#"{"error":"alias [movies] missing"}"#),
            (403, r#"{"error":{"type":"security_exception"}}"#),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client.clone(), &packed_update()).unwrap();
    assert!(matches!(sigmie::engine::IndexUpdateTask::unpack(client, &json!({})), Err(Error::InvalidInput(_))));
    assert_eq!(task.is_completed().await.unwrap_err().status(), Some(404));
    assert!(matches!(task.is_completed().await, Err(Error::InvalidResponse(_))));
    assert_eq!(task.wait_and_finish(3).await.err().unwrap().status(), Some(403));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "GET /_tasks/node%3A1 HTTP/1.1");
    assert_eq!(requests[3].line, "GET /_tasks/node%3A1?wait_for_completion=true&timeout=1s HTTP/1.1");
}

#[tokio::test]
async fn lifecycle_create_if_absent_resolves_alias_creation_races() {
    // IndexAddressedTest::test_create_if_not_exists_returns_an_alias_created_between_checks
    let definition = sigmie::engine::IndexDefinition::new(&json!({}), &json!({})).unwrap();
    for create_status in [200, 404] {
        let missing = r#"{"error":{"type":"index_not_found_exception"}}"#;
        let existing = r#"{"created-elsewhere":{"aliases":{"movies":{}},"settings":{},"mappings":{}}}"#;
        let mut responses = vec![(404, missing), (create_status, "")];
        if create_status == 404 {
            responses.push((400, r#"{"error":{"type":"illegal_state_exception"}}"#));
        }
        responses.push((200, existing));
        let (client, server) = fixture(Engine::Elasticsearch, &responses);
        let index = client.create_managed_index_if_absent("movies", &definition).await.unwrap();
        assert_eq!(index.metadata().name, "created-elsewhere");
        assert_eq!(server.join().unwrap().len(), responses.len());
    }
}

#[tokio::test]
async fn lifecycle_serverless_rebuild_uses_nested_refresh_without_shard_counts() {
    // IndexAddressedTest::test_audit_serverless_rebuild_does_not_restore_replicas
    // IndexAddressedTest::test_audit_rebuild_uses_nested_refresh_configuration
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (404, "{}"),
        (404, ""),
        (200, "{}"),
        (200, r#"{"acknowledged":true}"#),
    ]);
    let definition = sigmie::engine::IndexDefinition::new(
        &json!({"index":{"number_of_replicas":"2","number_of_shards":1,"refresh_interval":"4s"}}),
        &json!({}),
    ).unwrap();
    let rebuild = client.with_serverless().start_rebuild("movies", &definition).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[3].line, format!("PUT /{} HTTP/1.1", rebuild.name()));
    let body = requests[3].json();
    assert_eq!(body["settings"], json!({"refresh_interval":"-1"}));
    assert_eq!(body["mappings"]["_meta"]["rebuild_refresh"], "4s");
    assert!(body["mappings"]["_meta"]["rebuild_replicas"].is_null());
}

#[tokio::test]
async fn lifecycle_wait_retries_real_engine_timeout_statuses_and_promotes_on_last_poll() {
    // IndexUpdateTest::test_wait_and_finish_allows_time_between_pending_polls
    // IndexUpdateTest::test_lifecycle_wait_promotes_on_the_last_poll_without_rereading_the_task
    // IndexUpdateTest::test_lifecycle_update_swaps_the_alias_atomically
    const DEST_HASH: &str = "1d5e6a1edddf2cb59b7bbc0218e03c305de6c11485a2aa0d3bafc7466b4b8e3c";
    let owner = format!(".sigmie-update-source-{DEST_HASH}");
    let retired = format!(".sigmie-retired-{DEST_HASH}");
    // IndexUpdateTest::test_lifecycle_filtered_alias_keeps_an_unsigned_long_term
    let old = r#"{"source":{"aliases":{"movies":{"filter":{"term":{"serial":18446744073709551615}}}}}}"#;
    let locked = json!({"source":{"aliases":{"movies":{},owner.clone():{"is_hidden":true}}}}).to_string();
    let retired = json!({"source":{"aliases":{retired:{"is_hidden":true}}}}).to_string();
    let live = r#"{"dest":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let ack = r#"{"acknowledged":true}"#;
    for (engine, timeout) in [(Engine::Elasticsearch, 429), (Engine::OpenSearch, 500)] {
        let (client, server) = fixture(engine, &[
            (200, old),
            (timeout, r#"{"error":{"type":"timeout_exception"}}"#),
            (200, r#"{"completed":true,"response":{"failures":[],"timed_out":false,"updated":0}}"#),
            (200, old),
            (200, ack),
            (200, old),
            (200, &locked),
            (200, ack),
            (200, &retired),
            (200, ack),
            (200, live),
        ]);
        let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
        assert_eq!(task.wait_and_finish(2).await.unwrap().metadata().name, "dest");
        let requests = server.join().unwrap();
        let task_requests = requests.iter().filter(|request| request.line.starts_with("GET /_tasks")).collect::<Vec<_>>();
        assert_eq!(task_requests.len(), 2);
        assert!(task_requests.iter().all(|request| request.line.contains("wait_for_completion=true&timeout=1s")));
        let actions = requests.iter().filter(|request| request.line == "POST /_aliases HTTP/1.1")
            .map(Request::json).collect::<Vec<_>>();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["actions"][0]["remove"], json!({"index":"source","alias":"movies","must_exist":true}));
        assert_eq!(actions[0]["actions"][1]["remove"]["alias"], owner);
        assert_eq!(actions[0]["actions"][3]["add"], json!({
            "index":"dest","alias":"movies","is_write_index":true,
            "filter":{"term":{"serial":u64::MAX}},
        }));
    }
}

#[tokio::test]
async fn lifecycle_settings_must_be_acknowledged_before_cutover() {
    // IndexAddressedTest::test_update_does_not_promote_an_index_when_settings_are_unacknowledged
    let old = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, old),
        (200, r#"{"completed":true,"response":{"failures":[],"timed_out":false}}"#),
        (200, old),
        (200, "{}"),
    ]);
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    assert!(matches!(task.finish().await, Err(Error::Engine(_))));
    assert_eq!(server.join().unwrap()[3].line, "PUT /dest/_settings HTTP/1.1");
}

#[test]
fn lifecycle_index_definition_matches_normalized_settings_and_mapping() {
    // IndexAddressedTest::test_human_readable_creation_date_is_not_replayed_as_an_index_setting
    // IndexAddressedTest::test_audit_index_config_keeps_a_fractional_merge_setting
    // IndexAddressedTest::test_audit_settings_config_keeps_list_values
    // IndexAddressedTest::test_settings_restore_mixed_prefixed_and_unprefixed_keys
    // IndexAddressedTest::test_audit_mapping_round_trip_keeps_dynamic_rules
    use sigmie::engine::IndexDefinition;

    let mappings = json!({
        "dynamic_templates": [{"strings":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}],
        "properties": {"0":{"type":"long"}},
    });
    let definition = IndexDefinition::new(
        &json!({
            "index.number_of_replicas":4,
            "number_of_replicas":0,
            "index.creation_date_string":"2026-01-01",
            "index.version.created":"9010399",
            "index.merge.policy.deletes_pct_allowed":21.5,
            "index.routing.allocation.include._tier_preference":["data_hot","data_content"],
        }),
        &mappings,
    ).unwrap();
    assert_eq!(definition.settings()["number_of_replicas"], 0);
    assert!(!definition.settings().contains_key("creation_date_string"));
    assert!(!definition.settings().contains_key("version.created"));
    let actual = json!({
        "settings":{
            "index.number_of_replicas":"0",
            "index.merge.policy.deletes_pct_allowed":"21.5",
            "index.routing.allocation.include._tier_preference":["data_hot","data_content"],
            "index.uuid":"engine-owned",
        },
        "mappings":mappings,
    });
    assert!(definition.matches(&actual));
    let mut changed = actual;
    changed["mappings"]["dynamic_templates"][0]["strings"]["mapping"]["type"] = json!("text");
    assert!(!definition.matches(&changed));
    assert!(IndexDefinition::new(&json!({"index.number_of_shards":2.5}), &mappings).is_err());
    assert!(IndexDefinition::new(&json!({"index.analysis":"invalid"}), &mappings).is_err());
}

#[tokio::test]
async fn lifecycle_resolves_one_index_by_its_physical_response_key() {
    // IndexActionsTest::get_index_uses_response_key_as_name_when_provided_name_is_absent
    // IndexAddressedTest::get_index_uses_the_physical_name_for_a_date_math_index
    // IndexAddressedTest::a_numeric_index_name_stays_a_string
    // IndexAddressedTest::test_audit_index_from_raw_keeps_the_inspectable_payload
    let response = r#"{"123":{"aliases":{"movies.current":{}},"settings":{"index":{"number_of_replicas":"0"}},"mappings":{"properties":{"0":{"type":"long"}}}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, response), (200, response)]);
    let index = client.resolve_index("<movies-{now/d}>").await.unwrap().unwrap();
    assert_eq!(index.name, "123");
    assert_eq!(index.raw["mappings"]["properties"]["0"]["type"], "long");
    let managed = client.managed_index("movies.current").await.unwrap().unwrap();
    assert_eq!(managed.alias(), "movies.current");
    assert_eq!(managed.metadata().raw, index.raw);
    let requests = server.join().unwrap();
    assert!(requests[0].line.contains("now%2Fd"));
    assert_eq!(requests[1].line, "GET /movies.current HTTP/1.1");
}

#[tokio::test]
async fn lifecycle_alias_creation_requires_acknowledgement() {
    // IndexAddressedTest::test_audit_alias_creation_rejects_missing_acknowledgement
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "{}")]);
    assert!(matches!(client.create_alias("source", "movies").await, Err(Error::Engine(_))));
    assert_eq!(server.join().unwrap()[0].line, "PUT /source/_alias/movies HTTP/1.1");
}

#[tokio::test]
async fn lifecycle_bulk_creation_keeps_required_replicas() {
    // IndexAddressedTest::test_bulk_index_creation_respects_required_active_shard_copies
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (404, "{}"),
        (404, ""),
        (200, "{}"),
        (200, r#"{"acknowledged":true}"#),
    ]);
    let definition = sigmie::engine::IndexDefinition::new(
        &json!({"index":{"number_of_replicas":2,"write":{"wait_for_active_shards":"2"}}}),
        &json!({}),
    ).unwrap();
    client.start_rebuild("movies", &definition).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[3].json()["settings"]["number_of_replicas"], 2);
}

#[tokio::test]
async fn lifecycle_async_copy_requires_a_task_id() {
    // IndexAddressedTest::test_starting_an_update_requires_a_reindex_task_id
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "{}")]);
    let body = json!({"source":{"index":"source"},"dest":{"index":"dest"}});
    assert!(matches!(client.reindex(&body, false).await, Err(Error::InvalidResponse(_))));
    assert_eq!(server.join().unwrap()[0].line, "POST /_reindex?wait_for_completion=false HTTP/1.1");
}

#[tokio::test]
async fn dispatched_errors_keep_the_uri_original_response_and_exact_request_numbers() {
    // HttpAddressedTest::test_async_http_exception_identifies_the_dispatched_uri
    // HttpAddressedTest::test_streamed_error_preserves_its_original_response_body
    // HttpAddressedTest::test_exception_diagnostics_keep_unsigned_request_numbers
    // HttpAddressedTest::an_exception_keeps_the_request_body
    // HttpAddressedTest::an_ndjson_exception_keeps_the_operations
    const REJECTED: &str = r#"{ "error": { "type": "illegal_argument_exception", "reason": "malformed" } }"#;
    let (endpoint, server) = serve(vec![
        (403, "", REJECTED.as_bytes().to_vec()),
        (400, "", REJECTED.as_bytes().to_vec()),
        (400, "", REJECTED.as_bytes().to_vec()),
    ]);
    let client = Client::new(&format!("{endpoint}/proxy"), Engine::Elasticsearch).unwrap();
    let body = json!({"query":{"term":{"serial":u64::MAX}}});
    let error = client.search("movies", &body).await.unwrap_err();
    let Error::Engine(error) = error else { panic!("expected an engine error") };
    assert_eq!(error.response_body.as_deref(), Some(REJECTED));
    assert_eq!(error.status, 403);
    let request = error.request.unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.uri, format!("{endpoint}/proxy/movies/_search"));
    assert_eq!(request.body, Some(body.clone()));

    let error = client.multi_search(&[MultiSearchRequest::new("movies", body.clone())]).await.unwrap_err();
    let Error::Engine(error) = error else { panic!("expected an engine error") };
    assert_eq!(error.request.unwrap().body, Some(json!([{"index":"movies"},body])));

    let operation = sigmie::engine::BulkOperation::Delete { id: "1".into() };
    let error = client.bulk("movies", &[operation], Refresh::None, false).await.unwrap_err();
    let Error::Engine(error) = error else { panic!("expected an engine error") };
    assert_eq!(error.request.unwrap().body, Some(json!([{"delete":{"_id":"1"}}])));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /proxy/movies/_search HTTP/1.1");
    assert_eq!(requests[1].ndjson().len(), 2);
    assert_eq!(requests[2].ndjson().len(), 1);
}

#[tokio::test]
async fn cluster_resources_and_named_index_rows_keep_their_payloads() {
    // HttpAddressedTest::test_cluster_state_encodes_literal_percent_in_index_names
    // HttpAddressedTest::test_cluster_api_accepts_a_contract_response
    // HttpAddressedTest::test_audit_count_and_stats_without_targets_use_cluster_endpoints
    // IndexAddressedTest::test_audit_list_indices_reads_dataset_size_from_the_cat_api
    // IndexAddressedTest::a_listed_index_without_a_dataset_column_uses_the_primary_store
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"cluster_name":"test"}"#),
        (200, r#"{"status":"green"}"#),
        (200, r#"{"count":3,"_shards":{"total":1}}"#),
        (200, r#"{"_all":{"total":{"docs":{"count":3}}}}"#),
        (200, r#"[{"index":"0","health":"green","status":"open","uuid":"abc","pri":"1","rep":"0","docs.count":"2","docs.deleted":"0","store.size":"20kb","pri.store.size":"10kb","dataset.size":"12kb"},{"index":"01","pri.store.size":"5kb"}]"#),
        (200, r#"[{"index":"0","alias":"zero"},{"index":"01","alias":"1"}]"#),
    ]);
    assert_eq!(client.cluster_state("metadata", "logs%20archive", true).await.unwrap()["cluster_name"], "test");
    assert_eq!(client.cluster_health("").await.unwrap()["status"], "green");
    assert_eq!(client.count("", None).await.unwrap(), 3);
    assert_eq!(client.stats("").await.unwrap()["_all"]["total"]["docs"]["count"], 3);
    let index = client.listed_indices("logs*").await.unwrap();
    assert_eq!(index[0].name, "0");
    assert_eq!(index[0].primary_shards, 1);
    assert_eq!(index[0].documents_count, 2);
    assert_eq!(index[0].dataset_size, "12kb");
    assert_eq!(index[0].primary_store_size, "10kb");
    assert_eq!(index[0].aliases, ["zero"]);
    assert_eq!(index[1].name, "01");
    assert_eq!(index[1].dataset_size, "5kb");
    assert_eq!(index[1].aliases, ["1"]);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "GET /_cluster/state/metadata/logs%2520archive?local=true HTTP/1.1");
    assert_eq!(requests[1].line, "GET /_cluster/health HTTP/1.1");
    assert!(requests[2].line.starts_with("GET /_count?"));
    assert_eq!(requests[3].line, "GET /_stats HTTP/1.1");
    assert!(requests[4].line.starts_with("GET /_cat/indices/logs*?"));
    assert!(requests[4].line.contains("dataset.size"));
    assert!(requests[5].line.starts_with("GET /_cat/aliases?"));
}

#[tokio::test]
async fn legacy_templates_preserve_patterns_metadata_and_acknowledgements() {
    // IndexAddressedTest::test_audit_index_template_keeps_the_payload_it_was_read_from
    // IndexAddressedTest::test_audit_index_template_save_accepts_filtered_pattern_lists
    // IndexAddressedTest::test_audit_index_template_save_rejects_missing_acknowledgement
    // IndexAddressedTest::an_index_template_reads_its_patterns_from_raw
    let raw = json!({
        "order":3,"index_patterns":["movies-*"],
        "settings":{"index":{"number_of_replicas":"0"}},"aliases":{"movies":{}}
    });
    let wire = json!({"movies":raw}).to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"acknowledged":true}"#),
        (200, &wire),
        (200, r#"{"acknowledged":false}"#),
        (200, r#"{"acknowledged":true}"#),
        (200, r#"{"acknowledged":false}"#),
    ]);
    let definition = sigmie::engine::IndexDefinition::new(
        &json!({"number_of_replicas":0}), &json!({"properties":{"title":{"type":"text"}}}),
    ).unwrap();
    let patterns = ["", "movies-*"].into_iter().filter(|pattern| !pattern.is_empty());
    let saved = client.save_legacy_index_template("movies", patterns, &definition).await.unwrap();
    assert_eq!(saved.patterns().collect::<Vec<_>>(), ["movies-*"]);
    let loaded = client.get_legacy_index_template("movies").await.unwrap().unwrap();
    assert_eq!(loaded.raw, raw);
    assert_eq!(loaded.patterns().collect::<Vec<_>>(), ["movies-*"]);
    assert!(client.save_legacy_index_template("movies", ["movies-*"], &definition).await.is_err());
    client.delete_legacy_index_template("movies").await.unwrap();
    assert!(client.delete_index_template("movies").await.is_err());
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "PUT /_template/movies HTTP/1.1");
    assert_eq!(requests[0].json()["index_patterns"], json!(["movies-*"]));
    assert_eq!(requests[1].line, "GET /_template/movies HTTP/1.1");
    assert_eq!(requests[3].line, "DELETE /_template/movies HTTP/1.1");
    assert_eq!(requests[4].line, "DELETE /_index_template/movies HTTP/1.1");
}

#[tokio::test]
async fn index_named_error_keeps_literal_fields_settings_and_alias_metadata() {
    // HttpAddressedTest::test_an_index_named_error_can_be_read
    // IndexAddressedTest::test_literal_dotted_alias_in_index_metadata
    // IndexAddressedTest::aliased_index_get_returns_a_leaf_and_a_missing_path
    // IndexAddressedTest::test_restored_default_pipeline_can_be_reconfigured
    // IndexUpdateTest::test_last_setting_wins_across_prefixed_and_unprefixed_names
    let (client, server) = fixture(Engine::Elasticsearch, &[(200,
        r#"{"error":{"aliases":{"first.last":{}},"settings":{"index":{"number_of_shards":"2","default_pipeline":"original","max_result_window":"200"}},"mappings":{"properties":{"actor.name":{"type":"keyword"},"0":{"type":"integer"}}}}}"#
    )]);
    let index = client.resolve_index("error").await.unwrap().unwrap();
    assert_eq!(index.name, "error");
    assert_eq!(index.get("aliases.first.last"), Some(&json!({})));
    assert_eq!(index.get("mappings.properties.actor.name.type"), Some(&json!("keyword")));
    assert_eq!(index.get("mappings.properties.0.type"), Some(&json!("integer")));
    assert_eq!(index.get("settings.index.missing"), None);
    let description = index.definition().unwrap()
        .with_setting("default_pipeline", json!("replacement")).unwrap()
        .with_setting("index.max_result_window", json!(400)).unwrap();
    assert_eq!(description.settings()["default_pipeline"], "replacement");
    assert_eq!(description.settings()["max_result_window"], 400);
    assert_eq!(description.settings()["number_of_shards"], 2);
    assert_eq!(server.join().unwrap()[0].line, "GET /error HTTP/1.1");
}

#[tokio::test]
async fn resource_requests_reject_failed_items_shards_and_acknowledgements() {
    // HttpAddressedTest::test_stored_script_post_checks_acknowledgement
    // HttpAddressedTest::test_lowercase_ingest_put_checks_acknowledgement
    // HttpAddressedTest::test_pipeline_creation_reports_missing_acknowledgement
    // HttpAddressedTest::test_force_merge_reports_failed_shards
    // HttpAddressedTest::test_a_single_document_delete_reports_failed_shards
    // HttpAddressedTest::test_task_list_surfaces_partial_failures
    // HttpAddressedTest::test_completed_update_by_query_task_surfaces_its_partial_failure
    // HttpAddressedTest::test_completed_reindex_task_surfaces_cancellation
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"acknowledged":false}"#),
        (200, r#"{"acknowledged":false}"#),
        (200, r#"{"_shards":{"failed":1}}"#),
        (200, r#"{"_shards":{"failed":1}}"#),
        (200, r#"{"node_failures":[{"type":"failed_node_exception"}]}"#),
        (200, r#"{"task_failures":[{"type":"illegal_argument_exception"}]}"#),
        (200, r#"{"completed":true,"response":{"failures":[{"status":409,"cause":{"type":"version_conflict_engine_exception"}}]}}"#),
        (200, r#"{"completed":true,"response":{"canceled":"by user"}}"#),
        (200, r#"{"completed":true,"response":{"canceled":false,"failures":[]}}"#),
    ]);
    assert!(client.put_search_script("saved", &json!({})).await.is_err());
    assert!(client.put_ingest_pipeline("movies", &json!({})).await.is_err());
    assert!(client.force_merge("movies", 1).await.is_err());
    assert!(client.delete_document("movies", "deleted", Refresh::None).await.is_err());
    assert!(client.tasks().await.is_err());
    assert!(client.tasks().await.is_err());
    assert_eq!(client.task("node:1").await.unwrap_err().status(), Some(409));
    assert!(client.task("node:2").await.is_err());
    assert_eq!(client.task("node:3").await.unwrap()["completed"], true);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "PUT /_scripts/saved HTTP/1.1");
    assert_eq!(requests[1].line, "PUT /_ingest/pipeline/movies HTTP/1.1");
    assert_eq!(requests[6].line, "GET /_tasks/node%3A1 HTTP/1.1");
}

#[tokio::test]
async fn replacing_hits_keeps_a_json_list_the_original_and_each_suggestion_token() {
    // HttpAddressedTest::test_replacing_hits_on_a_response_copy_preserves_the_original
    // HttpAddressedTest::test_replacing_hits_with_filtered_results_keeps_a_json_list
    // HttpAddressedTest::test_autocompletion_reads_options_for_every_token
    // HttpAddressedTest::an_integer_hit_total_is_the_count
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, r#"{
        "hits":{"total":2,"hits":[{"_id":"1","_source":{}},{"_id":"2","_source":{"0":"value"}}]},
        "suggest":{"autocompletion":[{"text":"corect","options":[{"text":"correct"}]},{"text":"speling","options":[{"text":"spelling"}]}]}
    }"#)]);
    let original = client.search("movies", &json!({})).await.unwrap();
    let copy = original.clone().with_hits([original.raw()["hits"]["hits"][1].clone()]).unwrap();
    assert_eq!(original.raw()["hits"]["hits"].as_array().unwrap().len(), 2);
    assert_eq!(copy.raw()["hits"]["hits"], json!([{"_id":"2","_source":{"0":"value"}}]));
    assert_eq!(copy.total().unwrap().value, 2);
    assert_eq!(copy.autocompletion(), ["correct", "spelling"]);
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn closing_a_public_scan_stops_buffered_hits_and_keeps_caller_owned_snapshots() {
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"id":"started"}"#),
        (200, r#"{"pit_id":"latest","hits":{"hits":[{"_id":"1","sort":[1]},{"_id":"2","sort":[2]}]}}"#),
        (200, r#"{"succeeded":true,"num_freed":1}"#),
        (200, r#"{"hits":{"hits":[{"_id":"3","sort":[3]},{"_id":"4","sort":[4]}]}}"#),
    ]);
    let mut scan = client.start_scan("movies", &json!({"size":2}), "1m").await.unwrap();
    assert_eq!(scan.next_hit().await.unwrap().unwrap().document.id.as_deref(), Some("1"));
    scan.close().await.unwrap();
    scan.close().await.unwrap();
    assert!(scan.next_hit().await.unwrap().is_none());

    let mut borrowed = client.start_scan("movies", &json!({"size":2,"pit":{"id":"borrowed"}}), "1m").await.unwrap();
    assert_eq!(borrowed.next_hit().await.unwrap().unwrap().document.id.as_deref(), Some("3"));
    borrowed.close().await.unwrap();
    assert!(borrowed.next_hit().await.unwrap().is_none());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2].line, "DELETE /_pit HTTP/1.1");
    assert_eq!(requests[2].json(), json!({"id":"latest"}));
}

#[tokio::test]
async fn pit_sort_planning_keeps_collapse_and_appends_engine_tie_breakers() {
    // PitSortPlannerTest::collapse_skips_tiebreaker_and_preserves_user_sort
    // PitSortPlannerTest::collapse_with_empty_sort_returns_empty
    // PitSortPlannerTest::without_collapse_appends_shard_doc_on_elasticsearch
    // PitSortPlannerTest::without_collapse_appends_id_and_index_on_opensearch
    // PitSortPlannerTest::a_string_tiebreaker_is_not_added_twice
    // PitSortPlannerTest::a_score_beside_another_field_keeps_that_field
    // PitSortPlannerTest::a_tiebreaker_that_is_not_the_last_key_is_appended
    // PitSortPlannerTest::opensearch_preserves_a_sort_that_already_includes_index_and_id
    for (engine, collapse, sort, expected) in [
        (Engine::Elasticsearch,true,json!([{"price":"asc"}]),json!([{"price":"asc"}])),
        (Engine::Elasticsearch,true,json!([]),Value::Null),
        (Engine::Elasticsearch,false,json!([{"price":"asc"}]),json!([{"price":"asc"},{"_shard_doc":"asc"}])),
        (Engine::OpenSearch,false,json!([{"price":"asc"}]),json!([{"price":"asc"},{"_id":"asc"},{"_index":"asc"}])),
        (Engine::Elasticsearch,false,json!([{"processed_at":"asc"},"_shard_doc"]),json!([{"processed_at":"asc"},"_shard_doc"])),
        (Engine::OpenSearch,false,json!([{"price":"asc"},"_id"]),json!([{"price":"asc"},"_id",{"_index":"asc"}])),
        (Engine::Elasticsearch,false,json!([{"price":"asc","_score":"desc"}]),json!([{"price":"asc","_score":"desc"},{"_shard_doc":"asc"}])),
        (Engine::Elasticsearch,false,json!([{"_shard_doc":"asc","price":"asc"}]),json!([{"_shard_doc":"asc","price":"asc"},{"_shard_doc":"asc"}])),
        (Engine::Elasticsearch,false,json!([{"0":"asc","_shard_doc":"asc"}]),json!([{"0":"asc","_shard_doc":"asc"}])),
        (Engine::OpenSearch,false,json!([{"_id":"asc","price":"asc"}]),json!([{"_id":"asc","price":"asc"},{"_index":"asc"}])),
        (Engine::OpenSearch,false,json!(["_index",{"_id":"desc"},{"price":"asc"}]),json!(["_index",{"_id":"desc"},{"price":"asc"}])),
    ] {
        let (client, server) = fixture(engine, &[(200, r#"{"hits":{"hits":[]}}"#)]);
        let mut body = json!({"pit":{"id":"supplied"},"sort":sort});
        if collapse {
            body["collapse"] = json!({"field":"price"});
        }
        let mut cursor = client.start_scan("movies", &body, "1m").await.unwrap();
        assert!(cursor.next_hit().await.unwrap().is_none());
        let requests = server.join().unwrap();
        assert_eq!(requests[0].json()["sort"], expected, "{engine:?} {body}");
    }
}
