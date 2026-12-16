use std::io::Write;
use std::net::TcpListener;
use std::thread;

use flate2::{Compression, write::GzEncoder};
use serde_json::json;
use sigmie::engine::{Client, Engine, Error, MultiSearchRequest, Refresh};

use crate::loopback::{Request, fixture, fixture_with_headers, read_request, serve, serve_requests};

#[test]
fn debug_handles_omit_credentials_and_request_data() {
    let client = Client::new("http://private-engine.invalid/private-path", Engine::Elasticsearch)
        .unwrap()
        .with_api_key("private-api-key")
        .unwrap();
    let app = sigmie::Sigmie::new(client);
    let index = app.index("products", Default::default()).unwrap();
    let search = index.search("private-search-text").filter("private-filter");
    let collection = index.collect();
    let debug = format!("{app:?} {index:?} {collection:?} {search:?}");
    for private in [
        "private-engine",
        "private-path",
        "private-api-key",
        "private-search-text",
        "private-filter",
    ] {
        assert!(!debug.contains(private));
    }
    assert!(debug.contains("Elasticsearch") && debug.contains("products"));
}

#[tokio::test]
async fn request_customizer_receives_final_json_and_ndjson_before_dispatch() {
    let responses = [
        (200, r#"{"deleted":1,"failures":[]}"#),
        (
            200,
            r#"{"items":[{"create":{"status":201,"_id":"1","_index":"movies"}}]}"#,
        ),
    ];
    let (client, server) = fixture(Engine::Elasticsearch, &responses);
    let client = client
        .with_bearer_token("local-test-token")
        .unwrap()
        .with_request_customizer(|request| {
            assert_eq!(request.method(), reqwest::Method::POST);
            assert_eq!(request.headers()["authorization"], "Bearer local-test-token");
            let body = request.body().and_then(reqwest::Body::as_bytes).unwrap();
            match request.url().path() {
                "/movies/_delete_by_query" => {
                    assert_eq!(request.url().query(), Some("refresh=true"));
                    assert_eq!(request.headers()["content-type"], "application/json");
                    assert_eq!(body, br#"{"query":{"term":{"year":2000}}}"#);
                }
                "/movies/_bulk" => {
                    assert_eq!(request.url().query(), Some("refresh=wait_for&require_alias=true"));
                    assert_eq!(request.headers()["content-type"], "application/x-ndjson");
                    assert_eq!(body, b"{\"create\":{\"_id\":\"1\"}}\n{\"title\":\"Alien\"}\n");
                }
                path => panic!("unexpected path {path}"),
            }
            request.url_mut().query_pairs_mut().append_pair("proof", "signed=+");
            request
                .headers_mut()
                .insert("x-request-proof", "signed".parse().unwrap());
            Ok(())
        });
    client
        .clone()
        .delete_by_query("movies", &json!({"term":{"year":2000}}), Refresh::Immediate)
        .await
        .unwrap();
    let doc = sigmie::engine::Document::new(json!({"title":"Alien"})).with_id("1");
    client
        .collection("movies")
        .with_refresh(Refresh::WaitFor)
        .require_alias()
        .add(doc)
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].line,
        "POST /movies/_delete_by_query?refresh=true&proof=signed%3D%2B HTTP/1.1"
    );
    assert_eq!(
        requests[1].line,
        "POST /movies/_bulk?refresh=wait_for&require_alias=true&proof=signed%3D%2B HTTP/1.1"
    );
    assert!(requests.iter().all(|request| {
        request
            .headers
            .iter()
            .any(|header| header == "x-request-proof: signed\r\n")
    }));
    assert_eq!(
        requests[1].ndjson(),
        [json!({"create":{"_id":"1"}}), json!({"title":"Alien"})]
    );
}

#[tokio::test]
async fn request_customizer_errors_prevent_dispatch_without_retiring_the_node() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (client, server) = fixture(Engine::Elasticsearch, &[(200, r#"{"node":"online"}"#)]);
    let first = AtomicBool::new(true);
    let client = client.with_request_customizer(move |_| {
        if first.swap(false, Ordering::Relaxed) {
            return Err(Error::Validation("signing credentials unavailable".into()));
        }
        Ok(())
    });
    assert!(matches!(
        client.info().await,
        Err(Error::Validation(message)) if message == "signing credentials unavailable"
    ));
    assert_eq!(client.info().await.unwrap()["node"], "online");
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn signed_errors_redact_headers_query_parameters_and_reflected_credentials() {
    const AUTHORIZATION: &str = "AWS4-HMAC-SHA256 Credential=local-access-id/20261202/test/es/aws4_request, SignedHeaders=host, Signature=local-signature";
    let error = json!({
        "type":"security_exception",
        "reason":"rejected local-access-id and local-signature",
        "proof":["unsafe+token","unsafe%2Btoken","local-session-token"],
    });
    let rejected = json!({"error":error,"status":403}).to_string();
    let bulk = json!({"items":[{"create":{"_id":"1","status":403,"error":error}}]}).to_string();
    let (client, server) = fixture(Engine::OpenSearch, &[(403, &rejected), (200, &bulk)]);
    let client = client.with_request_customizer(|request| {
        request
            .headers_mut()
            .insert("authorization", AUTHORIZATION.parse().unwrap());
        request
            .headers_mut()
            .insert("x-amz-security-token", "local-session-token".parse().unwrap());
        request
            .url_mut()
            .query_pairs_mut()
            .append_pair("custom-token", "unsafe+token");
        Ok(())
    });
    let error = client.search("movies", &json!({"size":1})).await.unwrap_err();
    let doc = sigmie::engine::Document::new(json!({"title":"Alien"})).with_id("1");
    let bulk_error = client.collection("movies").add(doc).await.unwrap_err();
    for error in [&error, &bulk_error] {
        assert_eq!(error.status(), Some(403));
        assert_eq!(error.kind(), Some("security_exception"));
        assert_eq!(error.reason(), Some("rejected [redacted] and [redacted]"));
        let diagnostics = format!("{error:?}");
        for value in [
            "local-access-id",
            "local-signature",
            "unsafe+token",
            "unsafe%2Btoken",
            "local-session-token",
        ] {
            assert!(!diagnostics.contains(value));
        }
    }
    let Error::Engine(error) = error else {
        panic!("expected an engine error");
    };
    assert!(error.response_body.is_none());
    let request = error.request.unwrap();
    assert!(request.uri.ends_with("/movies/_search"));
    assert_eq!(request.body, Some(json!({"size":1})));
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn request_customizer_rejects_an_initialized_client_before_dispatch() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let endpoint = socket.local_addr().unwrap().to_string();
    let client = Client::with_http_client(&endpoint, Engine::Elasticsearch, reqwest::Client::new())
        .unwrap()
        .with_request_customizer(|_| panic!("an unverified client must not run the signing callback"));
    assert!(matches!(
        client.search("movies", &json!({})).await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test]
async fn signed_builder_disables_redirects_even_when_the_builder_opts_in() {
    let (endpoint, server) = serve_requests(1, |request| {
        assert_eq!(request.line, "POST /movies/_search HTTP/1.1");
        assert!(
            request
                .headers
                .iter()
                .any(|header| header == "x-amz-security-token: local-session-token\r\n")
        );
        assert!(
            request
                .headers
                .iter()
                .any(|header| header == "x-request-group: reports\r\n")
        );
        (307, "Location: /reports/_search\r\n", Vec::new())
    });
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("X-Request-Group", "reports".parse().unwrap());
    let builder = reqwest::Client::builder()
        .default_headers(headers)
        .redirect(reqwest::redirect::Policy::limited(10));
    let client = Client::with_http_builder([endpoint.as_str()], Engine::Elasticsearch, builder)
        .unwrap()
        .with_request_customizer(|request| {
            request
                .headers_mut()
                .insert("x-amz-security-token", "local-session-token".parse().unwrap());
            Ok(())
        });
    let error = client.search("movies", &json!({})).await.unwrap_err();
    assert_eq!(error.status(), Some(307));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn signed_error_keeps_native_kind_with_an_ordinary_request_header() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            404,
            r#"{"error":{"type":"index_not_found_exception","reason":"index is missing"}}"#,
        )],
    );
    let client = client.with_request_customizer(|request| {
        request
            .headers_mut()
            .insert("x-request-group", "index".parse().unwrap());
        Ok(())
    });
    let error = client.search("movies", &json!({})).await.unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.kind(), Some("index_not_found_exception"));
    assert_eq!(error.reason(), Some("index is missing"));
    server.join().unwrap();
}

#[tokio::test]
async fn strict_http_errors_keep_redacted_request_and_response_details() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (
                404,
                r#"{"error":{"type":"index_not_found_exception","reason":"Missing movies"}}"#,
            ),
            (
                403,
                concat!(
                    r#"{"error":{"reason":"Rejected local-session-token and local%2Bproof","detail":"opaque\u0022value"}"#,
                    r#", "value":18446744073709551616}"#,
                ),
            ),
        ],
    );
    let strict = client.with_http_errors(true);
    let error = strict.search("movies", &json!({"size":1})).await.unwrap_err();
    assert_eq!(error.status(), Some(404));
    let Error::Transport(error) = error else {
        panic!("expected an HTTP status error");
    };
    let request = error.request.unwrap();
    assert!(request.uri.ends_with("/movies/_search"));
    assert_eq!(request.method, "POST");
    assert_eq!(request.body, Some(json!({"size":1})));
    assert_eq!(
        error.response_body.as_deref(),
        Some(r#"{"error":{"type":"index_not_found_exception","reason":"Missing movies"}}"#)
    );

    let signed = strict.with_request_customizer(|request| {
        request
            .headers_mut()
            .insert("x-amz-security-token", "local-session-token".parse().unwrap());
        let mut proof = reqwest::header::HeaderValue::from_static("opaque\"value");
        proof.set_sensitive(true);
        request.headers_mut().insert("x-private-proof", proof);
        request
            .url_mut()
            .query_pairs_mut()
            .append_pair("signature", "local+proof");
        Ok(())
    });
    let error = signed.search("movies", &json!({"size":1})).await.unwrap_err();
    assert_eq!(error.status(), Some(403));
    let diagnostics = format!("{error:?}");
    assert!(!diagnostics.contains("local-session-token"));
    assert!(!diagnostics.contains("local%2Bproof"));
    assert!(!diagnostics.contains("opaque"));
    assert!(!diagnostics.contains("signature="));
    let Error::Transport(error) = error else {
        panic!("expected an HTTP status error");
    };
    assert!(error.request.unwrap().uri.ends_with("/movies/_search"));
    assert_eq!(
        error.response_body.as_deref(),
        Some(concat!(
            r#"{"error":{"reason":"Rejected [redacted] and [redacted]","detail":"[redacted]"}"#,
            r#", "value":18446744073709551616}"#,
        ))
    );
    server.join().unwrap();
}

#[tokio::test]
async fn patch_snapshot_errors_use_signed_request_diagnostics() {
    use sigmie::{
        engine::Document,
        search::{Field, Properties},
        semantic::{FieldKind, SemanticField},
    };

    let reply = json!({"docs":[{"_id":"1","status":403,"error":{
        "type":"security_exception", "reason":"rejected local-patch-signature"
    }}]})
    .to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &reply)]);
    let client = client.with_request_customizer(|request| {
        request
            .url_mut()
            .query_pairs_mut()
            .append_pair("signature", "local-patch-signature");
        Ok(())
    });
    let mut field = SemanticField::new("label", []);
    field.kind = FieldKind::Combo(vec!["title".into()]);
    let error = client
        .collection("movies")
        .with_properties(Properties::new([Field::new("title", "keyword")]))
        .with_semantic_fields([field])
        .merge(&[Document::new(json!({"title":"Matrix"})).with_id("1")])
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(403));
    assert_eq!(error.kind(), Some("security_exception"));
    assert_eq!(error.reason(), Some("rejected [redacted]"));
    assert!(!format!("{error:?}").contains("local-patch-signature"));
    let Error::Engine(error) = error else {
        panic!("expected an engine error");
    };
    let request = error.request.unwrap();
    assert!(request.uri.ends_with("/movies/_mget"));
    assert_eq!(request.body, Some(json!({"ids":["1"]})));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn node_rotation_shares_health_across_clones_and_keeps_http_errors_live() {
    let (first, a) = serve(vec![(503, "", b"{}".to_vec()), (200, "", br#"{"node":"a"}"#.to_vec())]);
    let (second, b) = serve(vec![(200, "", br#"{"node":"b"}"#.to_vec())]);
    let offline = tokio::net::TcpSocket::new_v4().unwrap();
    offline.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let settings = format!(
        "{}, {}/Elastic, {}",
        offline.local_addr().unwrap(),
        first.replace("http:", "HTTP:"),
        second
    );
    let client = Client::from_hosts(settings.split(','), Engine::Elasticsearch).unwrap();
    assert!(matches!(client.info().await, Err(Error::Transport(cause)) if cause.is_connect()));
    assert!(!client.clone().is_connected().await);
    assert_eq!(client.info().await.unwrap()["node"], "b");
    assert_eq!(client.clone().info().await.unwrap()["node"], "a");
    assert!(
        a.join()
            .unwrap()
            .iter()
            .all(|request| request.line == "GET /Elastic/ HTTP/1.1")
    );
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
async fn a_client_clone_reuses_a_recovered_node_without_replaying_the_failed_write() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let client = Client::new(&socket.local_addr().unwrap().to_string(), Engine::Elasticsearch).unwrap();
    let reader = client.clone();
    let failed = client.put_index("catalog", &json!({})).await.unwrap_err();
    assert!(matches!(failed, Error::Transport(cause) if cause.is_connect()));
    assert!(matches!(reader.info().await, Err(Error::NoLiveNodes)));

    let listener = socket.listen(8).unwrap().into_std().unwrap();
    listener.set_nonblocking(false).unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .unwrap();
        request.line
    });
    assert_eq!(reader.info().await.unwrap(), json!({}));
    assert_eq!(server.join().unwrap(), "GET / HTTP/1.1");
}

#[tokio::test]
async fn interrupted_response_body_keeps_the_node_available() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(&listener.local_addr().unwrap().to_string(), Engine::Elasticsearch).unwrap();
    let server = thread::spawn(move || {
        for body in ["{", "{}"] {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{body}"
            )
            .unwrap();
        }
    });
    assert!(matches!(client.info().await, Err(Error::Transport(cause)) if !cause.is_connect()));
    assert!(client.is_connected().await);
    server.join().unwrap();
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
    assert_eq!(result.hits().unwrap()[0].document.id.as_deref(), Some("one"));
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
async fn test_an_unfollowed_redirect_is_a_failed_request() {
    // HttpAddressedTest::test_an_unfollowed_redirect_is_a_failed_request
    let (client, server) = fixture_with_headers(Engine::Elasticsearch, vec![(307, "Location: /other\r\n", Vec::new())]);
    let error = client.search("movies", &json!({})).await.unwrap_err();
    assert_eq!(error.status(), Some(307));
    assert_eq!(server.join().unwrap()[0].line, "POST /movies/_search HTTP/1.1");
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
    let Error::Engine(error) = error else {
        panic!("expected an engine error")
    };
    assert_eq!(error.response_body.as_deref(), Some(REJECTED));
    assert_eq!(error.status, 403);
    let request = error.request.unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.uri, format!("{endpoint}/proxy/movies/_search"));
    assert_eq!(request.body, Some(body.clone()));

    let error = client
        .multi_search(&[MultiSearchRequest::new("movies", body.clone())])
        .await
        .unwrap_err();
    let Error::Engine(error) = error else {
        panic!("expected an engine error")
    };
    assert_eq!(error.request.unwrap().body, Some(json!([{"index":"movies"},body])));

    let operation = sigmie::engine::BulkOperation::Delete { id: "1".into() };
    let error = client
        .bulk("movies", &[operation], Refresh::None, false)
        .await
        .unwrap_err();
    let Error::Engine(error) = error else {
        panic!("expected an engine error")
    };
    assert_eq!(error.request.unwrap().body, Some(json!([{"delete":{"_id":"1"}}])));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /proxy/movies/_search HTTP/1.1");
    assert_eq!(requests[1].ndjson().len(), 2);
    assert_eq!(requests[2].ndjson().len(), 1);
}

#[tokio::test]
async fn wire_json_and_ndjson_keep_numeric_keys_objects_and_integral_floats() {
    // HttpAddressedTest::test_ndjson_preserves_numeric_field_names_and_empty_objects
    // HttpAddressedTest::test_bulk_empty_action_metadata_is_an_object
    // HttpAddressedTest::test_document_write_requests_preserve_integral_floats
    // HttpAddressedTest::update_posts_the_given_document_body
    // HttpTest::json_request_has_correct_content_type_header
    // HttpTest::nd_request_has_correct_content_type_header_and_new_line_delimiter
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"items":[{"index":{"_id":"1","status":201}}]}"#),
            (200, r#"{"_id":"1","result":"updated"}"#),
        ],
    );
    let source = json!({"0":"value","empty":{},"integral":32.0,"unsigned":u64::MAX});
    let bulk = sigmie::engine::BulkOperation::Index {
        id: None,
        source: source.clone(),
    };
    client.bulk("movies", &[bulk], Refresh::None, false).await.unwrap();
    let update = json!({"doc":source});
    client
        .update_document("movies", "1", &update, Refresh::None)
        .await
        .unwrap();
    let [bulk, write]: [Request; 2] = server.join().unwrap().try_into().ok().unwrap();
    assert_eq!(bulk.ndjson(), [json!({"index":{}}), update["doc"].clone()]);
    assert!(bulk.body.contains(r#""integral":32.0"#));
    assert!(bulk.body.contains("18446744073709551615"));
    assert!(
        write
            .headers
            .iter()
            .any(|header| header == "content-type: application/json\r\n")
    );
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
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"_id":"id#1","result":"updated"}"#),
            (200, r#"{"hits":{"total":0,"hits":[]}}"#),
            (200, "[]"),
            (
                200,
                r#"{"docs":[{"_id":"1","found":true,"_source":{"title":"Movie"}}]}"#,
            ),
            (200, r#"{"id":"global"}"#),
            (200, r#"{"succeeded":true,"num_freed":1}"#),
        ],
    );
    client
        .update_document("movies", "id#1", &json!({"doc":{"title":"Movie"}}), Refresh::Immediate)
        .await
        .unwrap();
    client.search("movies*,other#archive", &json!({})).await.unwrap();
    client.list_indices("movies#*").await.unwrap();
    let docs = client
        .multi_get(
            "movies",
            &json!({"docs":[{"_id":"1","_source":{"includes":["title","year"]}}]}),
            Some(false),
        )
        .await
        .unwrap();
    assert_eq!(docs[0].source["title"], "Movie");
    client
        .open_point_in_time("", "1m")
        .await
        .unwrap()
        .close()
        .await
        .unwrap();

    let requests = server.join().unwrap();
    assert!(requests[0].line.starts_with("POST /movies/_update/id%231?"));
    assert_eq!(requests[1].line, "POST /movies*,other%23archive/_search HTTP/1.1");
    assert!(requests[2].line.starts_with("GET /_cat/indices/movies%23*?"));
    assert!(requests[2].line.contains("docs.count"));
    assert_eq!(requests[3].line, "POST /movies/_mget?realtime=false HTTP/1.1");
    assert_eq!(
        requests[3].json()["docs"][0]["_source"]["includes"],
        json!(["title", "year"])
    );
    assert_eq!(requests[4].line, "POST /*/_pit?keep_alive=1m HTTP/1.1");
    assert!(requests[4].body.is_empty());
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
    let Error::Engine(error) = client.get_index("bad-json").await.unwrap_err() else {
        panic!("expected an engine error")
    };
    assert!(error.get("request.boost").unwrap().as_number().unwrap().is_f64());
    assert_eq!(error.payload, json!({"request":{"boost":1.0}}));
    let Error::Engine(error) = client.get_index("bad-utf8").await.unwrap_err() else {
        panic!("expected an engine error")
    };
    assert_eq!(error.status, 502);
    assert_eq!(error.response_body.as_deref(), Some("bad � bytes"));
    server.join().unwrap();
}

#[tokio::test]
async fn configured_async_client_keeps_headers_and_follows_redirects() {
    // HttpAddressedTest::test_async_query_uses_the_configured_client
    // HttpAddressedTest::test_async_query_rejects_when_transport_cannot_start_the_request
    let (endpoint, server) = serve_requests(2, |request| {
        assert!(
            request
                .headers
                .iter()
                .any(|header| header == "x-request-group: reports\r\n")
        );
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
    assert!(matches!(
        client.search("movies", &json!({})).await,
        Err(Error::Transport(_))
    ));
    assert!(matches!(
        client.search("movies", &json!({})).await,
        Err(Error::NoLiveNodes)
    ));

    let replies = [
        (404, ""),
        (404, ""),
        (503, "upstream unavailable"),
        (200, r#"{"hits":{"total":3}}"#),
    ];
    let (client, server) = fixture(Engine::Elasticsearch, &replies);
    let strict = client.clone().with_http_errors(true);
    assert!(!client.index_exists("missing").await.unwrap());
    let missing = strict.index_exists("missing").await.unwrap_err();
    assert!(matches!(missing, Error::Transport(_)));
    assert_eq!(missing.status(), Some(404));
    let unavailable = strict.search("movies", &json!({})).await.unwrap_err();
    assert_eq!(unavailable.status(), Some(503));
    assert!(matches!(
        unavailable,
        Error::Transport(cause) if cause.response_body.as_deref() == Some("upstream unavailable")
    ));
    assert_eq!(
        strict
            .search("movies", &json!({}))
            .await
            .unwrap()
            .total()
            .unwrap()
            .value,
        3
    );
    assert_eq!(server.join().unwrap().len(), 4);
}

#[test]
fn registered_plugin_names_are_exact_and_accumulate() {
    use sigmie::Sigmie;
    Sigmie::register_plugins(["1", "analysis-icu"]);
    Sigmie::register_plugins(["analysis-phonetic", "analysis-icu"]);
    assert!(Sigmie::registered_plugins().ends_with(&["analysis-phonetic".into(), "analysis-icu".into()]));
    assert!(Sigmie::is_plugin_registered("1"));
    assert!(!Sigmie::is_plugin_registered("01"));
    assert!(Sigmie::is_plugin_registered("analysis-icu"));
    assert!(Sigmie::is_plugin_registered("analysis-phonetic"));
    assert!(!Sigmie::is_plugin_registered("Analysis-ICU"));
}

#[tokio::test]
async fn sigv4_non_secret_query_params_do_not_corrupt_error_kind_or_bulk_ids() {
    let missing = r#"{"error":{"type":"index_not_found_exception","reason":"no such index [movies_20260101] on host"},"status":404}"#;
    let bulk = json!({
        "errors": true,
        "items": [{
            "create": {
                "_id": "doc-60",
                "_index": "movies_20260101",
                "status": 403,
                "error": {
                    "type": "security_exception",
                    "reason": "rejected AKIAEXAMPLEKEY, sig-secret-value and sess-secret-token on host"
                }
            }
        }]
    })
    .to_string();
    let (client, server) = fixture(Engine::OpenSearch, &[(404, missing), (200, &bulk)]);
    let client = client.with_request_customizer(|request| {
        request
            .url_mut()
            .query_pairs_mut()
            .append_pair("X-Amz-Algorithm", "AWS4-HMAC-SHA256")
            .append_pair("X-Amz-Credential", "AKIAEXAMPLEKEY/20261215/us-east-1/es/aws4_request")
            .append_pair("X-Amz-Date", "20261215T000000Z")
            .append_pair("X-Amz-Expires", "60")
            .append_pair("X-Amz-SignedHeaders", "host")
            .append_pair("X-Amz-Signature", "sig-secret-value")
            .append_pair("X-Amz-Security-Token", "sess-secret-token")
            .append_pair("index", "index");
        Ok(())
    });

    assert!(client.get_index("movies_20260101").await.unwrap().is_none());

    let doc = sigmie::engine::Document::new(json!({"title":"Alien"})).with_id("doc-60");
    let Error::Bulk(response) = client.collection("movies_20260101").add(doc).await.unwrap_err() else {
        panic!("expected bulk error");
    };
    let item = &response.items[0];
    assert_eq!(item.id.as_deref(), Some("doc-60"));
    assert_eq!(item.index.as_deref(), Some("movies_20260101"));
    assert_eq!(
        item.error["reason"],
        "rejected [redacted], [redacted] and [redacted] on host"
    );
    let diagnostics = format!("{response:?}");
    for secret in ["AKIAEXAMPLEKEY", "sig-secret-value", "sess-secret-token"] {
        assert!(!diagnostics.contains(secret));
    }
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn builtin_auth_redacts_reflected_credentials_under_default_http_error_mode() {
    let api_err = r#"{"error":{"type":"security_exception","reason":"rejected my-secret-api-key"},"status":403}"#;
    let basic_err = "proxy rejected super-secret-basic-pass and dXNlcjpzdXBlci1zZWNyZXQtYmFzaWMtcGFzcw==";
    let (client, server) = fixture(Engine::Elasticsearch, &[(403, api_err), (403, basic_err)]);

    let api_client = client.clone().with_api_key("my-secret-api-key").unwrap();
    let Error::Engine(error) = api_client.search("movies", &json!({})).await.unwrap_err() else {
        panic!("expected engine error");
    };
    assert_eq!(error.reason.as_deref(), Some("rejected [redacted]"));
    assert!(!format!("{error:?}").contains("my-secret-api-key"));
    assert!(
        error
            .response_body
            .as_deref()
            .is_some_and(|body| body.contains("[redacted]") && !body.contains("my-secret-api-key"))
    );

    let basic_client = client.with_basic_auth("user", "super-secret-basic-pass");
    let Error::Engine(error) = basic_client.search("movies", &json!({})).await.unwrap_err() else {
        panic!("expected engine error");
    };
    let diagnostics = format!("{error:?}");
    assert!(!diagnostics.contains("super-secret-basic-pass"));
    assert!(!diagnostics.contains("dXNlcjpzdXBlci1zZWNyZXQtYmFzaWMtcGFzcw=="));
    assert_eq!(server.join().unwrap().len(), 2);
}
