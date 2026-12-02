use serde_json::{Value, json};
use sigmie::engine::{Document, Engine, Error, Refresh};

use crate::loopback::fixture;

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
          "_source":{"0":"zero","1":"one","sku":18446744073709551615},"fields":{"0":[10]},
          "inner_hits":{"top":{"hits":{"hits":[{"_source":{"0":"zero","1":"one"}},{"_source":{}}]}}}
        }]},
        "aggregations":{"product.name":{"value":7}}
    }"#,
        )],
    );
    let response = client.search("", &json!({})).await.unwrap();
    let hits = response.hits().unwrap();
    assert_eq!(hits[0].score, Some(f64::INFINITY));
    assert_eq!(hits[0].sort[0], json!(u64::MAX));
    assert_eq!(hits[0].fields["0"], json!([10]));
    assert_eq!(
        hits[0].document.source,
        json!({ "0": "zero", "1": "one", "sku": u64::MAX })
    );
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
async fn retrieval_prompt_keeps_engine_integer_literals_exact() {
    use sigmie::context::ContextComposer;

    let body = r#"{"hits":{"hits":[{"_id":"1","sort":[18446744073709551615],"_source":{
        "sku":18446744073709551615,"nested":[{"large":18446744073709551616,"small":-9223372036854775809}],
        "bounds":[-9223372036854775808,9223372036854775807,9223372036854775808],
        "float":18446744073709551615.0,"exponent":18446744073709551615e-19,
        "18446744073709551615":"escaped \"18446744073709551616\""
    }}]}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, body)]);
    let response = client
        .search("products", &json!({"search_after":[u64::MAX]}))
        .await
        .unwrap();
    let hits = response.hits().unwrap();
    let selected = ContextComposer {
        fields: &["sku", "nested.large", "nested.small"],
        ..Default::default()
    };
    assert_eq!(
        selected.compose(&hits),
        r#"{"sku":"18446744073709551615","nested.large":"18446744073709551616","nested.small":"-9223372036854775809"}"#
    );
    // Full prompt from PHP Search::hits() and NewContextComposer::compose().
    assert_eq!(
        ContextComposer::default().compose(&hits),
        concat!(
            r#"{"sku":"18446744073709551615","nested":[{"large":"18446744073709551616","small":"-9223372036854775809"}],"#,
            r#""bounds":[-9223372036854775808,9223372036854775807,"9223372036854775808"],"#,
            r#""float":1.8446744073709552e+19,"exponent":1.8446744073709551,"18446744073709551615":"escaped \"18446744073709551616\""}"#,
        )
    );
    let source = &hits[0].document.source;
    assert_eq!(source["bounds"], json!([i64::MIN, i64::MAX, 1_u64 << 63]));
    assert!(source["float"].is_f64());
    assert!(source["exponent"].is_f64());
    assert_eq!(source["18446744073709551615"], r#"escaped "18446744073709551616""#);
    assert_eq!(response.raw()["hits"]["hits"][0]["sort"], json!([u64::MAX]));
    let properties = sigmie::search::Properties::default();
    let php = sigmie::search::Search::new(&properties)
        .format_response(response.raw(), None, 200)
        .unwrap();
    assert_eq!(php["hits"][0]["sort"], json!([u64::MAX.to_string()]));
    assert_eq!(
        php["hits"][0]["_source"]["bounds"],
        json!([i64::MIN, i64::MAX, "9223372036854775808"])
    );
    let rerank = sigmie::semantic::Rerank {
        fields: vec!["sku".into(), "nested.large".into()],
        ..Default::default()
    };
    assert_eq!(
        rerank.payload(&[hits[0].to_raw()]),
        ["sku: '18446744073709551615'\nnested.large: '18446744073709551616'\n"]
    );
    assert_eq!(server.join().unwrap()[0].json()["search_after"], json!([u64::MAX]));
}

#[tokio::test]
async fn context_distinguishes_integer_zero_from_negative_float_zero() {
    let body = r#"{"hits":{"hits":[{"_source":{"int":-0,"float":-0.0,"exp":-0e0,"quoted":"-0"}}]}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, body)]);
    let hits = client.search("", &json!({})).await.unwrap().hits().unwrap();
    assert_eq!(
        sigmie::context::ContextComposer::default().compose(&hits),
        r#"{"int":0,"float":-0,"exp":-0,"quoted":"-0"}"#
    );
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn integer_literals_larger_than_f64_range_keep_every_digit() {
    let digits = "1234567890".repeat(40);
    let body = format!(r#"{{"hits":{{"hits":[{{"_source":{{"values":[{digits},-{digits}]}}}}]}}}}"#);
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &body)]);
    let response = client.search("", &json!({})).await.unwrap();
    let hits = response.hits().unwrap();
    assert_eq!(hits[0].document.source["values"], json!([digits, format!("-{digits}")]));
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn engine_decimal_comparisons_and_range_are_independent_of_application_json_features() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"hits":{"hits":[{"_source":{"weights":[0.50,5e-1,0.5]}}]}}"#),
            (200, r#"{"hits":{"hits":[{"_source":{"weight":1e400}}]}}"#),
        ],
    );
    let hits = client.search("", &json!({})).await.unwrap().hits().unwrap();
    assert_eq!(hits[0].document.source["weights"], json!([0.5, 0.5, 0.5]));
    let error = client.search("", &json!({})).await.unwrap_err();
    assert_eq!(error.kind(), Some("invalid_json_response"));
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn oversized_integers_do_not_repair_malformed_engine_json() {
    for body in [
        r#"{18446744073709551615:"invalid key"}"#,
        "[018446744073709551615]",
        "[18446744073709551615e]",
        r#"["\x",18446744073709551615]"#,
        "[18446744073709551615] trailing",
    ] {
        let (client, server) = fixture(Engine::Elasticsearch, &[(200, body)]);
        let error = client.search("", &json!({})).await.unwrap_err();
        assert_eq!(error.kind(), Some("invalid_json_response"), "{body}");
        assert_eq!(server.join().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn replacing_hits_keeps_a_json_list_the_original_and_each_suggestion_token() {
    // HttpAddressedTest::test_replacing_hits_on_a_response_copy_preserves_the_original
    // HttpAddressedTest::test_replacing_hits_with_filtered_results_keeps_a_json_list
    // HttpAddressedTest::test_autocompletion_reads_options_for_every_token
    // HttpAddressedTest::an_integer_hit_total_is_the_count
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{
        "hits":{"total":2,"hits":[{"_id":"1","_source":{}},{"_id":"2","_source":{"0":"value"}}]},
        "suggest":{"autocompletion":[{"text":"corect","options":[{"text":"correct"}]},{"text":"speling","options":[{"text":"spelling"}]}]}
    }"#,
        )],
    );
    let original = client.search("movies", &json!({})).await.unwrap();
    let copy = original
        .clone()
        .with_hits([original.raw()["hits"]["hits"][1].clone()])
        .unwrap();
    assert_eq!(original.raw()["hits"]["hits"].as_array().unwrap().len(), 2);
    assert_eq!(copy.raw()["hits"]["hits"], json!([{"_id":"2","_source":{"0":"value"}}]));
    assert_eq!(copy.total().unwrap().value, 2);
    assert_eq!(copy.autocompletion(), ["correct", "spelling"]);
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn structured_errors_keep_dotted_names_and_partial_shard_failures() {
    // HttpAddressedTest::test_exception_paths_reach_dotted_field_names
    // HttpAddressedTest::test_literal_dotted_index_in_exception_json
    // HttpAddressedTest::test_partial_search_exception_identifies_the_shard_failure
    // HttpAddressedTest::test_exception_reads_an_object_from_a_document_source
    // HttpAddressedTest::test_audit_index_non_json_error_keeps_a_status_description
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (400, r#"{"error":{"type":"mapper_parsing_exception"}}"#),
            (
                200,
                r#"{"_shards":{"failed":1,"failures":[{"reason":{"type":"query_shard_exception"}}]},"hits":{"hits":[{"_id":"1","_source":{"settings":{}}}]}}"#,
            ),
            (500, "Unstructured engine error"),
        ],
    );
    let mapping = json!({"properties":{"actor.name":{"type":"keyword"}}});
    let Error::Engine(error) = client.put_index_mapping("movies", &mapping).await.unwrap_err() else {
        panic!("expected engine error")
    };
    assert_eq!(
        error.request.unwrap().get("properties.actor.name.type"),
        Some(&json!("keyword"))
    );
    let Error::Engine(error) = client.search("movies", &json!({})).await.unwrap_err() else {
        panic!("expected engine error")
    };
    assert_eq!(error.kind.as_deref(), Some("query_shard_exception"));
    assert_eq!(error.get("hits.hits.0._source.settings"), Some(&json!({})));
    let error = client.get_index("movies").await.unwrap_err();
    assert_eq!(error.status(), Some(500));
    assert!(error.to_string().contains("500"));
    let Error::Engine(error) = error else {
        panic!("expected engine error")
    };
    assert_eq!(error.response_body.as_deref(), Some("Unstructured engine error"));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
async fn custom_formatters_receive_validated_search_responses() {
    use sigmie::search::{Properties, Search};

    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (
                200,
                r#"{"took":3,"hits":{"hits":[{"_id":"42","_source":{"title":"Guide"}}]}}"#,
            ),
            (
                200,
                r#"{"took":4,"hits":{"hits":[{"_id":"43","_source":{"title":"Another guide"}}]}}"#,
            ),
            (200, r#"{"timed_out":true,"hits":{"hits":[{"_id":"partial"}]}}"#),
        ],
    );
    let properties = Properties::default();
    let search = Search::new(&properties);
    let (first, hits) = search
        .execute_with(&client, "products", |response| {
            (
                json!({"custom": true, "took":response.raw()["took"]}),
                response.hits().unwrap(),
            )
        })
        .await
        .unwrap();
    let raw = search
        .execute_with(&client, "products", |response| response.raw().clone())
        .await
        .unwrap();
    assert_eq!(first, json!({"custom": true, "took":3}));
    assert_eq!(hits[0].document.id.as_deref(), Some("42"));
    assert_eq!(hits[0].document.source, json!({"title":"Guide"}));
    assert_eq!(raw["hits"]["hits"][0]["_id"], "43");
    assert_eq!(
        sigmie::engine::SearchResponse::decode(200, raw)
            .unwrap()
            .hits()
            .unwrap()[0]
            .document
            .id
            .as_deref(),
        Some("43")
    );
    assert!(matches!(
        search
            .execute_with(&client, "products", |_| {
                panic!("formatter must never receive partial hits")
            })
            .await,
        Err(Error::Engine(_))
    ));
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
// PHP SearchCorrectnessTest::search_results_keep_their_own_formatter_and_context
async fn search_results_retain_their_own_queries_and_inner_hits() {
    use sigmie::search::{Field, KeywordQuery, Properties, Search};

    for custom in [false, true] {
        let (client, server) = fixture(
            Engine::Elasticsearch,
            &[
                (200, r#"{"hits":{"hits":[{"_id":"first","_source":{}}]}}"#),
                (200, r#"{"hits":{"hits":[{"_id":"second","_source":{}}]}}"#),
            ],
        );
        let properties = Properties::new([
            Field::new("title", "text"),
            Field::container("reviews", "nested", Properties::new([Field::new("body", "text")])),
        ]);
        let mut search = Search::new(&properties);
        let run = async |search: &Search<'_>| {
            if custom {
                search
                    .execute_with_context(&client, "products", |result| {
                        assert_eq!(result.raw().status(), 200);
                        result
                    })
                    .await
            } else {
                search.execute_result(&client, "products").await
            }
            .unwrap()
        };
        search.page(2, 3).unwrap().query("first");
        let first = run(&search).await;
        search
            .page(1, 5)
            .unwrap()
            .scoped_query("second", 2., Some(vec!["reviews.body".into()]));
        search.inner_hits.request(&properties, &["reviews.body"], 7).unwrap();
        search.except = vec!["reviews.private".into()];
        let second = run(&search).await;
        search.query("third");
        search.inner_hits.request(&properties, &["reviews"], 11).unwrap();
        search.except.clear();

        assert_eq!(first.hits()[0].document.id.as_deref(), Some("first"));
        assert_eq!(first.pagination().page, Some(2));
        assert_eq!(first.context().size, 3);
        assert_eq!(first.context().from, 3);
        assert_eq!(
            first.context().queries,
            [KeywordQuery {
                text: "first".into(),
                weight: 1.,
                fields: None,
            }]
        );
        assert!(!first.context().inner_hits.requested());
        assert!(first.context().except.is_empty());
        assert!(first.context().semantic_queries.is_empty());
        assert_eq!(second.hits()[0].document.id.as_deref(), Some("second"));
        assert_eq!(second.pagination().page, Some(1));
        assert_eq!(second.context().size, 5);
        assert_eq!(second.context().from, 0);
        assert_eq!(
            second.context().queries,
            [
                first.context().queries[0].clone(),
                KeywordQuery {
                    text: "second".into(),
                    weight: 2.,
                    fields: Some(vec!["reviews.body".into()]),
                },
            ]
        );
        assert!(second.context().inner_hits.requested());
        let (fields, size) = second.context().inner_hits.settings("reviews").unwrap();
        assert_eq!(fields, ["reviews.body"]);
        assert_eq!(size, 7);
        assert_eq!(second.context().except, ["reviews.private"]);
        let requests = server.join().unwrap();
        assert!(!requests[0].body.contains(r#""inner_hits""#));
        assert!(requests[1].body.contains(
            r#""inner_hits":{"name":"reviews#1","size":7,"_source":{"includes":["reviews.body"],"excludes":["reviews.private"]}}"#,
        ));
    }
}

#[test]
fn hydrated_hits_round_trip_numeric_keys_null_source_and_search_metadata() {
    use sigmie::engine::{Hit, SearchResponse};
    use sigmie::search::InnerHits;

    let response = SearchResponse::decode(
        200,
        json!({"hits":{"hits":[
            {"_score":"Infinity","_source":{"0":"zero"},"_index":"0","sort":[1],
                "highlight":{"0":["<em>zero</em>"]},"fields":{"0":[10]},
                "_matches":{"0":{"total":1,"items":[{"sku":"A"}]}},"_rerank_score":0.75},
            {"_id":"42","_score":"-Infinity","_source":null},
            {"_id":"doc","_index":"products","_score":2.0,"_rerank_score":0.75,"_source":{"sku":"A"}}
        ]}}),
    )
    .unwrap();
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
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"docs":[]}"#),
            (200, r#"{"responses":[{"hits":{"hits":[]}}]}"#),
        ],
    );
    let inputs = [Document::new(json!({})), Document::new(json!({"0":"Star Trek"}))];
    client
        .simulate_ingest_pipeline(
            "autocomplete",
            &json!({"docs":inputs.iter().map(Document::to_raw).collect::<Vec<_>>()}),
        )
        .await
        .unwrap();
    let mut query = sigmie::search::query::Request::new();
    query.set("indices_boost", json!([{"0":2}]));
    client
        .multi_search(&[query.multi_search_request("0,orders")])
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].json()["docs"][0]["_source"], json!({}));
    assert_eq!(requests[0].json()["docs"][1]["_source"], json!({"0":"Star Trek"}));
    assert_eq!(requests[1].ndjson()[1]["indices_boost"], json!([{"0":2}]));
}

#[tokio::test]
async fn utility_document_and_response_helpers_expose_values_and_failures() {
    use sigmie::{
        engine::{BulkOperation, SearchResponse},
        semantic::ClassificationResult,
    };
    let mut document = Document::new(json!({"title":"Helper", "nested":{"value":10}})).with_id("helper");
    assert_eq!(document.get("title"), Some(&json!("Helper")));
    assert_eq!(document.get("nested.value"), Some(&json!(10)));
    document.source.as_object_mut().unwrap().remove("title");
    assert_eq!(document.get("title"), None);
    let response = SearchResponse::decode(
        200,
        json!({"suggest":{"autocompletion":[{"options":[{"text":"alpha"}]}]}}),
    )
    .unwrap();
    assert_eq!(response.autocompletion(), ["alpha"]);

    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"errors":true,"items":[{"index":{"status":500}}]}"#)],
    );
    let operation = BulkOperation::Index {
        id: document.id,
        source: document.source,
    };
    let Err(Error::Bulk(bulk)) = client.bulk("guides", &[operation], Refresh::None, false).await else {
        panic!("expected failed bulk response");
    };
    let failure = bulk.failures().next().unwrap();
    assert_eq!((failure.action.as_str(), failure.status), ("index", 500));
    assert_eq!(failure.raw, json!({"status":500}));
    assert_eq!(server.join().unwrap().len(), 1);
    let classification = ClassificationResult {
        label: "docs".into(),
        confidence: 0.75,
        scores: vec![("docs".into(), 0.75)],
    };
    assert_eq!(classification.label, "docs");
    assert_eq!(classification.confidence, 0.75);
    assert_eq!(classification.scores, [("docs".into(), 0.75)]);
    assert_eq!(classification.score("docs"), Some(0.75));
    assert_eq!(classification.score("missing"), None);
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
    ]}})
    .to_string();
    let docs = r#"{"docs":[{"found":true,"_id":"1","_index":"movies"},{"found":true,"_id":"2","_index":"movies","_source":null},{"found":false,"_id":"3","_index":"movies"}]}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &hits), (200, docs)]);
    let hits = client.search("movies", &json!({})).await.unwrap().hits().unwrap();
    let docs = client
        .multi_get("movies", &json!({"ids":["1","2","3"]}), Some(false))
        .await
        .unwrap();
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
async fn prior_search_results_retain_their_page_query_and_match_configuration() {
    use sigmie::search::{Field, Properties, Search};
    for custom in [false, true] {
        let (client, server) = fixture(
            Engine::Elasticsearch,
            &[
                (200, r#"{"hits":{"hits":[{"_id":"first","_source":{}}]}}"#),
                (200, r#"{"hits":{"hits":[{"_id":"second","_source":{}}]}}"#),
            ],
        );
        let properties = Properties::new([
            Field::new("title", "text"),
            Field::container("reviews", "nested", Properties::new([Field::new("body", "text")])),
        ]);
        let mut search = Search::new(&properties);
        search.size = 3;
        search.offset(3).query("first");
        let first = if custom {
            search
                .execute_with(&client, "products", |response| {
                    search.format_response(response.raw(), None, response.status())
                })
                .await
                .unwrap()
                .unwrap()
        } else {
            search.execute(&client, "products").await.unwrap()
        };
        search.size = 5;
        search.offset(0).query("second");
        search.inner_hits.request(&properties, &["reviews"], 1).unwrap();
        let second = if custom {
            search
                .execute_with(&client, "products", |response| {
                    search.format_response(response.raw(), None, response.status())
                })
                .await
                .unwrap()
                .unwrap()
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
        assert_eq!(second["query_strings"], json!(["first", "second"]));
        let requests = server.join().unwrap();
        assert!(!requests[0].body.contains("inner_hits"));
        assert!(requests[1].body.contains("inner_hits"));
    }
}

#[tokio::test]
async fn named_index_search_reports_typed_hits_diagnostics_and_pages_in_both_modes() {
    use sigmie::SigmieIndex;
    use sigmie::search::{Field, Properties, SearchPagination};
    use sigmie::semantic::{SemanticField, SemanticInput, SemanticQuery, VectorField};

    let keyword_response = json!({
        "took":3,
        "aggregations":{"brand":{"brand":{"buckets":[{"key":"Summit","doc_count":2}]}}},
        "hits":{"total":{"value":100,"relation":"gte"},"hits":[{
            "_id":"pack","_source":{"title":"Trail backpack","serial":u64::MAX},"sort":["pack"]
        }]}
    });
    let semantic_response = json!({
        "took":4,
        "hits":{"total":{"value":10,"relation":"eq"},"hits":[{
            "_id":"boots","_source":{"title":"Trail boots","serial":u64::MAX}
        }]}
    });
    let keyword_body = keyword_response.to_string();
    let semantic_body = semantic_response.to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &keyword_body), (200, &semantic_body)]);
    let properties = Properties::new([Field::text("title"), Field::keyword("brand")]);
    let index = SigmieIndex::new(client, "catalog", properties)
        .unwrap()
        .with_semantic_fields([SemanticField::new("title", [VectorField::accuracy(1, 2).unwrap()])]);

    let keywords = index
        .search("Trail")
        .filter("missing:Summit")
        .facets("brand")
        .sort("_id:asc")
        .size(2)
        .offset(6)
        .after(vec![json!("previous")]);
    let keyword_request = keywords.request().await.unwrap();
    let keyword = keywords.get().await.unwrap();
    #[derive(serde::Deserialize)]
    struct Product<'a> {
        title: &'a str,
        serial: u64,
    }
    let product: Product<'_> = keyword.hits()[0].deserialize().unwrap();
    assert_eq!(product.title, "Trail backpack");
    assert_eq!(product.serial, u64::MAX);
    assert_eq!(keyword.facets().len(), 1);
    assert_eq!(keyword.facets()["brand"]["Summit"], 2);
    assert_eq!(keyword.php()["hits"][0]["_source"]["serial"], u64::MAX.to_string());
    assert_eq!(keyword.hits()[0].document.source["serial"], json!(u64::MAX));
    assert_eq!(keyword.hits()[0].sort, [json!("pack")]);
    assert_eq!(keyword.total().unwrap().relation.as_deref(), Some("gte"));
    assert_eq!(
        keyword.pagination(),
        SearchPagination {
            page: None,
            per_page: 2,
            total_pages: None
        }
    );
    assert_eq!(keyword.diagnostics()[0].field.as_deref(), Some("missing"));
    assert_eq!(keyword.diagnostics()[0].message, "Field missing does not exist.");
    assert_eq!(keyword.php()["errors"], json!(keyword_request.errors));
    assert_eq!(keyword.raw().raw(), &keyword_response);
    assert_eq!(keyword.context().queries[0].text, "Trail");
    assert_eq!(
        keyword.context().search_after.as_deref(),
        Some([json!("previous")].as_slice())
    );

    let mut inputs = [SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))];
    let semantic = index
        .search("Trail")
        .semantic(&inputs)
        .size(2)
        .after(vec![json!("Summit")])
        .configure(|search| {
            assert_eq!(search.from(), 0);
            assert_eq!(search.search_after(), Some([json!("Summit")].as_slice()));
            search.offset(5);
            assert_eq!(search.from(), 5);
            assert!(search.search_after().is_none());
        });
    let semantic_request = semantic.request().await.unwrap();
    assert!(semantic_request.clone().strict().unwrap().get("search_after").is_none());
    let semantic = semantic.get().await.unwrap();
    inputs[0].input = SemanticInput::Vector(vec![0., 1.]);
    assert_eq!(semantic.php()["hits"][0]["_source"]["serial"], u64::MAX.to_string());
    assert_eq!(semantic.hits()[0].document.source["serial"], json!(u64::MAX));
    assert_eq!(semantic.hits()[0].document.id.as_deref(), Some("boots"));
    assert_eq!(semantic.total().unwrap().value, 10);
    assert_eq!(
        semantic.pagination(),
        SearchPagination {
            page: Some(3),
            per_page: 2,
            total_pages: Some(5)
        }
    );
    assert!(semantic.diagnostics().is_empty());
    assert_eq!(semantic.php()["semantic"], true);
    assert_eq!(semantic.php()["total_pages"], 5);
    assert_eq!(semantic.raw().raw(), &semantic_response);
    assert_eq!(semantic.context().from, 5);
    assert!(matches!(
        &semantic.context().semantic_queries[0].input,
        SemanticInput::Vector(vector) if vector == &[1., 0.]
    ));

    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /catalog/_search HTTP/1.1");
    assert_eq!(requests[0].json(), keyword_request.value);
    assert_eq!(requests[0].json()["search_after"], json!(["previous"]));
    assert_eq!(requests[0].json()["from"], 0);
    assert_eq!(requests[1].json(), semantic_request.value);
    assert!(requests[1].json().get("search_after").is_none());
    assert_eq!(requests[1].json()["from"], 5);
    assert!(!requests[1].json()["knn"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn facade_builds_a_highlighted_collapsed_page_using_the_index_engine() {
    use sigmie::{
        SigmieIndex,
        search::{Field, PaginationError, Properties},
    };

    for (engine, offset_key) in [
        (Engine::Elasticsearch, "max_analyzed_offset"),
        (Engine::OpenSearch, "max_analyzer_offset"),
    ] {
        let client = sigmie::engine::Client::new("http://localhost:9200", engine).unwrap();
        let fields = Properties::new([Field::text("title"), Field::keyword("brand")]);
        let index = SigmieIndex::new(client, "catalog", fields).unwrap();
        let search = index
            .search("Trail")
            .after(vec![json!("previous")])
            .when(false, |_| panic!("disabled condition ran"))
            .when(true, |search| search.collapse("brand", 2))
            .when_some(None::<&str>, |_, _| panic!("absent option ran"))
            .when_some(Some("title"), |s, field| s.highlight(&[field], "<mark>", "</mark>"))
            .page(3, 5)
            .unwrap();
        let request = search.request().await.unwrap().strict().unwrap();

        assert_eq!(request["from"], 10);
        assert_eq!(request["size"], 5);
        assert!(request.get("search_after").is_none());
        assert_eq!(request["collapse"]["field"], "brand");
        assert_eq!(request["collapse"]["inner_hits"]["size"], 2);
        assert_eq!(request["collapse"]["inner_hits"]["highlight"], request["highlight"]);
        assert_eq!(request["highlight"][offset_key], 1_000_000);
        assert_eq!(request["highlight"]["fields"]["title"]["pre_tags"], json!(["<mark>"]));
        assert_eq!(request["highlight"]["fields"]["title"]["post_tags"], json!(["</mark>"]));
        assert_eq!(
            index.search("").page(0, 5).unwrap_err(),
            PaginationError { page: 0, per_page: 5 }
        );
    }
}

#[tokio::test]
async fn raw_query_wire_retains_numeric_sort_and_lists_and_direct_search_reports_the_error() {
    use sigmie::search::{
        Properties, Search,
        query::{Request, raw},
    };
    let clauses = raw(r#"{"bool":{"filter":[{"term":{"status":"open"}}]}}"#).unwrap();
    assert_eq!(clauses["bool"]["filter"], json!([{"term":{"status":"open"}}]));
    assert_eq!(raw("false").unwrap(), json!(["false"]));
    let retriever = json!({"standard":{"query":{"match_all":{}}}});
    let mut request = Request::new();
    request.set("retriever", retriever.clone());
    let body = request.to_raw();
    assert_eq!(body["retriever"], retriever);
    assert!(body.get("query").is_none() && body.get("sort").is_none());

    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"responses":[{"hits":{"hits":[]}}]}"#),
            (
                404,
                r#"{"error":{"type":"index_not_found_exception","reason":"missing index"}}"#,
            ),
        ],
    );
    let props = Properties::default();
    let mut batch = sigmie::search::MultiSearch::new();
    batch.raw(
        "products",
        "raw",
        json!({"query":{"match_all":{}},"sort":[{"0":"desc"}]}),
    );
    batch.execute(&client).await.unwrap();
    let error = Search::new(&props).execute(&client, "missing").await.unwrap_err();
    assert_eq!(error.status(), Some(404));
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].ndjson()[1],
        json!({"query":{"match_all":{}},"sort":[{"0":"desc"}]})
    );
    assert_eq!(requests[1].line, "POST /missing/_search HTTP/1.1");
}

#[tokio::test]
async fn semantic_facets_keep_the_main_requests_nested_hit_names() {
    use sigmie::SigmieIndex;
    use sigmie::search::{Field, Properties, Search};
    use sigmie::semantic::{SemanticField, SemanticInput, SemanticQuery, SemanticSearch, VectorField};
    use std::collections::HashMap;
    let props = Properties::new([
        Field::new("title", "text"),
        Field::raw(
            "reviews",
            json!({"type":"nested","properties":{"tag":{"type":"keyword"}}}),
        ),
    ]);
    let configure = |search: &mut Search<'_>| {
        search.filters = "reviews:{ tag:'a' }".into();
        search.inner_hits.request(search.properties, &["reviews"], 100).unwrap();
        search.facets = "reviews.tag".into();
        search.selection = "reviews.tag:'a'".into();
        search.sort = "missing:asc".into();
    };
    let mut search = Search::new(&props);
    search.query("shoe");
    configure(&mut search);
    let fields = [SemanticField::new("title", [VectorField::accuracy(1, 128).unwrap()])];
    let inputs = [SemanticQuery::new(SemanticInput::Vector(vec![0.1; 128]))];
    let prepared = SemanticSearch::default()
        .prepare_search(&search, &fields, &inputs, &HashMap::new(), &mut HashMap::new())
        .await
        .unwrap();
    fn names(value: &Value, rows: &mut serde_json::Map<String, Value>) {
        if let Some(name) = value.pointer("/inner_hits/name").and_then(Value::as_str) {
            rows.insert(name.to_owned(), json!({"hits":{"total":{"value":0},"hits":[]}}));
        }
        if let Some(fields) = value.as_object() {
            for child in fields.values() {
                names(child, rows);
            }
        }
        if let Some(items) = value.as_array() {
            for child in items {
                names(child, rows);
            }
        }
    }
    let mut members = serde_json::Map::new();
    names(prepared.body(), &mut members);
    assert!(!members.is_empty());
    let response=json!({"responses":[{"status":200,"hits":{"total":{"value":1},"hits":[{"_id":"1","_source":{},"inner_hits":members}]}},{"status":200,"aggregations":{}}]}).to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &response)]);
    let index = SigmieIndex::new(client, "books", props.clone())
        .unwrap()
        .with_semantic_fields(fields);
    let result = index
        .search("shoe")
        .configure(configure)
        .semantic(&inputs)
        .get()
        .await
        .unwrap();
    let requests = server.join().unwrap();
    let lines = requests[0].ndjson();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1], *prepared.body());
    assert!(result.hits()[0].raw.get("inner_hits").is_none());
    assert_eq!(result.raw_facets().unwrap().raw()["aggregations"], json!({}));
    assert_eq!(result.diagnostics()[0].field.as_deref(), Some("missing"));
}
