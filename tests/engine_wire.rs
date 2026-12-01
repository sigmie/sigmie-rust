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
    let len = responses.len();
    let mut replies = responses.into_iter();
    serve_requests(len, move |_| replies.next().unwrap())
}

fn serve_requests(
    count: usize,
    mut reply: impl FnMut(&Request) -> (u16, &'static str, Vec<u8>) + Send + 'static,
) -> (String, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        (0..count).map(|_| {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            let (status, headers, body) = reply(&request);
            let reason = match status {
                200 => "OK",
                201 => "Created",
                204 => "No Content",
                307 => "Temporary Redirect",
                400 => "Bad Request",
                403 => "Forbidden",
                500 => "Internal Server Error",
                502 => "Bad Gateway",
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
    // HttpAddressedTest::test_inner_hit_sources_serialize_as_json_objects
    // SearchCorrectnessTest::test_formatted_hit_sources_keep_numeric_field_names
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{
        "hits":{"total":{"value":1,"relation":"eq"},"hits":[{
          "_id":"result","_score":"Infinity","sort":[18446744073709551615],
          "_source":{"0":"zero","1":"one"},"fields":{"0":[10]},
          "inner_hits":{"top":{"hits":{"hits":[{"_source":{"0":"zero","1":"one"}},{"_source":{}}]}}}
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
    let raw = hits[0].to_raw();
    assert!(raw["inner_hits"]["top"]["hits"]["hits"][1]["_source"].is_object());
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

#[tokio::test]
async fn rebuild_resume_orders_creation_dates_and_abort_checks_acknowledgement() {
    // IndexAddressedTest::test_pending_rebuild_uses_creation_time_when_legacy_names_sort_in_reverse
    // IndexAddressedTest::test_abort_keeps_the_index_if_its_alias_update_is_unacknowledged
    // IndexAddressedTest::test_abort_succeeds_when_the_rebuild_index_is_already_missing
    let row = |name: &str, created: &str| {
        let hash = ring::digest::digest(&ring::digest::SHA256, name.as_bytes());
        let hash = hash.as_ref().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let pending = format!(".sigmie-rebuild-pending-{hash}");
        json!({
            "aliases":{pending:{"is_hidden":true}},
            "mappings":{"_meta":{"rebuild_of":"movies"}},
            "settings":{"index":{"creation_date":created}},
        })
    };
    let earlier = "movies_20241103015959000000";
    let later = "movies_20241103010000000000";
    let pending = json!({earlier:row(earlier,"1730613599000"),later:row(later,"1730613600000")}).to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200,&pending), (200,r#"{"acknowledged":false}"#),
        (404,r#"{"error":{"type":"index_not_found_exception"}}"#),
    ]);
    let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
    assert_eq!(rebuild.name(), later);
    assert!(rebuild.abort().await.is_err());
    rebuild.abort().await.unwrap();

    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "GET /movies_*?expand_wildcards=open%2Chidden&allow_no_indices=true HTTP/1.1");
    assert_eq!(requests[1].line, "POST /_aliases HTTP/1.1");
    assert_eq!(requests[2].line, requests[1].line);
    assert_eq!(requests[2].json()["actions"][0]["remove"]["index"], later);
}

#[tokio::test]
async fn write_blocks_and_deletes_require_engine_acknowledgements() {
    // IndexAddressedTest::test_disabling_writes_requires_acknowledgement_by_all_shards
    // HttpAddressedTest::test_delete_reports_unacknowledged_deletion
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200,r#"{"acknowledged":true,"shards_acknowledged":false,"indices":[{"name":"source","blocked":true}]}"#),
        (200,r#"{"acknowledged":false,"shards_acknowledged":true}"#),
        (200,r#"{"acknowledged":true,"shards_acknowledged":true}"#),
        (200,r#"{"acknowledged":true}"#), (200,r#"{"acknowledged":false}"#),
    ]);
    assert!(client.block_writes("source").await.is_err());
    assert!(client.block_writes("source").await.is_err());
    client.block_writes("source").await.unwrap();
    client.unblock_writes("source").await.unwrap();
    assert!(client.delete_index("source").await.is_err());

    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "PUT /source/_block/write HTTP/1.1");
    assert_eq!(requests[3].line, "PUT /source/_settings HTTP/1.1");
    assert_eq!(requests[3].json(), json!({"index":{"blocks.write":false}}));
    assert_eq!(requests[4].line, "DELETE /source HTTP/1.1");
}

#[tokio::test]
async fn create_if_absent_rejects_an_occupied_physical_name_and_propagates_permissions() {
    // IndexAddressedTest::test_create_if_not_exists_propagates_permission_errors
    // IndexAddressedTest::test_create_if_not_exists_reports_a_conflicting_physical_index
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (403,r#"{"error":{"type":"security_exception"}}"#),
        (200,r#"{"01":{"aliases":{},"mappings":{},"settings":{}}}"#),
    ]);
    let definition = sigmie::engine::IndexDefinition::new(&json!({}),&json!({})).unwrap();
    assert_eq!(client.create_managed_index_if_absent("movies", &definition).await.err().unwrap().status(), Some(403));
    assert!(client.create_managed_index_if_absent("01", &definition).await.err().unwrap().to_string().contains("physical index"));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "GET /movies HTTP/1.1");
    assert_eq!(requests[1].line, "GET /01 HTTP/1.1");
}

#[tokio::test]
async fn wire_json_and_ndjson_keep_numeric_keys_objects_and_integral_floats() {
    // HttpAddressedTest::test_ndjson_preserves_numeric_field_names_and_empty_objects
    // HttpAddressedTest::test_bulk_empty_action_metadata_is_an_object
    // HttpAddressedTest::test_document_write_requests_preserve_integral_floats
    // HttpAddressedTest::update_posts_the_given_document_body
    // HttpTest::json_request_has_correct_content_type_header
    // HttpTest::nd_request_has_correct_content_type_header_and_new_line_delimiter
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200,r#"{"items":[{"index":{"_id":"1","status":201}}]}"#),
        (200,r#"{"_id":"1","result":"updated"}"#),
    ]);
    let source = json!({"0":"value","empty":{},"integral":32.0,"unsigned":u64::MAX});
    let bulk = sigmie::engine::BulkOperation::Index { id: None, source: source.clone() };
    client.bulk("movies", &[bulk], Refresh::None, false).await.unwrap();
    let update = json!({"doc":source});
    client.update_document("movies","1",&update,Refresh::None).await.unwrap();
    let [bulk, write]: [Request;2] = server.join().unwrap().try_into().ok().unwrap();
    assert_eq!(bulk.ndjson(), [json!({"index":{}}), update["doc"].clone()]);
    assert!(bulk.body.contains(r#""integral":32.0"#));
    assert!(bulk.body.contains("18446744073709551615"));
    assert!(write.headers.iter().any(|header| header == "content-type: application/json\r\n"));
    assert_eq!(write.json(), update);
}

#[tokio::test]
async fn wire_paths_keep_literal_hashes_lists_and_explicit_realtime() {
    // HttpAddressedTest::a_document_id_with_a_hash_stays_in_the_path
    // HttpAddressedTest::a_hash_after_a_wildcard_stays_in_the_path
    // HttpAddressedTest::a_comma_list_keeps_the_wildcard
    // HttpAddressedTest::a_cat_pattern_keeps_the_hash_and_the_columns
    // HttpAddressedTest::a_search_index_list_keeps_the_comma
    // HttpAddressedTest::opening_a_point_in_time_sends_no_body
    // HttpAddressedTest::an_empty_pit_index_stays_on_the_cluster_host
    let (client,server) = fixture(Engine::Elasticsearch,&[
        (200,r#"{"_id":"id#1","result":"updated"}"#),
        (200,r#"{"hits":{"total":0,"hits":[]}}"#),
        (200,"[]"),
        (200,r#"{"docs":[{"_id":"1","found":true,"_source":{"title":"Movie"}}]}"#),
        (200,r#"{"id":"global"}"#),
        (200,r#"{"succeeded":true,"num_freed":1}"#),
    ]);
    client.update_document("movies","id#1",&json!({"doc":{"title":"Movie"}}),Refresh::Immediate).await.unwrap();
    client.search("movies*,other#archive",&json!({})).await.unwrap();
    client.list_indices("movies#*").await.unwrap();
    let docs = client.multi_get("movies",&json!({"docs":[{"_id":"1","_source":{"includes":["title","year"]}}]}),Some(false)).await.unwrap();
    assert_eq!(docs[0].source["title"], "Movie");
    client.open_point_in_time("","1m").await.unwrap().close().await.unwrap();

    let requests = server.join().unwrap();
    assert!(requests[0].line.starts_with("POST /movies/_update/id%231?"));
    assert_eq!(requests[1].line,"POST /movies*,other%23archive/_search HTTP/1.1");
    assert!(requests[2].line.starts_with("GET /_cat/indices/movies%23*?"));
    assert!(requests[2].line.contains("docs.count"));
    assert_eq!(requests[3].line, "POST /movies/_mget?realtime=false HTTP/1.1");
    assert_eq!(requests[3].json()["docs"][0]["_source"]["includes"], json!(["title","year"]));
    assert_eq!(requests[4].line, "POST /*/_pit?keep_alive=1m HTTP/1.1");
    assert!(requests[4].body.is_empty());
}

#[tokio::test]
async fn structured_errors_keep_dotted_names_and_partial_shard_failures() {
    // HttpAddressedTest::test_exception_paths_reach_dotted_field_names
    // HttpAddressedTest::test_literal_dotted_index_in_exception_json
    // HttpAddressedTest::test_partial_search_exception_identifies_the_shard_failure
    // HttpAddressedTest::test_exception_reads_an_object_from_a_document_source
    // HttpAddressedTest::test_audit_index_non_json_error_keeps_a_status_description
    let (client,server) = fixture(Engine::Elasticsearch,&[
        (400,r#"{"error":{"type":"mapper_parsing_exception"}}"#),
        (200,r#"{"_shards":{"failed":1,"failures":[{"reason":{"type":"query_shard_exception"}}]},"hits":{"hits":[{"_id":"1","_source":{"settings":{}}}]}}"#),
        (500,"Unstructured engine error"),
    ]);
    let mapping = json!({"properties":{"actor.name":{"type":"keyword"}}});
    let Error::Engine(error) = client.put_index_mapping("movies",&mapping).await.unwrap_err() else { panic!("expected engine error") };
    assert_eq!(error.request.unwrap().get("properties.actor.name.type"),Some(&json!("keyword")));
    let Error::Engine(error) = client.search("movies",&json!({})).await.unwrap_err() else { panic!("expected engine error") };
    assert_eq!(error.kind.as_deref(),Some("query_shard_exception"));
    assert_eq!(error.get("hits.hits.0._source.settings"),Some(&json!({})));
    let error = client.get_index("movies").await.unwrap_err();
    assert_eq!(error.status(),Some(500));
    assert!(error.to_string().contains("500"));
    let Error::Engine(error) = error else { panic!("expected engine error") };
    assert_eq!(error.response_body.as_deref(),Some("Unstructured engine error"));
    assert_eq!(server.join().unwrap().len(),3);
}

#[tokio::test]
async fn bulk_and_delete_by_query_failures_cannot_look_successful() {
    // HttpAddressedTest::test_bulk_with_only_the_error_flag_rejects_failed_writes
    // HttpAddressedTest::test_clear_reports_delete_by_query_failures
    let (client,server) = fixture(Engine::Elasticsearch,&[
        (200,r#"{"errors":true}"#),
        (200,r#"{"failures":[{"status":409,"cause":{"type":"version_conflict_engine_exception"}}],"deleted":0}"#),
    ]);
    let bulk = sigmie::engine::BulkOperation::Delete { id:"missing".into() };
    assert!(client.bulk("movies",&[bulk],Refresh::None,false).await.is_err());
    let error = client.delete_by_query("movies",&json!({"match_all":{}}),Refresh::Immediate).await.unwrap_err();
    assert_eq!(error.kind(),Some("version_conflict_engine_exception"));
    assert_eq!(error.status(),Some(409));
    assert_eq!(server.join().unwrap().len(),2);
}

#[tokio::test]
async fn terminal_search_page_closes_before_yielding_buffered_hits() {
    use sigmie::search::query::Request as Query;
    let last =
        r#"{"pit_id":"last","hits":{"hits":[{"_id":"one","sort":[1]},{"_id":"two","sort":[2]}]}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"opened"}"#),
            (200, last),
            (500, r#"{"error":{"reason":"close rejected"}}"#),
        ],
    );
    let mut query = Query::new();
    query
        .set("terminate_after", json!(1))
        .set("post_filter", json!({"term":{"status":"open"}}));
    let mut scan = query.lazy(&client, "books", 3).await.unwrap();
    let first = scan.next_hit().await;
    assert!(
        matches!(first, Err(Error::Engine(_))),
        "The terminal page was delivered before close: {first:?}"
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[2].json()["id"], "last");
    assert!(requests[1].json().get("terminate_after").is_none());
    assert_eq!(
        requests[1].json()["post_filter"],
        query.to_raw()["post_filter"]
    );
    assert_eq!(query.to_raw()["terminate_after"], 1);
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"opened"}"#),
            (200, last),
            (200, r#"{"succeeded":true}"#),
        ],
    );
    let mut scan = query.lazy(&client, "books", 3).await.unwrap();
    assert_eq!(
        scan.next_hit()
            .await
            .unwrap()
            .unwrap()
            .document
            .id
            .as_deref(),
        Some("one")
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[2].json()["id"], "last");
    assert_eq!(
        scan.next_hit()
            .await
            .unwrap()
            .unwrap()
            .document
            .id
            .as_deref(),
        Some("two")
    );
    assert!(scan.next_hit().await.unwrap().is_none());
}

#[tokio::test]
async fn partial_cursor_pages_close_the_rotated_snapshot_before_returning_an_error() {
    use sigmie::search::query::Request as Query;
    for partial in [
        json!({"timed_out":true,"hits":{"hits":[{"_id":"partial","sort":[2]}]}}),
        json!({"_shards":{"failed":1},"hits":{"hits":[]}}),
        json!({"_shards":{"total":2,"successful":1,"failed":0},"hits":{"hits":[]}}),
    ] {
        let mut partial = partial;
        partial["pit_id"] = json!("updated");
        let body = partial.to_string();
        let (client, server) = fixture(
            Engine::Elasticsearch,
            &[
                (200, r#"{"id":"opened"}"#),
                (
                    200,
                    r#"{"pit_id":"next","hits":{"hits":[{"_id":"complete","sort":[1]}]}}"#,
                ),
                (200, &body),
                (200, r#"{"succeeded":true}"#),
            ],
        );
        let mut scan = Query::new().lazy(&client, "books", 1).await.unwrap();
        assert_eq!(
            scan.next_hit()
                .await
                .unwrap()
                .unwrap()
                .document
                .id
                .as_deref(),
            Some("complete")
        );
        assert!(matches!(scan.next_hit().await, Err(Error::Engine(_))));
        let calls = server.join().unwrap();
        assert_eq!(calls[2].json()["pit"]["id"], "next");
        assert_eq!(calls[3].json()["id"], "updated");
    }
}

#[tokio::test]
async fn cursor_sorts_and_missing_groups_keep_their_search_order() {
    use sigmie::search::{Properties, Search, query::Request as Query};
    for (sort, first) in [
        (json!("date"), json!("date")),
        (json!({"date":"desc"}), json!({"date":"desc"})),
        (json!([{"_doc":"desc"}]), json!({"_doc":"desc"})),
        (json!([{"_score":"desc"}]), json!({"_score":"desc"})),
    ] {
        let (client, server) = fixture(
            Engine::Elasticsearch,
            &[
                (200, r#"{"id":"opened"}"#),
                (200, r#"{"hits":{"hits":[{"_id":"last","sort":[1]}]}}"#),
                (200, r#"{"hits":{"hits":[{"_id":"first","sort":[2]}]}}"#),
                (200, r#"{"hits":{"hits":[]}}"#),
                (200, r#"{"succeeded":true}"#),
            ],
        );
        let mut query = Query::new();
        query.set("sort", sort);
        let mut scan = query.lazy(&client, "books", 1).await.unwrap();
        let mut ids = Vec::new();
        while let Some(hit) = scan.next_hit().await.unwrap() {
            ids.push(hit.document.id.unwrap());
        }
        assert_eq!(ids, ["last", "first"]);
        let calls = server.join().unwrap();
        assert_eq!(calls[1].json()["sort"], json!([first,{"_shard_doc":"asc"}]));
        assert_eq!(calls[2].json()["search_after"], json!([1]));
    }
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"opened"}"#),
            (200, r#"{"hits":{"hits":[]}}"#),
            (200, r#"{"succeeded":true}"#),
        ],
    );
    let properties = Properties::default();
    let mut search = Search::new(&properties);
    search.sort = "_score:desc".into();
    search.after(vec![json!("old")]);
    let mut scan = search.lazy(&client, "books", 1).await.unwrap();
    assert!(scan.next_hit().await.unwrap().is_none());
    let calls = server.join().unwrap();
    assert_eq!(
        calls[1].json()["sort"],
        json!([{"_score":"desc"},{"_shard_doc":"asc"}])
    );
    assert!(calls[1].json().get("search_after").is_none());

    for missing in ["_first", "M"] {
        let mut pages = vec![
            (200, r#"{"id":"opened"}"#),
            (
                200,
                r#"{"hits":{"hits":[{"_id":"missing","sort":["M",0]}]}}"#,
            ),
        ];
        if missing == "M" {
            pages.push((
                200,
                r#"{"hits":{"hits":[{"_id":"last","fields":{"brand":["Z"]},"sort":["Z",1]}]}}"#,
            ));
        }
        pages.extend([
            (200, r#"{"hits":{"hits":[]}}"#),
            (200, r#"{"succeeded":true}"#),
        ]);
        let (client, server) = fixture(Engine::Elasticsearch, &pages);
        let mut query = Query::new();
        query
            .set("collapse", json!({"field":"brand"}))
            .set("sort", json!([{"brand":{"order":"asc","missing":missing}}]));
        let mut scan = query.lazy(&client, "books", 1).await.unwrap();
        let mut ids = vec![];
        while let Some(hit) = scan.next_hit().await.unwrap() {
            ids.push(hit.document.id.unwrap());
        }
        let calls = server.join().unwrap();
        let next = calls[2].json();
        if missing == "_first" {
            assert_eq!(ids, ["missing"]);
            assert_eq!(
                next["post_filter"]["bool"]["filter"],
                json!([{"exists":{"field":"brand"}}])
            );
        } else {
            assert_eq!(ids, ["missing", "last"]);
            assert_eq!(
                next["post_filter"]["bool"]["filter"][0]["bool"]["filter"],
                json!([{"range":{"brand":{"gte":"M"}}},{"exists":{"field":"brand"}}])
            );
        }
    }
}

#[tokio::test]
async fn interleaved_lazy_searches_keep_original_nested_match_limits() {
    use sigmie::search::{Field, InnerHits, Properties, Search};
    let props = Properties::new([Field::raw(
        "reviews",
        json!({"type":"nested","properties":{"comment":{"type":"text"}}}),
    )]);
    let nested = json!({"hits":{"total":{"value":2},"hits":[{"_nested":{"field":"reviews","offset":0},"_source":{"comment":"first"}},{"_nested":{"field":"reviews","offset":1},"_source":{"comment":"second"}}]}});
    let page=json!({"hits":{"hits":[{"_id":"a","sort":[1],"inner_hits":{"reviews#1":nested}},{"_id":"b","sort":[2],"inner_hits":{"reviews#1":nested}}]}}).to_string();
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"outer"}"#),
            (200, &page),
            (200, r#"{"succeeded":true}"#),
            (200, r#"{"id":"inner"}"#),
            (200, &page),
            (200, r#"{"succeeded":true}"#),
        ],
    );
    let mut search = Search::new(&props);
    search.query("product");
    search
        .inner_hits
        .request(&props, &["reviews.comment"], 1)
        .unwrap();
    let mut outer = search.lazy(&client, "books", 5).await.unwrap();
    let first = outer.next_hit().await.unwrap().unwrap();
    let (total, reviews) = InnerHits::matches(&first, "reviews");
    assert_eq!(total, 2);
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0]["comment"], "first");
    search
        .inner_hits
        .request(&props, &["reviews.comment"], 2)
        .unwrap();
    let mut inner = search.lazy(&client, "books", 5).await.unwrap();
    assert_eq!(
        InnerHits::matches(&inner.next_hit().await.unwrap().unwrap(), "reviews")
            .1
            .len(),
        2
    );
    assert_eq!(
        InnerHits::matches(&outer.next_hit().await.unwrap().unwrap(), "reviews")
            .1
            .len(),
        1
    );
    assert!(outer.next_hit().await.unwrap().is_none());
    assert_eq!(server.join().unwrap().len(), 6);
}

#[tokio::test]
async fn physical_index_deletion_deduplicates_an_alias_and_its_target() {
    // HttpAddressedTest::test_deleting_an_alias_and_its_physical_index_deletes_once
    let row = r#"{"movies_2026":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let (client,server) = fixture(Engine::Elasticsearch,&[(200,row),(200,row),(200,r#"{"acknowledged":true}"#)]);
    client.delete_indices(&["movies","movies_2026"]).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.iter().map(|request| request.line.as_str()).collect::<Vec<_>>(), [
        "GET /movies HTTP/1.1","GET /movies_2026 HTTP/1.1","DELETE /movies_2026 HTTP/1.1"
    ]);
}

#[test]
fn configured_index_counts_survive_null_overrides_and_implicit_engine_defaults() {
    // IndexAddressedTest::test_null_shard_settings_keep_the_configured_counts
    // IndexAddressedTest::test_shard_count_rejects_fractional_values
    // IndexAddressedTest::test_audit_config_can_override_the_engine_default
    let mapping = json!({"properties":{
        "title":{"type":"search_as_you_type"}, "object":{"type":"object","properties":{}}
    }});
    let settings = json!({"number_of_shards":2,"number_of_replicas":1,"knn":true,"blocks.read":false});
    let definition = sigmie::engine::IndexDefinition::new(&settings,&mapping).unwrap()
        .with_setting("index.number_of_shards",Value::Null).unwrap()
        .with_setting("index.number_of_replicas",Value::Null).unwrap()
        .with_setting("index.knn",json!(false)).unwrap();
    let raw = json!({
        "mappings":{"properties":{
            "title":{"type":"search_as_you_type","max_shingle_size":3,"doc_values":false},
            "object":{"type":"object"},
        }},
        "settings":{"index":{"number_of_shards":"2","number_of_replicas":"1","knn":"false"}}
    });
    assert!(definition.matches(&raw));
    let mut changed = raw.clone();
    changed["mappings"]["properties"]["title"]["max_shingle_size"] = json!(4);
    assert!(!definition.matches(&changed));
    assert!(definition.with_setting("index.number_of_shards",json!("2.5")).is_err());
}

fn marker(prefix: &str, name: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256,name.as_bytes());
    let hash=digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    format!(".sigmie-{prefix}-{hash}")
}

fn pending_rebuild(targets: &[&str]) -> String {
    let name = "movies_20241103015959000000";
    json!({name:{
        "aliases":{(marker("rebuild-pending",name)):{"is_hidden":true}},
        "mappings":{"_meta":{"rebuild_of":"movies","rebuild_targets":targets,"rebuild_replicas":0,"rebuild_refresh":"30s"}},
        "settings":{"index":{"creation_date":"1730613599000"}},
    }}).to_string()
}

#[tokio::test]
async fn incomplete_or_failed_tasks_keep_the_source_alias_and_restore_writes_when_terminal() {
    // IndexAddressedTest::test_unpacking_an_update_requires_its_task_id
    // IndexAddressedTest::test_finish_rejects_an_update_that_is_still_running
    // IndexAddressedTest::test_unsuccessful_completed_task_restores_source_writes
    // IndexUpdateTest::test_task_polling_surfaces_async_reindex_failures_and_restores_writes
    // IndexUpdateTest::test_lifecycle_failed_async_result_keeps_source_live_and_writable
    let old = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let (client,server) = fixture(Engine::Elasticsearch,&[(200,old),(200,r#"{"completed":false}"#)]);
    let mut missing_task=packed_update();
    missing_task.as_object_mut().unwrap().remove("task");
    assert!(matches!(sigmie::engine::IndexUpdateTask::unpack(client.clone(),&missing_task),Err(Error::InvalidInput(_))));
    let task=sigmie::engine::IndexUpdateTask::unpack(client,&packed_update()).unwrap();
    assert!(task.finish().await.err().unwrap().to_string().contains("still running"));
    assert_eq!(server.join().unwrap().len(),2);

    let owner=marker("update-source","dest");
    let marked=json!({"source":{"aliases":{owner.clone():{"is_hidden":true}}}}).to_string();
    for result in [
        json!({"failures":[{"cause":{"type":"mapper_parsing_exception"}}]}),
        json!({"failures":[],"canceled":"by user request"}),
        json!({"failures":[],"updated":1}),
    ] {
        let reply=json!({"completed":true,"response":result}).to_string();
        let (client,server)=fixture(Engine::Elasticsearch,&[
            (200,old),(200,&reply),(200,&marked),
            (200,r#"{"acknowledged":true}"#),(200,r#"{"acknowledged":true}"#),
            (200,old),
        ]);
        let task=sigmie::engine::IndexUpdateTask::unpack(client.clone(),&packed_update()).unwrap();
        assert!(task.finish().await.is_err());
        assert_eq!(client.resolve_index("movies").await.unwrap().unwrap().name,"source");
        let requests=server.join().unwrap();
        assert_eq!(requests[3].line,format!("PUT /{owner}/_settings HTTP/1.1"));
        assert_eq!(requests[3].json(),json!({"index":{"blocks.write":false}}));
        assert!(requests[4].json()["actions"].as_array().unwrap().iter().all(|action| action["remove"].is_object()));
        assert!(!requests.iter().any(|request| request.line.starts_with("DELETE ")));
    }
}

#[tokio::test]
async fn pending_rebuild_rejects_changed_sources_or_incompatible_filters() {
    // IndexAddressedTest::test_cutover_refuses_an_unexpected_alias_target
    // IndexAddressedTest::test_rebuild_rejects_source_indices_with_different_alias_filters
    // IndexUpdateTest::test_lifecycle_rebuild_rejects_a_swap_that_lost_its_source
    let pending = pending_rebuild(&["one","two"]);
    let sources = r#"{"one":{"aliases":{"movies":{}}},"two":{"aliases":{"movies":{}}}}"#;
    for (response,expected,extra) in [
        (r#"{"one":{"aliases":{"movies":{}}}}"#,"changed before cutover",false),
        (r#"{"one":{"aliases":{"movies":{}}},"two":{"aliases":{"movies":{}}},"additional":{"aliases":{"movies":{}}}}"#,"changed before cutover",false),
        (r#"{"one":{"aliases":{"movies":{"filter":{"term":{"year":1999}}}}},"two":{"aliases":{"movies":{"filter":{"term":{"year":2003}}}}}}"#,"different alias filters",true),
    ] {
        let mut replies=vec![(200,pending.as_str()),(200,response),(200,response)];
        if extra { replies.push((200,sources)); }
        let (client,server)=fixture(Engine::Elasticsearch,&replies);
        let rebuild=client.rebuilding("movies").await.unwrap().unwrap();
        let error=rebuild.finish(0).await.err().unwrap();
        assert!(error.to_string().contains(expected),"{error}");
        let requests=server.join().unwrap();
        assert!(requests.iter().all(|request| request.line.starts_with("GET ")));
    }
}

#[tokio::test]
async fn rebuild_compares_numeric_targets_as_strings_and_moves_equal_filters_atomically() {
    // IndexAddressedTest::test_alias_cutover_accepts_the_same_filter_with_different_json_key_order
    // IndexUpdateTest::test_lifecycle_rebuild_compares_numeric_index_names_as_strings
    // IndexUpdateTest::test_lifecycle_rebuild_restores_configured_refresh_interval
    const TARGET: &str = "movies_20241103015959000000";
    let pending=pending_rebuild(&["01","1"]);
    let aliases=r#"{"01":{"aliases":{"movies":{"filter":{"range":{"price":{"gt":10,"lt":50}}}}}},"1":{"aliases":{"movies":{"filter":{"range":{"price":{"lt":50,"gt":10}}}}}}}"#;
    let found=r#"{"01":{"aliases":{"movies":{}}},"1":{"aliases":{"movies":{}}}}"#;
    let retained=marker("retired",TARGET);
    let first=json!({"01":{"aliases":{retained.clone():{}}}}).to_string();
    let second=json!({"1":{"aliases":{retained:{}}}}).to_string();
    let live=json!({TARGET:{"aliases":{"movies":{}},"settings":{"index":{"refresh_interval":"30s"}},"mappings":{}}}).to_string();
    let ack=r#"{"acknowledged":true}"#;
    let (client,server)=fixture(Engine::Elasticsearch,&[
        (200,&pending),(200,aliases),(200,aliases),(200,found),
        (200,"{}"),(200,r#"{"count":0}"#),(200,ack),
        (200,aliases),(200,found),(200,ack),
        (200,&first),(200,ack),(200,&second),(200,ack),(200,&live),
    ]);
    let rebuild=client.rebuilding("movies").await.unwrap().unwrap();
    let index=rebuild.finish(0).await.unwrap();
    assert_eq!(index.metadata().name,TARGET);
    let requests=server.join().unwrap();
    assert_eq!(requests[6].json()["refresh_interval"],"30s");
    let actions=requests[9].json();
    assert_eq!(actions["actions"][0]["remove"]["index"],"01");
    assert_eq!(actions["actions"][1]["remove"]["index"],"1");
    assert_eq!(actions["actions"][3]["add"]["filter"],json!({"range":{"price":{"gt":10,"lt":50}}}));
    assert_eq!(requests[11].line,"DELETE /01 HTTP/1.1");
    assert_eq!(requests[13].line,"DELETE /1 HTTP/1.1");
}

#[tokio::test]
async fn rebuild_abort_retries_its_owned_index_and_keeps_fill_failures() {
    // IndexUpdateTest::test_lifecycle_abort_can_retry_a_failed_delete
    // IndexUpdateTest::test_lifecycle_rebuild_reports_the_fill_error_if_abort_fails
    // IndexUpdateTest::test_lifecycle_rebuild_preserves_builder_after_failed_creation
    let name="movies_20241103015959000000";
    let pending=pending_rebuild(&[]);
    let marked=json!({name:{"aliases":{(marker("rebuild-aborted",name)):{"is_hidden":true}}}}).to_string();
    let (client,server)=fixture(Engine::Elasticsearch,&[
        (200,&pending),(200,r#"{"acknowledged":true}"#),(200,&marked),
        (200,r#"{"acknowledged":false}"#),
        (404,r#"{"error":{"type":"aliases_not_found_exception"}}"#),
        (200,&marked),(200,r#"{"acknowledged":true}"#),
    ]);
    let rebuild=client.rebuilding("movies").await.unwrap().unwrap();
    assert!(rebuild.abort().await.is_err());
    rebuild.abort().await.unwrap();
    let requests=server.join().unwrap();
    assert_eq!(requests[3].line,format!("DELETE /{name} HTTP/1.1"));
    assert_eq!(requests[6].line,requests[3].line);

    let definition=sigmie::engine::IndexDefinition::new(&json!({"number_of_replicas":1,"refresh_interval":"30s"}),&json!({})).unwrap();
    let (client,server)=fixture(Engine::Elasticsearch,&[
        (404,"{}"),(404,""),(200,"{}"),
        (403,r#"{"error":{"type":"security_exception"}}"#),
    ]);
    assert_eq!(client.start_rebuild("movies",&definition).await.err().unwrap().status(),Some(403));
    assert_eq!(definition.settings()["number_of_replicas"],1);
    assert_eq!(definition.settings()["refresh_interval"],"30s");
    assert_eq!(server.join().unwrap().len(),4);

    let (client,server)=fixture(Engine::Elasticsearch,&[
        (404,"{}"),(404,""),(200,"{}"),(200,r#"{"acknowledged":true}"#),
        (403,r#"{"error":{"type":"security_exception"}}"#),
    ]);
    let result=client.rebuild_index("movies",&definition,0,|_| async {
        Err::<(),_>(Error::Validation("could not fill the index".into()))
    }).await;
    assert!(matches!(result,Err(Error::LifecycleRecovery {cause,recovery})
        if cause.to_string()=="could not fill the index" && recovery.status()==Some(403)));
    assert_eq!(server.join().unwrap().len(),5);
}

#[tokio::test]
async fn single_document_preserves_the_engine_payload_too_large_error() {
    let (client,server) = fixture(Engine::Elasticsearch,&[(413,r#"{"error":{"type":"content_too_long_exception","reason":"too large"},"status":413}"#)]);
    let error = client.collection("movies").add(Document::new(json!({"title":"large"}))).await.unwrap_err();
    assert_eq!(error.status(),Some(413));
    assert_eq!(error.kind(),Some("content_too_long_exception"));
    assert_eq!(server.join().unwrap().len(),1);
}

#[tokio::test]
async fn explicit_cleanup_handles_many_long_names_and_a_removed_index() {
    // ApiAssertionsExampleTest::test_cleanup_handles_many_long_index_names
    // ApiAssertionsExampleTest::test_cleanup_tolerates_an_index_removed_after_listing
    let prefix = format!("long-{}", "a".repeat(220));
    let names = (0..24).map(|pos| format!("{prefix}-{pos:02}")).collect::<Vec<_>>();
    let definitions = names.iter().map(|name| json!({name:{"aliases":{},"settings":{},"mappings":{}}}).to_string()).collect::<Vec<_>>();
    let mut replies = definitions.iter().map(|row| (200,row.as_str())).collect::<Vec<_>>();
    replies.push((404,r#"{"error":{"type":"index_not_found_exception"}}"#));
    replies.extend((1..24).map(|_| (200,r#"{"acknowledged":true}"#)));
    let (client,server)=fixture(Engine::Elasticsearch,&replies);
    let params=names.iter().map(String::as_str).collect::<Vec<_>>();
    client.delete_indices(&params).await.unwrap();
    let requests=server.join().unwrap();
    assert_eq!(requests.len(), 48);
    for (name,request) in names.iter().zip(&requests[24..]) {
        assert_eq!(request.line,format!("DELETE /{name} HTTP/1.1"));
    }
}

#[tokio::test]
async fn custom_formatters_receive_validated_search_responses() {
    use sigmie::search::{Properties, Search};

    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"took":3,"hits":{"hits":[{"_id":"42","_source":{"title":"Guide"}}]}}"#),
        (200, r#"{"took":4,"hits":{"hits":[{"_id":"43","_source":{"title":"Another guide"}}]}}"#),
        (200, r#"{"timed_out":true,"hits":{"hits":[{"_id":"partial"}]}}"#),
    ]);
    let properties = Properties::default();
    let search = Search::new(&properties);
    let (first, hits) = search.execute_with(&client, "products", |response| {
        (json!({"custom": true, "took":response.raw()["took"]}), response.hits().unwrap())
    }).await.unwrap();
    let raw = search.execute_with(&client, "products", |response| response.raw().clone())
        .await.unwrap();
    assert_eq!(first, json!({"custom": true, "took":3}));
    assert_eq!(hits[0].document.id.as_deref(), Some("42"));
    assert_eq!(hits[0].document.source, json!({"title":"Guide"}));
    assert_eq!(raw["hits"]["hits"][0]["_id"], "43");
    assert_eq!(sigmie::engine::SearchResponse::decode(200, raw).unwrap()
        .hits().unwrap()[0].document.id.as_deref(), Some("43"));
    assert!(matches!(search.execute_with(&client, "products", |_| {
        panic!("formatter must never receive partial hits")
    }).await, Err(Error::Engine(_))));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[test]
fn hydrated_hits_round_trip_numeric_keys_null_source_and_search_metadata() {
    use sigmie::engine::{Hit, SearchResponse};
    use sigmie::search::InnerHits;

    let response = SearchResponse::decode(200, json!({"hits":{"hits":[
        {"_score":"Infinity","_source":{"0":"zero"},"_index":"0","sort":[1],
            "highlight":{"0":["<em>zero</em>"]},"fields":{"0":[10]},
            "_matches":{"0":{"total":1,"items":[{"sku":"A"}]}},"_rerank_score":0.75},
        {"_id":"42","_score":"-Infinity","_source":null},
        {"_id":"doc","_index":"products","_score":2.0,"_rerank_score":0.75,"_source":{"sku":"A"}}
    ]}})).unwrap();
    assert_eq!(response.total(), None);
    let hits = response.hits().unwrap();
    assert_eq!(hits[0].document.id, None);
    assert_eq!(hits[0].score, Some(f64::INFINITY));
    assert_eq!(hits[1].score, Some(f64::NEG_INFINITY));
    let raw = serde_json::from_str::<Value>(&hits[0].to_raw().to_string()).unwrap();
    assert_eq!(raw["_source"], json!({"0":"zero"}));
    assert_eq!(raw["_index"], "0");
    assert_eq!(raw["fields"], json!({"0":[10]}));
    assert_eq!(raw["highlight"], json!({"0":["<em>zero</em>"]}));
    assert_eq!(raw["_rerank_score"], 0.75);
    assert_eq!(raw["_score"], "Infinity");
    assert_eq!(InnerHits::matches(&raw, "0"), (1, &[json!({"sku":"A"})][..]));
    assert_eq!(Hit::from_raw(&raw).unwrap().document, hits[0].document);
    assert_eq!(hits[1].to_raw(), json!({"_id":"42","_score":"-Infinity","_source":{}}));
    assert_eq!(hits[2].score, Some(2.0));
    assert_eq!(hits[2].to_raw()["_rerank_score"], 0.75);
    assert_eq!(hits[2].document.source["sku"], "A");
    let counted = SearchResponse::decode(200, json!({"hits":{"total":7,"hits":[]}})).unwrap();
    assert_eq!(counted.total().unwrap().value, 7);
}

#[tokio::test]
async fn numeric_document_sources_and_index_boosts_keep_object_shape_on_the_wire() {
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"docs":[]}"#),
        (200, r#"{"responses":[{"hits":{"hits":[]}}]}"#),
    ]);
    let inputs = [Document::new(json!({})), Document::new(json!({"0":"Star Trek"}))];
    client.simulate_ingest_pipeline("autocomplete",
        &json!({"docs":inputs.iter().map(Document::to_raw).collect::<Vec<_>>()}))
        .await.unwrap();
    let mut query = sigmie::search::query::Request::new();
    query.set("indices_boost", json!([{"0":2}]));
    client.multi_search(&[query.multi_search_request("0,orders")]).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].json()["docs"][0]["_source"], json!({}));
    assert_eq!(requests[0].json()["docs"][1]["_source"], json!({"0":"Star Trek"}));
    assert_eq!(requests[1].ndjson()[1]["indices_boost"], json!([{"0":2}]));
}

#[tokio::test]
async fn sigmie_host_settings_ignore_empty_entries_and_probe_connection_health() {
    let (endpoint, server) = serve(vec![(200, "", b"{}".to_vec())]);
    let hosts = format!("{endpoint}, ");
    let client = Client::from_hosts(hosts.split(','), Engine::Elasticsearch).unwrap();
    assert!(sigmie::Sigmie::new(client.clone()).is_connected().await);
    assert_eq!(server.join().unwrap()[0].line, "GET / HTTP/1.1");
    assert!(!client.is_connected().await);
    assert!(sigmie::Sigmie::new(Client::for_serverless(&endpoint, "test-key").unwrap()).is_serverless());
}

#[tokio::test]
async fn resumed_serverless_rebuilds_restore_the_default_interval_without_replicas() {
    // IndexAddressedTest::a_null_replica_count_is_omitted_from_the_settings
    // IndexUpdateTest::serverless_finish_omits_replicas_and_uses_5s_refresh_interval
    const TARGET:&str="movies_20241103015959000000";
    let mut pending:Value=serde_json::from_str(&pending_rebuild(&[])).unwrap();
    let meta=pending[TARGET]["mappings"]["_meta"].as_object_mut().unwrap();
    meta.insert("rebuild_replicas".into(),Value::Null);
    meta.remove("rebuild_refresh");
    let pending=pending.to_string();
    let live=json!({TARGET:{"aliases":{"movies":{}},"mappings":{},"settings":{"index":{"refresh_interval":"5s"}}}}).to_string();
    let (client,server)=fixture(Engine::Elasticsearch,&[
        (200,&pending),(404,"{}"),(404,"{}"),
        (200,"{}"),(200,r#"{"count":0}"#),(200,r#"{"acknowledged":true}"#),
        (404,"{}"),(200,r#"{"acknowledged":true}"#),(200,&live),
    ]);
    let client=client.with_serverless();
    let pending=client.rebuilding("movies").await.unwrap().unwrap();
    let live=pending.finish(0).await.unwrap();
    assert_eq!(live.metadata().get("settings.index.refresh_interval"),Some(&json!("5s")));
    let requests=server.join().unwrap();
    let settings=requests[5].json();
    assert_eq!(settings["refresh_interval"],"5s");
    assert!(settings.get("number_of_replicas").is_none());
}

#[tokio::test]
async fn prepared_vector_cursor_uses_its_page_size_without_mutating_the_display_request() {
    use sigmie::search::{Field, Properties, Search};
    use sigmie::semantic::{DocumentBoost, SemanticField, SemanticInput, SemanticQuery, SemanticSearch, VectorField};
    for engine in [Engine::Elasticsearch, Engine::OpenSearch] {
        let (opened,closed) = match engine {
            Engine::Elasticsearch => (r#"{"id":"snapshot"}"#,r#"{"succeeded":true,"num_freed":1}"#),
            Engine::OpenSearch => (r#"{"pit_id":"snapshot"}"#,r#"{"pits":[{"pit_id":"snapshot","successful":true}]}"#),
        };
        for grouped in [false,true] {
            let (client,server) = fixture(engine,&[(200,opened),(200,r#"{"hits":{"hits":[]}}"#),(200,closed)]);
            let props=Properties::new([Field::new("title","text"),Field::new("brand","keyword")]);
            let mut search=Search::new(&props);
            search.size=4;
            search.offset(4);
            let mut semantic=SemanticSearch {engine,..Default::default()};
            if grouped {
                search.unique_by("brand",9);
                semantic.document_boost=Some(DocumentBoost{field:"rank".into()});
            }
            let fields=[SemanticField::new("title",[VectorField::accuracy(1,2).unwrap()])];
            let query=[SemanticQuery::new(SemanticInput::Vector(vec![1.,0.]))];
            let prepared=semantic.prepare_search(&search,&fields,&query,&Default::default(),&mut Default::default()).await.unwrap();
            let original=prepared.body().clone();
            let mut scan=prepared.lazy(&client,"movies",7).await.unwrap();
            assert!(scan.next_hit().await.unwrap().is_none());
            let requests=server.join().unwrap();
            let sent=requests[1].json();
            assert_eq!(sent["size"],7);
            assert!(sent.get("from").is_none());
            let options = if !sent["knn"].is_null() { &sent["knn"][0] } else {
                fn knn(value:&Value)->Option<&Value> {
                    match value {
                        Value::Object(object) => object.get("knn").or_else(||object.values().find_map(knn)),
                        Value::Array(values) => values.iter().find_map(knn),
                        _ => None,
                    }
                }
                let clause=knn(&sent["query"]).unwrap();
                if engine==Engine::OpenSearch { clause.as_object().unwrap().values().next().unwrap() } else { clause }
            };
            assert_eq!(options["k"],if grouped {10} else {7});
            if engine==Engine::Elasticsearch { assert_eq!(options["num_candidates"],1000); }
            assert_eq!(original["from"],4);
            assert_eq!(original["size"],4);
            assert_eq!(prepared.body(),&original);
        }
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
            from:"2026-01-01",
            to:"2027-01-01",
            limit: 1,
            source: Default::default(),
            sort: None,
        }));
        dashboard.search(|options| { options.insert("size".into(), json!(1)); });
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
    for output in [result, reformatted] {
        assert_eq!(output.results[0].1["orders"]["rows"][0]["document"], first["_source"]);
        assert_eq!(output.hits(), [&first, &second]);
        assert_eq!(output.grouped_hits(), json!({"orders":[first, second]}));
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[0].ndjson()[1]["size"], 1);
    assert_eq!(requests[0].ndjson()[1]["aggs"]["orders"]["aggs"]["hits"]["top_hits"]["size"], 1);
}

#[tokio::test]
async fn lazy_search_appends_pit_tiebreakers_and_uses_rotated_ids() {
    use sigmie::search::{Properties, Search};

    for (engine, sort, opened, closed, expected_sort, expected_close) in [
        (Engine::Elasticsearch, "", r#"{"id":"opened"}"#, r#"{"succeeded":true}"#,
            json!([{"_shard_doc":"asc"}]), json!({"id":"rotated"})),
        (Engine::Elasticsearch, "_doc", r#"{"id":"opened"}"#, r#"{"succeeded":true}"#,
            json!(["_doc",{"_shard_doc":"asc"}]), json!({"id":"rotated"})),
        (Engine::OpenSearch, "_score", r#"{"pit_id":"opened"}"#,
            r#"{"pits":[{"pit_id":"rotated","successful":true}]}"#,
            json!(["_score",{"_id":"asc"},{"_index":"asc"}]), json!({"pit_id":["rotated"]})),
    ] {
        let (client, server) = fixture(engine, &[
            (200, opened),
            (200, r#"{"pit":{"id":"rotated"},"hits":{"hits":[]}}"#),
            (200, closed),
        ]);
        let properties = Properties::default();
        let mut search = Search::new(&properties);
        search.sort = sort.to_owned();
        let mut scan = search.lazy(&client, "orders", 1).await.unwrap();
        assert!(scan.next_hit().await.unwrap().is_none());
        let requests = server.join().unwrap();
        assert_eq!(requests[1].json()["pit"]["id"], "opened");
        assert_eq!(requests[1].json()["sort"], expected_sort);
        assert_eq!(requests[2].json(), expected_close);
    }
}

#[tokio::test]
async fn failed_refresh_or_async_submission_restores_owned_source_writes() {
    // IndexUpdateTest::test_lifecycle_update_does_not_copy_after_a_failed_source_refresh
    // IndexUpdateTest::test_lifecycle_async_start_failure_restores_writes_after_refreshing
    for fail_refresh in [true,false] {
        let mut destination = String::new();
        let mut owner = String::new();
        let mut blocked = false;
        let mut refreshed = false;
        let (endpoint,server)=serve_requests(if fail_refresh {12} else {13},move |request| {
            let raw = request.line.split_whitespace().collect::<Vec<_>>();
            let (method,path)=(raw[0],raw[1].split('?').next().unwrap());
            let mut status=200;
            let response = match (method,path) {
                ("GET","/movies") => {
                    let aliases = if owner.is_empty() || !blocked {json!({"movies":{}})} else {json!({"movies":{},owner.clone():{"is_hidden":true}})};
                    json!({"source":{"aliases":aliases,"settings":{"index":{"uuid":"source-uuid"}},"mappings":{}}})
                },
                ("GET","/source") => {
                    let aliases = if owner.is_empty() {json!({"movies":{}})} else {json!({"movies":{},owner.clone():{"is_hidden":true}})};
                    json!({"source":{"aliases":aliases,"settings":{"index":{"uuid":"source-uuid"}},"mappings":{}}})
                },
                ("PUT",path) if path.starts_with("/movies_") => {
                    destination = path[1..].into();
                    json!({"acknowledged":true,"shards_acknowledged":true})
                },
                ("POST","/_aliases") if owner.is_empty() => {
                    let actions=request.json();
                    assert_eq!(actions["actions"][0]["add"]["index"],"source");
                    assert_eq!(actions["actions"][1]["add"]["index"],destination);
                    owner=actions["actions"][0]["add"]["alias"].as_str().unwrap().into();
                    json!({"acknowledged":true})
                },
                ("GET",path) if path==format!("/{destination}/_settings") => json!({destination.clone():{"settings":{}}}),
                ("PUT",path) if path==format!("/{owner}/_block/write") => {
                    blocked=true;
                    json!({"acknowledged":true,"shards_acknowledged":true})
                },
                ("POST","/source/_refresh") => {
                    assert!(blocked);
                    refreshed=!fail_refresh;
                    json!({"_shards":{"failed":u8::from(fail_refresh)}})
                },
                ("POST","/_reindex") => {
                    assert!(refreshed && blocked, "reindex ran before source refresh");
                    status=403;
                    json!({"error":{"type":"security_exception"}})
                },
                ("GET",path) if path==format!("/_alias/{owner}") => json!({"source":{"aliases":{owner.clone():{}}}}),
                ("PUT",path) if path==format!("/{owner}/_settings") => {
                    assert_eq!(request.json(),json!({"index":{"blocks.write":false}}));
                    blocked=false;
                    json!({"acknowledged":true})
                },
                ("POST","/_aliases") => {
                    assert!(!blocked);
                    assert!(request.json()["actions"].as_array().unwrap().iter().all(|action| action["remove"].is_object()));
                    json!({"acknowledged":true})
                },
                _ => panic!("unexpected wire request: {}",request.line),
            };
            (status,"",response.to_string().into_bytes())
        });
        let client=Client::new(&endpoint,Engine::Elasticsearch).unwrap();
        let index=client.managed_index("movies").await.unwrap().unwrap();
        let definition=sigmie::engine::IndexDefinition::new(&json!({"number_of_replicas":0}),&json!({})).unwrap();
        let error=index.start_update(&definition).await.err().unwrap();
        assert_eq!(error.status(),Some(if fail_refresh {200} else {403}));
        assert_eq!(client.resolve_index("movies").await.unwrap().unwrap().name,"source");
        let requests=server.join().unwrap();
        assert_eq!(requests.iter().any(|request| request.line.starts_with("POST /_reindex")),!fail_refresh);
    }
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
    assert_eq!(source.values_at("orders.product.code"), [&json!("A"), &json!("B"), &json!("C")]);
    assert_eq!(source.values_at("details"), [&json!({"0":"paid"})]);
    assert!(source.values_at("orders.product.missing").is_empty());
}

#[tokio::test]
async fn serverless_update_long_polls_once_and_restores_no_replica_override() {
    // IndexAddressedTest::a_serverless_update_accepts_null_replicas
    // IndexUpdateTest::test_lifecycle_wait_does_not_spend_all_attempts_before_the_task_can_finish
    // IndexUpdateTest::serverless_update_omits_replicas_and_uses_5s_refresh_interval
    let mut packed=packed_update();
    packed["requested_replicas"]=Value::Null;
    let owner=marker("update-source","dest");
    let retired=marker("retired","dest");
    let locked=json!({"source":{"aliases":{"movies":{},owner.clone():{"is_hidden":true}}}}).to_string();
    let marked=json!({"source":{"aliases":{retired:{}}}}).to_string();
    let old=r#"{"source":{"aliases":{"movies":{}}}}"#;
    let live=r#"{"dest":{"aliases":{"movies":{}},"mappings":{},"settings":{"index":{"refresh_interval":"5s"}}}}"#;
    let responses=[
        (200,old),(200,r#"{"completed":true,"response":{"failures":[],"timed_out":false,"created":1,"total":1}}"#),
        (200,old),(200,r#"{"acknowledged":true}"#),
        (200,old),(200,locked.as_str()),(200,r#"{"acknowledged":true}"#),
        (200,marked.as_str()),(200,r#"{"acknowledged":true}"#),(200,live),
    ];
    let mut replies=responses.into_iter().map(|(status,body)|(status,body.as_bytes().to_vec())).collect::<Vec<_>>().into_iter();
    let (endpoint,server)=serve_requests(10,move |request| {
        if request.line.starts_with("GET /_tasks/") {
            assert!(request.line.contains("wait_for_completion=true&timeout=1s"));
            std::thread::sleep(Duration::from_millis(100));
        }
        let (status,body)=replies.next().unwrap();
        (status,"",body)
    });
    let client=Client::new(&endpoint,Engine::Elasticsearch).unwrap().with_serverless();
    let task=sigmie::engine::IndexUpdateTask::unpack(client,&packed).unwrap();
    let result=task.wait_and_finish(1).await.unwrap();
    assert_eq!(result.metadata().name,"dest");
    let requests=server.join().unwrap();
    assert_eq!(requests[3].json(),json!({"refresh_interval":"5s"}));
    assert_eq!(requests.iter().filter(|request| request.line.starts_with("GET /_tasks/")).count(),1);
}

#[tokio::test]
async fn completing_an_update_checks_alias_ownership_before_cutover() {
    // IndexAddressedTest::test_finishing_an_update_refuses_to_replace_an_occupied_new_alias
    let task_success=r#"{"completed":true,"response":{"failures":[],"timed_out":false,"created":1,"total":1}}"#;
    let reserved=r#"{"occupied":{"aliases":{"next":{}}}}"#;
    let old=r#"{"source":{"aliases":{"movies":{}}}}"#;
    let owner=marker("update-source","dest");
    let locked=json!({"source":{"aliases":{owner:{}}}}).to_string();
    let mut packed=packed_update();
    packed["new_alias"]=json!("next");
    let (client,server)=fixture(Engine::Elasticsearch,&[
        (200,reserved),(200,task_success),(200,reserved),(200,r#"{"acknowledged":true}"#),
        (200,old),(200,reserved),(200,&locked),
    ]);
    let task=sigmie::engine::IndexUpdateTask::unpack(client,&packed).unwrap();
    assert!(task.finish().await.err().unwrap().to_string().contains("already in use"));
    let requests=server.join().unwrap();
    assert!(requests.iter().all(|request| !request.line.starts_with("POST /_aliases")));

    let reassigned=r#"{"other":{"aliases":{"movies":{}}}}"#;
    let (client,server)=fixture(Engine::Elasticsearch,&[
        (200,reassigned),(200,task_success),(200,reassigned),(200,r#"{"acknowledged":true}"#),
        (200,reassigned),(404,"{}"),(404,"{}"),(404,"{}"),
    ]);
    let task=sigmie::engine::IndexUpdateTask::unpack(client,&packed_update()).unwrap();
    assert!(task.finish().await.err().unwrap().to_string().contains("changed before cutover"));
    assert!(server.join().unwrap().iter().all(|request| !request.line.starts_with("POST /_aliases")));
}

#[tokio::test]
async fn finishing_an_update_rejects_an_alias_reassigned_after_promotion() {
    // IndexAddressedTest::test_finished_update_rejects_a_subsequent_alias_target
    let dest = r#"{"dest":{"aliases":{"movies":{}}}}"#;
    let reassigned = r#"{"other":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, dest),
        (404, r#"{"error":{"type":"index_not_found_exception"}}"#),
        (200, reassigned),
    ]);
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    let error = task.finish().await.err().unwrap();
    assert!(error.to_string().contains("alias 'movies' no longer points to 'dest'"), "{error}");
    assert!(server.join().unwrap().iter().all(|request| request.line.starts_with("GET ")));
}

#[tokio::test]
async fn missing_stored_scripts_return_no_source_no_deletion_and_no_rendering() {
    let absent = r#"{"error":{"type":"resource_not_found_exception","reason":"missing"}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (404, r#"{"found":false}"#),
        (404, absent),
        (404, absent),
    ]);
    let template = client.stored_template("absent");
    assert_eq!(template.source().await.unwrap(), None);
    assert!(!template.delete().await.unwrap());
    assert_eq!(template.render(json!({})).await.unwrap(), None);
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
async fn utility_document_and_response_helpers_expose_values_and_failures() {
    use sigmie::{engine::{BulkOperation, SearchResponse}, semantic::ClassificationResult};
    let mut document = Document::new(json!({"title":"Helper", "nested":{"value":10}})).with_id("helper");
    assert_eq!(document.get("title"), Some(&json!("Helper")));
    assert_eq!(document.get("nested.value"), Some(&json!(10)));
    document.source.as_object_mut().unwrap().remove("title");
    assert_eq!(document.get("title"), None);
    let response = SearchResponse::decode(200, json!({"suggest":{"autocompletion":[{"options":[{"text":"alpha"}]}]}})).unwrap();
    assert_eq!(response.autocompletion(), ["alpha"]);

    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"errors":true,"items":[{"index":{"status":500}}]}"#),
    ]);
    let operation = BulkOperation::Index { id: document.id, source: document.source };
    let Err(Error::Bulk(bulk)) = client.bulk("guides", &[operation], Refresh::None, false).await else {
        panic!("expected failed bulk response");
    };
    let failure = bulk.failures().next().unwrap();
    assert_eq!((failure.action.as_str(), failure.status), ("index", 500));
    assert_eq!(failure.raw, json!({"status":500}));
    assert_eq!(server.join().unwrap().len(), 1);
    let classification = ClassificationResult {label:"docs".into(), confidence:0.75, scores:vec![("docs".into(),0.75)]};
    assert_eq!(classification.label, "docs");
    assert_eq!(classification.confidence, 0.75);
    assert_eq!(classification.scores, [("docs".into(), 0.75)]);
    assert_eq!(classification.score("docs"), Some(0.75));
    assert_eq!(classification.score("missing"), None);
}

#[tokio::test]
async fn rebuild_does_not_delete_when_alias_or_ownership_cannot_be_read() {
    // IndexAddressedTest::test_rebuild_rejects_an_unexpected_alias_lookup_status
    // IndexAddressedTest::test_rebuild_does_not_delete_a_source_if_retirement_cannot_be_confirmed
    // IndexAddressedTest::test_abort_reports_an_unexpected_marker_lookup_status
    let pending = pending_rebuild(&["source"]);
    let name = "movies_20241103015959000000";
    let promoted = json!({name: {"aliases": {"movies": {}}}}).to_string();
    let missing_alias = r#"{"error":{"type":"aliases_not_found_exception"}}"#;
    for (abort, replies) in [
        (false, vec![(204, "")]),
        (false, vec![(200, promoted.as_str()), (204, "")]),
        (true, vec![(404, missing_alias), (204, "")]),
    ] {
        let mut responses = vec![(200, pending.as_str())];
        responses.extend(replies);
        let (client, server) = fixture(Engine::Elasticsearch, &responses);
        let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
        let error = if abort {
            rebuild.abort().await.unwrap_err()
        } else {
            rebuild.finish(0).await.err().unwrap()
        };
        assert!(matches!(error, Error::InvalidResponse(_) | Error::Engine(_)), "{error}");
        assert!(server.join().unwrap().iter().all(|request| !request.line.starts_with("DELETE ")));
    }
}

#[tokio::test]
async fn wire_decoders_preserve_empty_sources_sort_and_nested_matches() {
    // HttpAddressedTest::a_hit_or_mget_doc_without_source_is_an_empty_document
    // HttpAddressedTest::hit_from_raw_accepts_a_null_source
    // HttpAddressedTest::hits_keep_sort_and_nested_matches
    let matches = json!({"reviews":{"total":1,"items":[{"_offset":0,"comment":"Battery"}]}});
    let hits = json!({"hits":{"hits":[
        {"_id":"1","_index":"movies","_score":1.0},
        {"_id":"2","_index":"movies","_score":1.0,"_source":null,"sort":[3,"matrix"],"_matches":matches}
    ]}}).to_string();
    let docs = r#"{"docs":[{"found":true,"_id":"1","_index":"movies"},{"found":true,"_id":"2","_index":"movies","_source":null},{"found":false,"_id":"3","_index":"movies"}]}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &hits), (200, docs)]);
    let hits = client.search("movies", &json!({})).await.unwrap().hits().unwrap();
    let docs = client.multi_get("movies", &json!({"ids":["1","2","3"]}), Some(false)).await.unwrap();
    let hit = sigmie::engine::Hit::from_raw(&json!({"_id":"1","_score":1.0,"_source":null})).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(docs.len(), 2);
    assert!(hits.iter().all(|hit| hit.document.source == json!({})));
    assert!(docs.iter().all(|doc| doc.source == json!({})));
    assert_eq!(hit.document.source, json!({}));
    assert_eq!(hit.document.id.as_deref(), Some("1"));
    assert_eq!(hit.score, Some(1.0));
    assert_eq!(hits[1].sort, [json!(3), json!("matrix")]);
    assert_eq!(hits[1].to_raw()["_matches"], matches);
    server.join().unwrap();
}

#[tokio::test]
async fn wire_errors_preserve_fractional_json_and_invalid_utf8_status() {
    // HttpAddressedTest::test_raw_exception_preserves_fractional_type
    // HttpAddressedTest::an_exception_body_with_invalid_utf8_is_constructed
    let (endpoint, server) = serve_requests(2, |request| {
        if request.line.contains("/bad-json") {
            (400, "", br#"{"request":{"boost":1.0}}"#.to_vec())
        } else {
            (502, "", b"bad \xB1 bytes".to_vec())
        }
    });
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let Error::Engine(error) = client.get_index("bad-json").await.unwrap_err() else { panic!("expected an engine error") };
    assert!(error.get("request.boost").unwrap().as_number().unwrap().is_f64());
    assert_eq!(error.payload, json!({"request":{"boost":1.0}}));
    let Error::Engine(error) = client.get_index("bad-utf8").await.unwrap_err() else { panic!("expected an engine error") };
    assert_eq!(error.status, 502);
    assert_eq!(error.response_body.as_deref(), Some("bad � bytes"));
    server.join().unwrap();
}

#[tokio::test]
async fn prior_search_results_retain_their_page_query_and_match_configuration() {
    use sigmie::search::{Field, Properties, Search};
    for custom in [false, true] {
        let (client, server) = fixture(Engine::Elasticsearch, &[
            (200, r#"{"hits":{"hits":[{"_id":"first","_source":{}}]}}"#),
            (200, r#"{"hits":{"hits":[{"_id":"second","_source":{}}]}}"#),
        ]);
        let properties = Properties::new([Field::new("title", "text"),
            Field::container("reviews", "nested", Properties::new([Field::new("body", "text")]))]);
        let mut search = Search::new(&properties);
        search.size = 3;
        search.offset(3).query("first");
        let first = if custom {
            search.execute_with(&client, "products", |response| {
                search.format_response(response.raw(), None, response.status())
            }).await.unwrap().unwrap()
        } else {
            search.execute(&client, "products").await.unwrap()
        };
        search.size = 5;
        search.offset(0).query("second");
        search.inner_hits.request(&properties, &["reviews"], 1).unwrap();
        let second = if custom {
            search.execute_with(&client, "products", |response| {
                search.format_response(response.raw(), None, response.status())
            }).await.unwrap().unwrap()
        } else {
            search.execute(&client, "products").await.unwrap()
        };
        assert_eq!(first["hits"][0]["_id"], "first");
        assert_eq!(first["page"], 2);
        assert_eq!(first["per_page"], 3);
        assert_eq!(first["query_strings"], json!(["first"]));
        assert_eq!(second["hits"][0]["_id"], "second");
        assert_eq!(second["page"], 1);
        assert_eq!(second["per_page"], 5);
        assert_eq!(second["query_strings"], json!(["first","second"]));
        let requests = server.join().unwrap();
        assert!(!requests[0].body.contains("inner_hits"));
        assert!(requests[1].body.contains("inner_hits"));
    }
}

#[tokio::test]
async fn configured_async_client_keeps_headers_and_follows_redirects() {
    // HttpAddressedTest::test_async_query_uses_the_configured_client
    // HttpAddressedTest::test_async_query_rejects_when_transport_cannot_start_the_request
    let (endpoint, server) = serve_requests(2, |request| {
        assert!(request.headers.iter().any(|header| header == "x-request-group: reports\r\n"));
        if request.line.contains("/movies/") {
            (307, "Location: /reports/_search\r\n", Vec::new())
        } else {
            assert_eq!(request.line, "POST /reports/_search HTTP/1.1");
            (200, "", br#"{"hits":{"total":3}}"#.to_vec())
        }
    });
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("X-Request-Group", "reports".parse().unwrap());
    let http = reqwest::Client::builder().default_headers(headers).build().unwrap();
    let client = Client::with_http_client(&endpoint, Engine::Elasticsearch, http).unwrap();
    let response = client.search("movies", &json!({})).await.unwrap();
    assert_eq!(response.total().unwrap().value, 3);
    server.join().unwrap();
    assert!(matches!(client.search("movies", &json!({})).await, Err(Error::Transport(_))));
    assert!(matches!(client.search("movies", &json!({})).await, Err(Error::NoLiveNodes)));

    let replies = [(404,""),(404,""),(503,r#"{"error":{"reason":"offline"}}"#),(200,r#"{"hits":{"total":3}}"#)];
    let (client,server) = fixture(Engine::Elasticsearch,&replies);
    let strict = client.clone().with_http_errors(true);
    assert!(!client.index_exists("missing").await.unwrap());
    let missing = strict.index_exists("missing").await.unwrap_err();
    assert!(matches!(missing,Error::Transport(_)));
    assert_eq!(missing.status(),Some(404));
    let unavailable = strict.search("movies",&json!({})).await.unwrap_err();
    assert_eq!(unavailable.status(),Some(503));
    assert!(matches!(unavailable,Error::Transport(_)));
    assert_eq!(strict.search("movies",&json!({})).await.unwrap().total().unwrap().value,3);
    assert_eq!(server.join().unwrap().len(),4);

}

#[tokio::test]
async fn stored_template_search_and_render_preserve_numeric_parameter_names() {
    // HttpAddressedTest::a_template_param_keeps_an_integer_name
    let output = r#"{"hits":{"total":0,"hits":[]},"template_output":{"ok":true}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, output); 4]);
    let script = client.stored_template("saved");
    let named = json!({"10":"ten","query":"hello"});
    script.run("movies", named.clone()).await.unwrap();
    assert_eq!(script.render(named.clone()).await.unwrap(), Some(json!({"ok":true})));
    script.run("movies", json!({"1":"keep"})).await.unwrap();
    script.run("movies", json!({"0":"a","2":"c","query":"q"})).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[1].json(), requests[0].json());
    for (request, supplied) in [
        (&requests[0], named),
        (&requests[2], json!({"1":"keep"})),
        (&requests[3], json!({"0":"a","2":"c","query":"q"})),
    ] {
        let body = request.json();
        assert_eq!(body["id"], "saved");
        assert!(body["params"].is_object());
        for (key, value) in supplied.as_object().unwrap() {
            assert_eq!(body["params"][key], *value);
        }
    }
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
    let history = replaced.to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200,&history),
        (200,r#"{"responses":[{"status":400,"error":{"reason":"bad query"}},{},{},{}]}"#),
        (503,r#"{"error":{"reason":"broken request"}}"#),
    ]);
    let raw = |name| MultiSearchRequest::new(name, json!({"query":{"match_all":{}}}));
    let mut batch = MultiSearch::new();
    batch.custom("custom", [raw("first"), raw("second")], |slices| {
        Ok(Value::Array(slices.iter().map(|slice| slice["took"].clone()).collect()))
    }).raw("products", "plain", json!({"query":{"match_all":{}},"script_fields":[],"runtime_mappings":[{"type":"long"}]}))
        .custom("scalar", [raw("scalar")], |_| Ok(json!("matches")));
    let first = batch.format_response(Engine::Elasticsearch, &original).unwrap();
    let next = batch.format_response(Engine::Elasticsearch, &replaced).unwrap();
    let actual = batch.execute(&client).await.unwrap();
    assert_eq!(first.results[1].1["hits"][0]["_id"], "old");
    assert_eq!(next.results[1].1["hits"][0]["_id"], "new");
    assert_eq!(next.results[1].1["processing_time_ms"], 3);
    for result in [next, actual] {
        assert_eq!(result.results[0].1, json!([1,2]));
        assert_eq!(result.results[2].1, json!("matches"));
        assert_eq!(result.grouped_hits()["custom"], json!([{"_id":"first"},{"_id":"second"}]));
    }
    for raw in [json!({"error":{"reason":"broken request"}}),
        json!({"responses":[{"status":400,"error":{"reason":"bad query"}},{},{},{}]})] {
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
    assert_eq!(requests[0].ndjson()[5]["script_fields"],json!({}));
    assert_eq!(requests[0].ndjson()[5]["runtime_mappings"],json!({"0":{"type":"long"}}));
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

#[test]
fn analyzer_pipelines_reject_conflicting_named_filters() {
    // IndexBuilderTest::exception_on_char_filter_name_collision
    // IndexBuilderTest::exception_on_filter_name_collision
    // IndexAddressedTest::test_analysis_rejects_a_conflicting_char_filter_definition
    // IndexAddressedTest::test_analysis_rejects_a_conflicting_token_filter_definition
    use sigmie::search::analysis::{Analysis, mapping_filter};
    let mut analysis = Analysis::default();
    let mut pipeline = analysis.pipeline("default");
    pipeline.char_filter("bar", mapping_filter(&[("f", "b")])).unwrap();
    assert!(pipeline.char_filter("bar", mapping_filter(&[("a", "c")])).is_err());
    pipeline.token_filter("common_words", json!({"type":"stop","stopwords":["the"]})).unwrap();
    assert!(pipeline.token_filter("common_words", json!({"type":"stop","stopwords":["a"]})).is_err());
    let raw = analysis.to_raw();
    assert_eq!(raw["char_filter"]["bar"]["mappings"], json!(["f => b"]));
    assert_eq!(raw["filter"]["common_words"]["stopwords"], json!(["the"]));
    for (stored, incoming) in [
        (
            json!({"filter":{"common_words":{"type":"stop","stopwords":["the"]}}}),
            json!({"filter":{"common_words":{"type":"stop","stopwords":["a"]}}}),
        ),
        (
            json!({"char_filter":{"symbols":{"type":"mapping","mappings":["& => and"]}}}),
            json!({"char_filter":{"symbols":{"type":"mapping","mappings":["& => plus"]}}}),
        ),
    ] {
        let stored = Analysis::from_raw(stored).unwrap();
        let mut incoming = Analysis::from_raw(incoming).unwrap();
        assert!(incoming.register_field_components(&stored).is_err());
    }
}

#[test]
fn application_index_definition_omits_shard_counts_only_on_serverless() {
    // IndexBuilderTest::index_serverless
    // IndexBuilderTest::serverless_connection_omits_index_shard_replica_settings
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let props = sigmie::search::Properties::default();
    let ordinary = sigmie::SigmieIndex::new(client.clone(), "logs", props.clone()).unwrap();
    let serverless = sigmie::SigmieIndex::new(client.with_serverless(), "logs", props).unwrap();
    let ordinary = ordinary.definition().unwrap();
    let serverless = serverless.definition().unwrap();
    assert_eq!(ordinary.settings()["number_of_shards"], 1);
    assert_eq!(ordinary.settings()["number_of_replicas"], 2);
    assert!(!serverless.settings().contains_key("number_of_shards"));
    assert!(!serverless.settings().contains_key("number_of_replicas"));
    assert_eq!(serverless.mappings(), ordinary.mappings());
}

#[test]
fn application_index_compiles_custom_defaults_and_numeric_named_analyzers() {
    // IndexAddressedTest::test_make_preserves_a_replacement_default_analyzer
    // IndexAddressedTest::test_analyzer_named_for_the_largest_integer_keeps_the_default
    // IndexAddressedTest::test_unprefixed_setting_overrides_the_engine_default
    // IndexBuilderTest::index_meta
    use sigmie::search::{Field, Properties};
    use sigmie::search::analysis::{Analysis, Component};

    let name = i64::MAX.to_string();
    let field_analysis = Analysis::from_raw(json!({"analyzer":{name.clone():{"tokenizer":"keyword"}}})).unwrap();
    let props = Properties::new([Field::new("title", "text").with_analyzer(&name, field_analysis)]);
    let client = Client::new("http://127.0.0.1:1", Engine::OpenSearch).unwrap();
    let mut index = sigmie::SigmieIndex::new(client, "books", props).unwrap();
    index.analysis.analyzer("default", "whole", &[], &[]);
    index.analysis.pipeline("default").tokenizer("whole", json!({"type":"keyword"}))
        .token_filter("words", json!({"type":"lowercase"})).unwrap();
    index.analysis.configure(&json!({"knn":false})).unwrap();
    let definition = index.definition().unwrap();
    let analyzers = &definition.settings()["analysis"]["analyzer"];
    assert_eq!(analyzers["default"]["tokenizer"], "whole");
    assert_eq!(analyzers["default"]["filter"], json!(["words"]));
    assert_eq!(analyzers[&name]["tokenizer"], "keyword");
    assert_eq!(definition.settings()["knn"], false);
    assert!(!definition.settings().contains_key("index.knn"));
    assert_eq!(definition.mappings()["_meta"]["created_by"], "sigmie");
    assert!(definition.mappings()["_meta"]["lib_version"].is_string());
    index.analysis.register(Component::Analyzer, "default", json!({"type":"english"}));
    assert_eq!(index.definition().unwrap().settings()["analysis"]["analyzer"]["default"], json!({"type":"english"}));
}

#[tokio::test]
async fn lazy_restarts_paged_search_skips_analytics_and_surfaces_a_failed_page() {
    use sigmie::search::{MultiSearch, Properties, Search, query::Request};
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200,r#"{"id":"opened"}"#),
        (200,r#"{"hits":{"hits":[{"_id":"first","sort":[1]}]}}"#),
        (200,r#"{"succeeded":true}"#),
        (404,r#"{"error":{"type":"search_context_missing_exception","reason":"PIT expired"}}"#),
    ]);
    let properties = Properties::default();
    let mut search = Search::new(&properties);
    search.after(vec![json!("previous-page")]);
    let mut batch = MultiSearch::new();
    batch.new_analytics("sales","analytics", |_| {}).add("products","hits",search.clone());
    let mut scan = batch.lazy(&client);
    assert_eq!(scan.next_hit().await.unwrap().unwrap().document.id.as_deref(), Some("first"));
    assert!(scan.next_hit().await.unwrap().is_none());
    assert_eq!(search.make_search().unwrap()["search_after"], json!(["previous-page"]));
    let mut raw = Request::new();
    raw.set("pit",json!({"id":"expired"}));
    let mut scan = raw.lazy(&client,"products",1).await.unwrap();
    let error = scan.next_hit().await.unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.reason(), Some("PIT expired"));
    let requests = server.join().unwrap();
    assert!(requests[1].json().get("search_after").is_none());
    assert!(requests[0].line.contains("/products/_pit"));
    assert_eq!(requests[3].json()["pit"]["id"], "expired");
}

#[test]
fn restored_mapping_preserves_scalar_embeddings_and_drops_orphan_combos() {
    // IndexAddressedTest::test_scalar_embeddings_mapping_survives_a_round_trip
    // IndexAddressedTest::test_mapping_ignores_combo_metadata_for_a_missing_parent
    use sigmie::search::Mappings;
    let scalar = Mappings::from_raw(&json!({"properties":{"_embeddings":{"type":"keyword"}}})).unwrap();
    assert_eq!(scalar.to_raw(Engine::Elasticsearch)["properties"]["_embeddings"], json!({"type":"keyword"}));
    let orphan = Mappings::from_raw(&json!({
        "properties":{"title":{"type":"keyword"}},
        "_meta":{"user":"keep","_sigmie_fields":{"version":1,"fields":[
            {"path":"removed.label","combo":{"name":"label","sources":["title"]},"vectors":[]}
        ]}}
    })).unwrap();
    assert_eq!(orphan.properties.field_names(false), ["title"]);
    assert_eq!(orphan.to_raw(Engine::Elasticsearch)["_meta"], json!({"user":"keep"}));
}

#[tokio::test]
async fn resolving_a_managed_alias_keeps_physical_name_and_raw_settings() {
    // IndexAddressedTest::an_aliased_index_from_raw_keeps_the_alias
    // IndexAddressedTest::test_aliased_index_requires_an_alias_in_the_payload
    // IndexAddressedTest::settings_from_raw_keeps_the_pipeline_and_config
    // IndexAddressedTest::test_settings_restore_their_own_raw_payload
    // IndexAddressedTest::a_physical_index_named_01_is_not_the_alias_1
    let aliased = r#"{"01":{"aliases":{"1":{}},"settings":{"index":{"number_of_shards":"3","number_of_replicas":"0","default_pipeline":"ingest","refresh_interval":"30s","max_ngram_diff":"3"}},"mappings":{"properties":{"title":{"type":"text"}}}}}"#;
    let physical = r#"{"01":{"aliases":{},"settings":{},"mappings":{}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, aliased), (200, physical)]);
    let index = client.managed_index("1").await.unwrap().unwrap();
    assert_eq!(index.alias(), "1");
    assert_eq!(index.metadata().name, "01");
    let definition = index.metadata().definition().unwrap();
    assert_eq!(definition.settings(), &json!({
        "number_of_shards":3,"number_of_replicas":0,"default_pipeline":"ingest",
        "refresh_interval":"30s","max_ngram_diff":"3",
    }).as_object().unwrap().clone());
    let zero = sigmie::engine::IndexDefinition::new(&json!({"index":{"default_pipeline":"0"}}), &json!({})).unwrap();
    assert_eq!(zero.settings()["default_pipeline"], "0");
    assert!(matches!(client.managed_index("01").await, Err(Error::Lifecycle(_))));
    assert_eq!(server.join().unwrap().iter().map(|request| request.line.as_str()).collect::<Vec<_>>(),
        ["GET /1 HTTP/1.1", "GET /01 HTTP/1.1"]);
}

#[tokio::test]
async fn raw_query_wire_retains_numeric_sort_and_lists_and_direct_search_reports_the_error() {
    use sigmie::search::{Properties, Search, query::{Request, raw}};
    let clauses = raw(r#"{"bool":{"filter":[{"term":{"status":"open"}}]}}"#).unwrap();
    assert_eq!(clauses["bool"]["filter"],json!([{"term":{"status":"open"}}]));
    assert_eq!(raw("false").unwrap(),json!(["false"]));
    let retriever = json!({"standard":{"query":{"match_all":{}}}});
    let mut request = Request::new();
    request.set("retriever",retriever.clone());
    let body = request.to_raw();
    assert_eq!(body["retriever"],retriever);
    assert!(body.get("query").is_none() && body.get("sort").is_none());

    let (client,server) = fixture(Engine::Elasticsearch,&[
        (200,r#"{"responses":[{"hits":{"hits":[]}}]}"#),
        (404,r#"{"error":{"type":"index_not_found_exception","reason":"missing index"}}"#),
    ]);
    let props = Properties::default();
    let mut batch = sigmie::search::MultiSearch::new();
    batch.raw("products","raw",json!({"query":{"match_all":{}},"sort":[{"0":"desc"}]}));
    batch.execute(&client).await.unwrap();
    let error = Search::new(&props).execute(&client,"missing").await.unwrap_err();
    assert_eq!(error.status(),Some(404));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].ndjson()[1],json!({"query":{"match_all":{}},"sort":[{"0":"desc"}]}));
    assert_eq!(requests[1].line,"POST /missing/_search HTTP/1.1");
}

#[test]
fn application_index_snapshots_keep_analysis_mapping_and_synonym_stages() {
    // IndexAddressedTest::test_made_index_owns_its_mapping_properties
    // IndexAddressedTest::making_another_index_does_not_change_the_first_indexes_analysis
    // IndexAddressedTest::search_synonyms_follow_lowercase_and_folding
    // IndexAddressedTest::test_search_synonyms_reject_a_builtin_default_analyzer
    use sigmie::search::analysis::{Component, Synonym};
    use sigmie::search::{Field, Mappings, Properties};

    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let mut index = sigmie::SigmieIndex::new(client, "books",
        Properties::new([Field::new("isbn", "keyword")])).unwrap();
    index.analysis.analyzer("default", "standard", &[], &[]);
    index.analysis.pipeline("default").token_filter("lower", json!({"type":"lowercase"})).unwrap();
    let first = index.definition().unwrap();
    let mut view = Mappings::from_raw(first.mappings()).unwrap();
    view.properties.remove("isbn");
    assert!(view.properties.field_names(false).is_empty());
    index.analysis.pipeline("default").token_filter("fold", json!({"type":"asciifolding"})).unwrap();
    index.analysis.search_synonyms(&[Synonym::Equivalent(&["ipod", "i pod"])]);
    let second = index.definition().unwrap();
    let analyzers = &second.settings()["analysis"]["analyzer"];
    assert_eq!(analyzers["default"]["filter"], json!(["lower","fold"]));
    assert_eq!(analyzers["default_with_synonyms"]["filter"], json!(["lower","fold","search_synonyms"]));
    assert_eq!(first.settings()["analysis"]["analyzer"]["default"]["filter"], json!(["lower"]));
    assert!(second.mappings()["properties"]["isbn"].is_object());

    index.analysis.register(Component::Analyzer, "default", json!({"type":"keyword"}));
    assert_eq!(index.definition().unwrap_err().to_string(), "Search synonyms require a custom default analyzer.");
}

#[test]
fn restored_mapping_fields_resolve_explicit_builtin_names_and_nested_analyzers() {
    // IndexAddressedTest::test_index_restore_resolves_an_explicit_analyzer_named_standard_or_simple
    // IndexAddressedTest::test_nested_field_analyzers_are_exposed_by_the_mapping
    use sigmie::search::Mappings;
    use sigmie::search::analysis::Component;
    let mapping = Mappings::from_raw(&json!({
        "settings":{"index":{"analysis":{"analyzer":{
            "standard":{"type":"keyword"},
            "simple":{"type":"whitespace"},
            "book_title":{"tokenizer":"standard","filter":["lowercase"]}
        }}}},
        "mappings":{"properties":{
            "exact":{"type":"text","analyzer":"standard"},
            "words":{"type":"text","analyzer":"simple"},
            "book":{"properties":{"title":{"type":"text","analyzer":"book_title"}}}
        }}
    })).unwrap();
    for (field, name, key, value) in [
        ("exact","standard","type","keyword"),
        ("words","simple","type","whitespace"),
        ("book.title","book_title","tokenizer","standard"),
    ] {
        let field = mapping.properties.resolve(field).unwrap().0;
        assert_eq!(field.to_raw()["analyzer"], name);
        assert_eq!(mapping.analysis.component(Component::Analyzer,name).unwrap()[key], value);
    }
}

#[tokio::test]
async fn reused_collapsed_scans_keep_the_score_floor_in_both_modes() {
    use sigmie::{search::{Field, MultiSearch, Properties, Search}, semantic::{SemanticField, SemanticInput, SemanticQuery, SemanticSearch, VectorField}};
    let page = r#"{"hits":{"hits":[{"_id":"policy","_source":{"title":"Returns"}}]}}"#;
    let (client,server) = fixture(Engine::Elasticsearch, &[
        (200,r#"{"id":"vector"}"#),(200,r#"{"hits":{"hits":[]}}"#),(200,r#"{"succeeded":true}"#),
        (200,r#"{"id":"lexical"}"#),(200,r#"{"hits":{"hits":[]}}"#),(200,r#"{"succeeded":true}"#),
    ]);
    let props = Properties::new([Field::new("title","text"),Field::new("group","keyword")]);
    let mut search = Search::new(&props);
    search.query("return policy").unique_by("group",2);
    search.min_score = 0.5;
    let fields = [SemanticField::new("title",[VectorField::accuracy(3,2).unwrap()])];
    let inputs = [SemanticQuery::new(SemanticInput::Vector(vec![1.,0.]))];
    let semantic = SemanticSearch {enabled:true,..Default::default()};
    let prepared = semantic.prepare_search(&search,&fields,&inputs,&Default::default(),&mut Default::default()).await.unwrap();
    let mut scan = prepared.lazy(&client,"articles",2).await.unwrap();
    assert!(scan.next_hit().await.unwrap().is_none());
    let mut scan = search.lazy(&client,"articles",2).await.unwrap();
    assert!(scan.next_hit().await.unwrap().is_none());
    let actual = server.join().unwrap();
    for request in [&actual[1], &actual[4]] {
        assert_eq!(request.json()["query"]["function_score"]["min_score"],0.5);
        assert!(request.json()["collapse"].is_object());
    }
    let raw = json!({"responses":[serde_json::from_str::<Value>(page).unwrap()]});
    let mut batch = MultiSearch::new();
    batch.semantic("articles","semantic",prepared);
    let response = batch.format_response(Engine::Elasticsearch,&raw).unwrap();
    assert_eq!(response.results[0].1["semantic"],true);
    assert_eq!(response.hits()[0]["_id"],"policy");
}

#[tokio::test]
async fn ingest_pipeline_sends_a_zero_description() {
    let (client,server) = fixture(Engine::Elasticsearch,&[(200,r#"{"acknowledged":true}"#)]);
    let value = json!({"input":["Star Trek","ST"],"weight":8,"contexts":{"genre":["sci-fi"]}});
    let processor = json!({"set":{"field":"suggest","value":value}});
    client.put_ingest_pipeline("products",&json!({"description":"0","processors":[processor]})).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].json()["description"],"0");
    assert_eq!(requests[0].json()["processors"][0]["set"]["value"],value);
}

#[tokio::test]
async fn synchronous_update_rejects_an_alias_reassigned_after_cutover() {
    // IndexAddressedTest::test_sync_update_detects_a_later_alias_cutover
    // IndexUpdateTest::test_lifecycle_sync_update_rejects_a_superseded_destination
    let mut owner = String::new();
    let mut destination = String::new();
    let mut promoted = false;
    let (endpoint, server) = serve_requests(15, move |request| {
        let mut words = request.line.split_whitespace();
        let method = words.next().unwrap();
        let path = words.next().unwrap().split('?').next().unwrap();
        let ack = json!({"acknowledged":true,"shards_acknowledged":true});
        let body = match (method, path) {
            ("GET", "/movies") if promoted => json!({"other":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}),
            ("GET", "/source") if promoted => json!({"source":{"aliases":{"survivor":{}}}}),
            ("GET", "/movies" | "/source") => {
                let mut aliases = json!({"movies":{}});
                if !owner.is_empty() {
                    aliases[&owner] = json!({"is_hidden":true});
                }
                json!({"source":{"aliases":aliases,"settings":{},"mappings":{}}})
            }
            ("GET", "/_alias/movies") => json!({"source":{"aliases":{"movies":{}}}}),
            ("PUT", path) if path.starts_with("/movies_") && !path.ends_with("/_settings") => {
                destination = path[1..].into();
                ack
            }
            ("POST", "/_aliases") if owner.is_empty() => {
                owner = request.json()["actions"][0]["add"]["alias"].as_str().unwrap().into();
                ack
            }
            ("GET", path) if path == format!("/{destination}/_settings") => {
                json!({destination.clone():{"settings":{}}})
            }
            ("PUT", path) if path.ends_with("/_settings") || path.ends_with("/_block/write") => ack,
            ("POST", "/source/_refresh") => json!({"_shards":{"failed":0}}),
            ("POST", "/_reindex") => json!({"failures":[],"timed_out":false}),
            ("POST", "/_aliases") => {
                assert_eq!(request.json()["actions"][3]["add"]["index"], destination);
                promoted = true;
                ack
            }
            _ => panic!("unexpected wire request {}", request.line),
        };
        (200, "", body.to_string().into_bytes())
    });
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let mut index = client.managed_index("movies").await.unwrap().unwrap();
    let definition = sigmie::engine::IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
    let error = index.update(&definition).await.err().unwrap();
    assert!(error.to_string().contains("alias 'movies' no longer points to"), "{error}");
    assert!(server.join().unwrap().iter().all(|request| !request.line.starts_with("DELETE ")));
}

#[tokio::test]
async fn rebuild_resume_excludes_the_live_destination_from_retirement() {
    // IndexAddressedTest::test_rebuild_finish_never_deletes_the_destination_from_a_retirement_list
    let name = "movies_20241103015959000000";
    let pending = pending_rebuild(&[name]);
    let live = json!({name:{"aliases":{"movies":{}},"mappings":{},"settings":{}}}).to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &pending), (200, &live), (200, &live)]);
    let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
    let finished = rebuild.finish(0).await.unwrap();
    assert_eq!(finished.metadata().name, name);
    assert_eq!(server.join().unwrap().iter().map(|request| request.line.as_str()).skip(1).collect::<Vec<_>>(),
        ["GET /_alias/movies HTTP/1.1", "GET /movies HTTP/1.1"]);
}

#[tokio::test]
async fn slower_rebuild_remains_pending_if_a_newer_generation_has_taken_the_alias() {
    // IndexAddressedTest::a_slower_rebuild_leaves_its_index_behind
    let pending = pending_rebuild(&["old"]);
    let other = r#"{"fast":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, &pending), (200, other), (200, other), (200, &pending),
    ]);
    let slow = client.rebuilding("movies").await.unwrap().unwrap();
    assert!(slow.finish(1).await.err().unwrap().to_string().contains("changed before cutover"));
    assert_eq!(client.rebuilding("movies").await.unwrap().unwrap().name(), slow.name());
    assert!(server.join().unwrap().iter().all(|request| request.line.starts_with("GET ")));
}

#[test]
fn application_index_merges_each_mapping_metadata_update() {
    // IndexBuilderTest::custom_meta_multiple_calls
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let index = sigmie::SigmieIndex::new(client, "books", sigmie::search::Properties::default()).unwrap()
        .with_metadata(json!({"department":"engineering"}).as_object().unwrap().clone())
        .with_metadata(json!({"version":"2.0"}).as_object().unwrap().clone())
        .with_metadata(json!({"custom_field":"custom_value"}).as_object().unwrap().clone());
    let definition = index.definition().unwrap();
    let metadata = &definition.mappings()["_meta"];
    assert_eq!(metadata["department"], "engineering");
    assert_eq!(metadata["version"], "2.0");
    assert_eq!(metadata["custom_field"], "custom_value");
    assert_eq!(metadata["created_by"], "sigmie");
    assert!(metadata["lib_version"].is_string());
    assert!(metadata["language"].is_string());
}

#[test]
fn explicit_language_components_preserve_named_index_configuration() {
    // IndexAddressedTest::test_language_selection_preserves_the_index_definition
    // IndexAddressedTest::test_language_builder_accepts_an_alias_after_language_selection
    // IndexAddressedTest::test_language_selection_uses_its_configured_tokenizer
    // IndexAddressedTest::language_keeps_the_serverless_flag
    use sigmie::search::analysis::Synonym;
    use sigmie::search::{Field, Properties};

    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap().with_serverless();
    let mut index = sigmie::SigmieIndex::new(client, "articles",
        Properties::new([Field::new("isbn", "keyword")])).unwrap()
        .with_metadata(json!({"edition":2}).as_object().unwrap().clone());
    index.shards = 4;
    index.replicas = 3;
    index.analysis.analyzer("default", "standard", &[], &[]);
    index.analysis.pipeline("default").token_filter("fold", json!({"type":"lowercase"})).unwrap();
    index.analysis.configure(&json!({"refresh_interval":"30s"})).unwrap();
    index.analysis.search_synonyms(&[Synonym::Rule("book, volume")]);
    let first = index.definition().unwrap();
    index.analysis.pipeline("default")
        .tokenizer("whole_title", json!({"type":"keyword"}))
        .token_filter("english_stemmer", json!({"type":"stemmer","language":"english"})).unwrap();
    let second = index.definition().unwrap();
    assert_eq!(index.name(), "articles");
    assert_eq!(index.properties().field_names(false), ["isbn"]);
    assert_eq!(first.mappings(), second.mappings());
    assert_eq!(second.mappings()["_meta"]["edition"], 2);
    assert_eq!(second.settings()["refresh_interval"], "30s");
    for definition in [&first, &second] {
        assert!(!definition.settings().contains_key("number_of_shards"));
        assert!(!definition.settings().contains_key("number_of_replicas"));
    }
    let raw = &second.settings()["analysis"];
    assert_eq!(raw["analyzer"]["default"]["tokenizer"], "whole_title");
    assert_eq!(raw["tokenizer"]["whole_title"], json!({"type":"keyword"}));
    assert_eq!(raw["analyzer"]["default"]["filter"], json!(["fold","english_stemmer"]));
    assert!(raw["analyzer"]["default_with_synonyms"].is_object());
}

#[test]
fn application_index_rejects_a_pipeline_on_a_builtin_default_analyzer() {
    // IndexAddressedTest::test_configuring_a_builtin_default_analyzer_pipeline_fails
    use sigmie::search::{Properties, analysis::Component};
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let mut index = sigmie::SigmieIndex::new(client, "books", Properties::default()).unwrap();
    index.analysis.register(Component::Analyzer, "default", json!({"type":"standard"}));
    assert!(index.definition().is_ok());
    index.analysis.pipeline("default").tokenizer("whole", json!({"type":"keyword"}));
    assert_eq!(index.definition().unwrap_err().to_string(),
        "The default analyzer must be custom to configure its pipeline.");
}

#[tokio::test]
async fn packed_update_retains_task_identity_and_hits_poll_limit() {
    // IndexUpdateTest::index_update_task_pack_unpack_and_timeout_paths_after_elasticsearch_hit
    let live = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[
        (200, r#"{"completed":false}"#), (200, live), (200, r#"{"completed":false}"#),
    ]);
    let mut originally = packed_update();
    originally["requested_replicas"] = json!(2);
    let original = sigmie::engine::IndexUpdateTask::unpack(client.clone(), &originally).unwrap();
    let packed = original.pack();
    for field in ["source","dest","old_alias","new_alias","requested_replicas","task"] {
        assert_eq!(packed[field], originally[field]);
    }
    let restored = sigmie::engine::IndexUpdateTask::unpack(client, &packed).unwrap();
    assert!(!restored.is_completed().await.unwrap());
    let error = restored.wait_and_finish(1).await.err().unwrap();
    assert!(error.to_string().contains("still running after 1 polls"));
    assert!(server.join().unwrap().iter().all(|request| request.line.starts_with("GET ")));
}

#[test]
fn compiled_field_analyzers_keep_their_own_stages_and_paths() {
    // IndexAddressedTest::a_field_analyzer_keeps_only_its_own_filters
    // IndexAddressedTest::a_dotted_field_path_keeps_its_own_analyzer
    // IndexAddressedTest::a_subfield_analyzer_keeps_its_parent_path
    use sigmie::search::analysis::Analysis;
    use sigmie::search::{Field, Properties, Search};

    fn custom(field: &str, name: &str, filter: &str, kind: &str) -> Field {
        let analysis = Analysis::from_raw(json!({
            "analyzer":{name:{"tokenizer":"standard","filter":[filter]}},
            "filter":{filter:{"type":kind}}
        })).unwrap();
        Field::new(field, "text").with_analyzer(name, analysis)
    }
    let properties = Properties::new([
        Field::container("author", "object", Properties::new([
            custom("bio", "author%2Ebio_field_analyzer", "bio_lower", "lowercase"),
        ])),
        custom("author_bio", "author_bio_field_analyzer", "bio_upper", "uppercase"),
        Field::new("title", "text").with_subfield(
            custom("exact", "title%2Eexact_field_analyzer", "title_exact_lower", "lowercase")),
        Field::new("headline", "text").with_subfield(
            custom("exact", "headline%2Eexact_field_analyzer", "headline_exact_upper", "uppercase")),
    ]);
    let mut analysis = Analysis::default();
    analysis.analyzer("default", "standard", &[], &["index_lower", "index_stop"]);
    let body = analysis.try_index_body(&properties, 1, 0).unwrap();
    let analyzers = &body["settings"]["analysis"]["analyzer"];
    assert_eq!(analyzers["default"]["filter"], json!(["index_lower","index_stop"]));
    for (path, name, filter) in [
        ("author.bio", "author%2Ebio_field_analyzer", "bio_lower"),
        ("author_bio", "author_bio_field_analyzer", "bio_upper"),
        ("title.exact", "title%2Eexact_field_analyzer", "title_exact_lower"),
        ("headline.exact", "headline%2Eexact_field_analyzer", "headline_exact_upper"),
    ] {
        let field = properties.resolve(path).unwrap().0;
        assert_eq!(field.to_raw()["analyzer"], name);
        assert_eq!(analyzers[name]["filter"], json!([filter]));
        let mut search = Search::new(&properties);
        let request = search.scoped_query("x", 1.0, Some(vec![path.into()]))
            .make_search().unwrap().to_string();
        assert!(request.contains(&format!("\"{path}\"")), "{request}");
        assert!(request.contains(&format!("\"{name}\"")), "{request}");
    }
}

#[tokio::test]
async fn semantic_facets_keep_the_main_requests_nested_hit_names() {
    use sigmie::search::{Field,Properties,Search};
    use sigmie::semantic::{SemanticField,SemanticInput,SemanticQuery,SemanticSearch,VectorField};
    use std::collections::HashMap;
    let props=Properties::new([Field::new("title","text"),Field::raw("reviews",json!({"type":"nested","properties":{"tag":{"type":"keyword"}}}))]);
    let mut search=Search::new(&props);
    search.query("shoe");
    search.filters="reviews:{ tag:'a' }".into();
    search.inner_hits.request(&props,&["reviews"],100).unwrap();
    search.facets="reviews.tag".into();
    search.selection="reviews.tag:'a'".into();
    let fields=[SemanticField::new("title",[VectorField::accuracy(1,128).unwrap()])];
    let inputs=[SemanticQuery::new(SemanticInput::Vector(vec![0.1;128]))];
    let prepared=SemanticSearch::default().prepare_search(&search,&fields,&inputs,&HashMap::new(),&mut HashMap::new()).await.unwrap();
    fn names(value:&Value,rows:&mut serde_json::Map<String,Value>) {
        if let Some(name)=value.pointer("/inner_hits/name").and_then(Value::as_str) {
            rows.insert(name.to_owned(),json!({"hits":{"total":{"value":0},"hits":[]}}));
        }
        if let Some(fields)=value.as_object(){for child in fields.values(){names(child,rows);}}
        if let Some(items)=value.as_array(){for child in items{names(child,rows);}}
    }
    let mut members=serde_json::Map::new();
    names(prepared.body(),&mut members);
    assert!(!members.is_empty());
    let response=json!({"responses":[{"status":200,"hits":{"total":{"value":1},"hits":[{"_id":"1","_source":{},"inner_hits":members}]}},{"status":200,"aggregations":{}}]}).to_string();
    let (client,server)=fixture(Engine::Elasticsearch,&[(200,&response)]);
    let result=prepared.execute(&client,"books").await.unwrap();
    let requests=server.join().unwrap();
    let lines=requests[0].ndjson();
    assert_eq!(lines.len(),4);
    assert_eq!(lines[1],*prepared.body());
    assert!(result["hits"][0].get("inner_hits").is_none());
}
