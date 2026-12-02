use std::ops::ControlFlow;

use serde_json::{Value, json};
use sigmie::engine::{Engine, Error};

use crate::loopback::fixture;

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
        .scan("orders", &json!({ "pit": snapshot }), "1m", |_| panic!("empty page"))
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /_search HTTP/1.1");
    assert_eq!(requests[0].json()["pit"], snapshot);
}

#[tokio::test]
async fn test_failed_pit_close_preserves_the_search_error() {
    // SearchCorrectnessTest::test_failed_pit_close_preserves_the_search_error
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"opened"}"#),
            (200, r#"{"pit_id":"latest","timed_out":true}"#),
            (404, r#"{"error":{"type":"search_context_missing_exception"}}"#),
        ],
    );
    let result = client
        .scan("products", &json!({}), "1m", |_| panic!("partial page has no hits"))
        .await;
    let Err(Error::Engine(error)) = result else {
        panic!("expected failed search");
    };
    assert_eq!(error.payload["timed_out"], true);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /products/_pit?keep_alive=1m HTTP/1.1");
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
                r#"{"pit_id":"full","hits":{"total":{"value":2},"hits":[{"_id":"one","sort":[1]},{"_id":"two","sort":[18446744073709551615]}]}}"#,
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
    assert_eq!(requests[2].json()["search_after"], json!([u64::MAX]));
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
            (200, r#"{"pits":[{"pit_id":"snapshot","successful":false}]}"#),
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
async fn closing_a_public_scan_stops_buffered_hits_and_keeps_caller_owned_snapshots() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"started"}"#),
            (
                200,
                r#"{"pit_id":"latest","hits":{"hits":[{"_id":"1","sort":[1]},{"_id":"2","sort":[2]}]}}"#,
            ),
            (200, r#"{"succeeded":true,"num_freed":1}"#),
            (
                200,
                r#"{"hits":{"hits":[{"_id":"3","sort":[3]},{"_id":"4","sort":[4]}]}}"#,
            ),
        ],
    );
    let mut scan = client.start_scan("movies", &json!({"size":2}), "1m").await.unwrap();
    assert_eq!(
        scan.next_hit().await.unwrap().unwrap().document.id.as_deref(),
        Some("1")
    );
    scan.close().await.unwrap();
    scan.close().await.unwrap();
    assert!(scan.next_hit().await.unwrap().is_none());

    let mut borrowed = client
        .start_scan("movies", &json!({"size":2,"pit":{"id":"borrowed"}}), "1m")
        .await
        .unwrap();
    assert_eq!(
        borrowed.next_hit().await.unwrap().unwrap().document.id.as_deref(),
        Some("3")
    );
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
        (
            Engine::Elasticsearch,
            true,
            json!([{"price":"asc"}]),
            json!([{"price":"asc"}]),
        ),
        (Engine::Elasticsearch, true, json!([]), Value::Null),
        (
            Engine::Elasticsearch,
            false,
            json!([{"price":"asc"}]),
            json!([{"price":"asc"},{"_shard_doc":"asc"}]),
        ),
        (
            Engine::OpenSearch,
            false,
            json!([{"price":"asc"}]),
            json!([{"price":"asc"},{"_id":"asc"},{"_index":"asc"}]),
        ),
        (
            Engine::Elasticsearch,
            false,
            json!([{"processed_at":"asc"},"_shard_doc"]),
            json!([{"processed_at":"asc"},"_shard_doc"]),
        ),
        (
            Engine::OpenSearch,
            false,
            json!([{"price":"asc"},"_id"]),
            json!([{"price":"asc"},"_id",{"_index":"asc"}]),
        ),
        (
            Engine::Elasticsearch,
            false,
            json!([{"price":"asc","_score":"desc"}]),
            json!([{"price":"asc","_score":"desc"},{"_shard_doc":"asc"}]),
        ),
        (
            Engine::Elasticsearch,
            false,
            json!([{"_shard_doc":"asc","price":"asc"}]),
            json!([{"_shard_doc":"asc","price":"asc"},{"_shard_doc":"asc"}]),
        ),
        (
            Engine::Elasticsearch,
            false,
            json!([{"0":"asc","_shard_doc":"asc"}]),
            json!([{"0":"asc","_shard_doc":"asc"}]),
        ),
        (
            Engine::OpenSearch,
            false,
            json!([{"_id":"asc","price":"asc"}]),
            json!([{"_id":"asc","price":"asc"},{"_index":"asc"}]),
        ),
        (
            Engine::OpenSearch,
            false,
            json!(["_index",{"_id":"desc"},{"price":"asc"}]),
            json!(["_index",{"_id":"desc"},{"price":"asc"}]),
        ),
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
async fn terminal_search_page_closes_before_yielding_buffered_hits() {
    use sigmie::search::query::Request as Query;
    let last = r#"{"pit_id":"last","hits":{"hits":[{"_id":"one","sort":[1]},{"_id":"two","sort":[2]}]}}"#;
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
    assert_eq!(requests[1].json()["post_filter"], query.to_raw()["post_filter"]);
    assert_eq!(query.to_raw()["terminate_after"], 1);
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"id":"opened"}"#), (200, last), (200, r#"{"succeeded":true}"#)],
    );
    let mut scan = query.lazy(&client, "books", 3).await.unwrap();
    assert_eq!(
        scan.next_hit().await.unwrap().unwrap().document.id.as_deref(),
        Some("one")
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[2].json()["id"], "last");
    assert_eq!(
        scan.next_hit().await.unwrap().unwrap().document.id.as_deref(),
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
            scan.next_hit().await.unwrap().unwrap().document.id.as_deref(),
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
    assert_eq!(calls[1].json()["sort"], json!([{"_score":"desc"},{"_shard_doc":"asc"}]));
    assert!(calls[1].json().get("search_after").is_none());

    for missing in ["_first", "M"] {
        let mut pages = vec![
            (200, r#"{"id":"opened"}"#),
            (200, r#"{"hits":{"hits":[{"_id":"missing","sort":["M",0]}]}}"#),
        ];
        if missing == "M" {
            pages.push((
                200,
                r#"{"hits":{"hits":[{"_id":"last","fields":{"brand":["Z"]},"sort":["Z",1]}]}}"#,
            ));
        }
        pages.extend([(200, r#"{"hits":{"hits":[]}}"#), (200, r#"{"succeeded":true}"#)]);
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
    search.inner_hits.request(&props, &["reviews.comment"], 1).unwrap();
    let mut outer = search.lazy(&client, "books", 5).await.unwrap();
    let first = outer.next_hit().await.unwrap().unwrap();
    let (total, reviews) = InnerHits::matches(&first, "reviews");
    assert_eq!(total, 2);
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0]["comment"], "first");
    search.inner_hits.request(&props, &["reviews.comment"], 2).unwrap();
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
async fn prepared_vector_cursor_uses_its_page_size_without_mutating_the_display_request() {
    use sigmie::search::{Field, Properties, Search};
    use sigmie::semantic::{DocumentBoost, SemanticField, SemanticInput, SemanticQuery, SemanticSearch, VectorField};
    for engine in [Engine::Elasticsearch, Engine::OpenSearch] {
        let (opened, closed) = match engine {
            Engine::Elasticsearch => (r#"{"id":"snapshot"}"#, r#"{"succeeded":true,"num_freed":1}"#),
            Engine::OpenSearch => (
                r#"{"pit_id":"snapshot"}"#,
                r#"{"pits":[{"pit_id":"snapshot","successful":true}]}"#,
            ),
        };
        for grouped in [false, true] {
            let (client, server) = fixture(
                engine,
                &[(200, opened), (200, r#"{"hits":{"hits":[]}}"#), (200, closed)],
            );
            let props = Properties::new([Field::new("title", "text"), Field::new("brand", "keyword")]);
            let mut search = Search::new(&props);
            search.size = 4;
            search.offset(4);
            let mut semantic = SemanticSearch {
                engine,
                ..Default::default()
            };
            if grouped {
                search.sort = "brand:asc".into();
                search.unique_by("brand", 9);
                search.facets = "brand".into();
                search.selection = "brand:'Trail'".into();
                search.after(vec![json!("Summit")]);
                semantic.document_boost = Some(DocumentBoost { field: "rank".into() });
            }
            let fields = [SemanticField::new("title", [VectorField::accuracy(1, 2).unwrap()])];
            let query = [SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))];
            let prepared = semantic
                .prepare_search(&search, &fields, &query, &Default::default(), &mut Default::default())
                .await
                .unwrap();
            let original = prepared.body().clone();
            let mut scan = prepared.lazy(&client, "movies", 7).await.unwrap();
            assert!(scan.next_hit().await.unwrap().is_none());
            let requests = server.join().unwrap();
            let sent = requests[1].json();
            assert_eq!(sent["size"], 7);
            assert!(sent.get("from").is_none());
            assert!(sent.get("search_after").is_none());
            fn knn(value: &Value) -> Option<&Value> {
                match value {
                    Value::Object(object) => object.get("knn").or_else(|| object.values().find_map(knn)),
                    Value::Array(values) => values.iter().find_map(knn),
                    _ => None,
                }
            }
            fn options(body: &Value, engine: Engine) -> &Value {
                let clause = knn(body).unwrap();
                if engine == Engine::OpenSearch {
                    clause.as_object().unwrap().values().next().unwrap()
                } else if clause.is_array() {
                    &clause[0]
                } else {
                    clause
                }
            }
            let scan_options = options(&sent, engine);
            assert_eq!(scan_options["k"], if grouped { 10 } else { 7 });
            if engine == Engine::Elasticsearch {
                assert_eq!(scan_options["num_candidates"], 1000);
            }
            if grouped {
                let facet = json!({
                    "bool":{"boost":1,"must":[{"bool":{"boost":1,"must":[{"term":{"brand":{"boost":1,"value":"Trail"}}}]}}]}
                });
                assert_eq!(sent["post_filter"], facet, "{engine:?}");
                assert_eq!(scan_options["filter"]["bool"]["filter"][1], facet, "{engine:?}");
                if engine == Engine::OpenSearch {
                    assert_eq!(original["post_filter"]["bool"]["filter"][0], facet);
                    assert_eq!(
                        original["post_filter"].pointer("/bool/filter/1/bool/should/0/range/brand"),
                        Some(&json!({"gt":"Summit"}))
                    );
                    assert_eq!(
                        options(&original, engine)["filter"]["bool"]["filter"][1],
                        original["post_filter"]
                    );
                } else {
                    assert_eq!(original["search_after"], json!(["Summit"]));
                    assert_eq!(options(&original, engine)["filter"], scan_options["filter"]);
                }
                assert_eq!(original["from"], 0);
            } else {
                assert_eq!(original["from"], 4);
            }
            assert_eq!(original["size"], 4);
            assert_eq!(prepared.body(), &original);
        }
    }
}

#[tokio::test]
async fn lazy_search_appends_pit_tiebreakers_and_uses_rotated_ids() {
    use sigmie::search::{Properties, Search};

    for (engine, sort, opened, closed, expected_sort, expected_close) in [
        (
            Engine::Elasticsearch,
            "",
            r#"{"id":"opened"}"#,
            r#"{"succeeded":true}"#,
            json!([{"_shard_doc":"asc"}]),
            json!({"id":"rotated"}),
        ),
        (
            Engine::Elasticsearch,
            "_doc",
            r#"{"id":"opened"}"#,
            r#"{"succeeded":true}"#,
            json!(["_doc",{"_shard_doc":"asc"}]),
            json!({"id":"rotated"}),
        ),
        (
            Engine::OpenSearch,
            "_score",
            r#"{"pit_id":"opened"}"#,
            r#"{"pits":[{"pit_id":"rotated","successful":true}]}"#,
            json!(["_score",{"_id":"asc"},{"_index":"asc"}]),
            json!({"pit_id":["rotated"]}),
        ),
    ] {
        let (client, server) = fixture(
            engine,
            &[
                (200, opened),
                (200, r#"{"pit":{"id":"rotated"},"hits":{"hits":[]}}"#),
                (200, closed),
            ],
        );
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
async fn lazy_restarts_paged_search_skips_analytics_and_surfaces_a_failed_page() {
    use sigmie::{
        engine::MultiSearchRequest,
        search::{MultiSearch, Properties, Search, query::Request},
    };
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"opened"}"#),
            (200, r#"{"hits":{"hits":[{"_id":"first","sort":[1]}]}}"#),
            (200, r#"{"succeeded":true}"#),
            (
                404,
                r#"{"error":{"type":"search_context_missing_exception","reason":"PIT expired"}}"#,
            ),
        ],
    );
    let properties = Properties::default();
    let mut search = Search::new(&properties);
    search.after(vec![json!("previous-page")]);
    let mut batch = MultiSearch::new();
    batch
        .new_analytics("sales", "analytics", |_| {})
        .custom("custom", [MultiSearchRequest::new("other", json!({}))], |_| {
            panic!("lazy iteration skips custom formatting")
        })
        .add("products", "hits", search.clone());
    let mut scan = batch.lazy(&client);
    assert_eq!(
        scan.next_hit().await.unwrap().unwrap().document.id.as_deref(),
        Some("first")
    );
    assert!(scan.next_hit().await.unwrap().is_none());
    assert_eq!(search.make_search().unwrap()["search_after"], json!(["previous-page"]));
    let mut raw = Request::new();
    raw.set("pit", json!({"id":"expired"}));
    let mut scan = raw.lazy(&client, "products", 1).await.unwrap();
    let error = scan.next_hit().await.unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.reason(), Some("PIT expired"));
    let requests = server.join().unwrap();
    assert!(requests[1].json().get("search_after").is_none());
    assert!(requests[0].line.contains("/products/_pit"));
    assert_eq!(requests[3].json()["pit"]["id"], "expired");
}

#[tokio::test]
async fn reused_collapsed_scans_keep_the_score_floor_in_both_modes() {
    use sigmie::{
        search::{Field, MultiSearch, Properties, Search},
        semantic::{SemanticField, SemanticInput, SemanticQuery, SemanticSearch, VectorField},
    };
    let page = r#"{"hits":{"hits":[{"_id":"policy","_source":{"title":"Returns"}}]}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"id":"vector"}"#),
            (200, r#"{"hits":{"hits":[]}}"#),
            (200, r#"{"succeeded":true}"#),
            (200, r#"{"id":"lexical"}"#),
            (200, r#"{"hits":{"hits":[]}}"#),
            (200, r#"{"succeeded":true}"#),
        ],
    );
    let props = Properties::new([Field::new("title", "text"), Field::new("group", "keyword")]);
    let mut search = Search::new(&props);
    search.query("return policy").unique_by("group", 2);
    search.min_score = 0.5;
    let fields = [SemanticField::new("title", [VectorField::accuracy(3, 2).unwrap()])];
    let inputs = [SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))];
    let semantic = SemanticSearch {
        enabled: true,
        ..Default::default()
    };
    let prepared = semantic
        .prepare_search(&search, &fields, &inputs, &Default::default(), &mut Default::default())
        .await
        .unwrap();
    let mut scan = prepared.lazy(&client, "articles", 2).await.unwrap();
    assert!(scan.next_hit().await.unwrap().is_none());
    let mut scan = search.lazy(&client, "articles", 2).await.unwrap();
    assert!(scan.next_hit().await.unwrap().is_none());
    let actual = server.join().unwrap();
    for request in [&actual[1], &actual[4]] {
        assert_eq!(request.json()["query"]["function_score"]["min_score"], 0.5);
        assert!(request.json()["collapse"].is_object());
    }
    let raw = json!({"responses":[serde_json::from_str::<Value>(page).unwrap()]});
    let mut batch = MultiSearch::new();
    batch.semantic("articles", "semantic", prepared);
    let response = batch.format_response(Engine::Elasticsearch, &raw).unwrap();
    assert_eq!(response.entries()[0].value()["semantic"], true);
    assert_eq!(response.hits()[0]["_id"], "policy");
}
