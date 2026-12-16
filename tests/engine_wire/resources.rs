use serde_json::json;
use sigmie::engine::{Engine, Error, Refresh};

use crate::loopback::fixture;

#[tokio::test]
async fn test_search_template_save_reports_missing_acknowledgement() {
    // HttpAddressedTest::test_search_template_save_reports_missing_acknowledgement
    use sigmie::SigmieIndex;
    use sigmie::search::{Field, Properties};
    use sigmie::semantic::{SemanticField, VectorField};

    let (client, server) = fixture(Engine::OpenSearch, &[(200, r#"{"acknowledged":false}"#)]);
    let props = Properties::new([Field::new("title", "text"), Field::new("description", "text")]);
    let index = SigmieIndex::new(client, "movies", props)
        .unwrap()
        .with_semantic_fields([
            SemanticField::new("title", [VectorField::accuracy(1, 4).unwrap()]),
            SemanticField::new("description", [VectorField::accuracy(1, 8).unwrap()]),
        ]);
    let mut template = index.search_template();
    template.search.fields = Some(vec!["title".into()]);
    assert!(matches!(
        template.save(index.client(), "popular").await,
        Err(Error::Engine(_))
    ));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "PUT /_scripts/popular HTTP/1.1");
    let script = requests[0].json();
    assert_eq!(script["script"]["lang"], "mustache");
    let source = script["script"]["source"].as_str().unwrap();
    let vector = VectorField::accuracy(1, 4).unwrap().name(&Default::default());
    assert!(source.contains(&format!(r#""knn":{{"_embeddings.title.{vector}""#)));
    assert!(source.contains("{{#_sigmie_embedding_dimensions._embeddings_title.4}}"));
    assert!(!source.contains("_embeddings_description"));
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
    assert_eq!(requests[0].line, "PUT /_ingest/pipeline/reports%2Fnormalize HTTP/1.1");
    assert_eq!(
        requests[1].line,
        "POST /_ingest/pipeline/reports%2Fnormalize/_simulate HTTP/1.1"
    );
}

#[tokio::test]
async fn cluster_resources_and_named_index_rows_keep_their_payloads() {
    // HttpAddressedTest::test_cluster_state_encodes_literal_percent_in_index_names
    // HttpAddressedTest::test_cluster_api_accepts_a_contract_response
    // HttpAddressedTest::test_audit_count_and_stats_without_targets_use_cluster_endpoints
    // IndexAddressedTest::test_audit_list_indices_reads_dataset_size_from_the_cat_api
    // IndexAddressedTest::a_listed_index_without_a_dataset_column_uses_the_primary_store
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"cluster_name":"test"}"#),
            (200, r#"{"status":"green"}"#),
            (200, r#"{"count":3,"_shards":{"total":1}}"#),
            (200, r#"{"_all":{"total":{"docs":{"count":3}}}}"#),
            (
                200,
                r#"[{"index":"0","health":"green","status":"open","uuid":"abc","pri":"1","rep":"0","docs.count":"2","docs.deleted":"0","store.size":"20kb","pri.store.size":"10kb","dataset.size":"12kb"},{"index":"01","pri.store.size":"5kb"}]"#,
            ),
            (200, r#"[{"index":"0","alias":"zero"},{"index":"01","alias":"1"}]"#),
        ],
    );
    assert_eq!(
        client.cluster_state("metadata", "logs%20archive", true).await.unwrap()["cluster_name"],
        "test"
    );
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
    assert_eq!(
        requests[0].line,
        "GET /_cluster/state/metadata/logs%2520archive?local=true HTTP/1.1"
    );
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
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"acknowledged":true}"#),
            (200, &wire),
            (200, r#"{"acknowledged":false}"#),
            (200, r#"{"acknowledged":true}"#),
            (200, r#"{"acknowledged":false}"#),
        ],
    );
    let definition = sigmie::engine::IndexDefinition::new(
        &json!({"number_of_replicas":0}),
        &json!({"properties":{"title":{"type":"text"}}}),
    )
    .unwrap();
    let patterns = ["", "movies-*"].into_iter().filter(|pattern| !pattern.is_empty());
    let saved = client
        .save_legacy_index_template("movies", patterns, &definition)
        .await
        .unwrap();
    assert_eq!(saved.patterns().collect::<Vec<_>>(), ["movies-*"]);
    let loaded = client.get_legacy_index_template("movies").await.unwrap().unwrap();
    assert_eq!(loaded.raw, raw);
    assert_eq!(loaded.patterns().collect::<Vec<_>>(), ["movies-*"]);
    assert!(
        client
            .save_legacy_index_template("movies", ["movies-*"], &definition)
            .await
            .is_err()
    );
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
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"error":{"aliases":{"first.last":{}},"settings":{"index":{"number_of_shards":"2","default_pipeline":"original","max_result_window":"200"}},"mappings":{"properties":{"actor.name":{"type":"keyword"},"0":{"type":"integer"}}}}}"#,
        )],
    );
    let index = client.resolve_index("error").await.unwrap().unwrap();
    assert_eq!(index.name, "error");
    assert_eq!(index.get("aliases.first.last"), Some(&json!({})));
    assert_eq!(
        index.get("mappings.properties.actor.name.type"),
        Some(&json!("keyword"))
    );
    assert_eq!(index.get("mappings.properties.0.type"), Some(&json!("integer")));
    assert_eq!(index.get("settings.index.missing"), None);
    let description = index
        .definition()
        .unwrap()
        .with_setting("default_pipeline", json!("replacement"))
        .unwrap()
        .with_setting("index.max_result_window", json!(400))
        .unwrap();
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
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"acknowledged":false}"#),
            (200, r#"{"acknowledged":false}"#),
            (200, r#"{"_shards":{"failed":1}}"#),
            (200, r#"{"_shards":{"failed":1}}"#),
            (200, r#"{"node_failures":[{"type":"failed_node_exception"}]}"#),
            (200, r#"{"task_failures":[{"type":"illegal_argument_exception"}]}"#),
            (
                200,
                r#"{"completed":true,"response":{"failures":[{"status":409,"cause":{"type":"version_conflict_engine_exception"}}]}}"#,
            ),
            (200, r#"{"completed":true,"response":{"canceled":"by user"}}"#),
            (200, r#"{"completed":true,"response":{"canceled":false,"failures":[]}}"#),
        ],
    );
    assert!(client.put_search_script("saved", &json!({})).await.is_err());
    assert!(client.put_ingest_pipeline("movies", &json!({})).await.is_err());
    assert!(client.force_merge("movies", 1).await.is_err());
    assert!(
        client
            .delete_document("movies", "deleted", Refresh::None)
            .await
            .is_err()
    );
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
async fn missing_stored_scripts_return_no_source_no_deletion_and_no_rendering() {
    let absent = r#"{"error":{"type":"resource_not_found_exception","reason":"missing"}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(404, r#"{"found":false}"#), (404, absent), (404, absent)],
    );
    let template = client.stored_template("absent");
    assert_eq!(template.source().await.unwrap(), None);
    assert!(!template.delete().await.unwrap());
    assert_eq!(template.render(json!({})).await.unwrap(), None);
    assert_eq!(server.join().unwrap().len(), 3);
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
    script
        .run("movies", json!({"0":"a","2":"c","query":"q"}))
        .await
        .unwrap();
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
async fn ingest_pipeline_sends_a_zero_description() {
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, r#"{"acknowledged":true}"#)]);
    let value = json!({"input":["Star Trek","ST"],"weight":8,"contexts":{"genre":["sci-fi"]}});
    let processor = json!({"set":{"field":"suggest","value":value}});
    client
        .put_ingest_pipeline("products", &json!({"description":"0","processors":[processor]}))
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].json()["description"], "0");
    assert_eq!(requests[0].json()["processors"][0]["set"]["value"], value);
}

#[tokio::test]
async fn list_indices_omits_dataset_size_on_opensearch_and_retries_older_elasticsearch() {
    let row = r#"[{"index":"logs","health":"green","status":"open","uuid":"u1","pri":"1","rep":"0","docs.count":"1","docs.deleted":"0","store.size":"10kb","pri.store.size":"5kb"}]"#;
    let (client, server) = fixture(
        Engine::OpenSearch,
        &[(200, row), (200, r#"[{"index":"logs","alias":"app"}]"#)],
    );
    let listed = client.listed_indices("logs*").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].dataset_size, "5kb");
    let requests = server.join().unwrap();
    assert!(!requests[0].line.contains("dataset.size"));

    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (
                400,
                r#"{"error":{"type":"illegal_argument_exception","reason":"unknown column [dataset.size]"},"status":400}"#,
            ),
            (200, row),
        ],
    );
    let rows = client.list_indices("logs*").await.unwrap();
    assert_eq!(rows.len(), 1);
    let requests = server.join().unwrap();
    assert!(requests[0].line.contains("dataset.size"));
    assert!(!requests[1].line.contains("dataset.size"));
}

#[tokio::test]
async fn count_with_query_uses_post_while_empty_count_uses_get() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"count":5,"_shards":{"total":1,"successful":1}}"#),
            (200, r#"{"count":2,"_shards":{"total":1,"successful":1}}"#),
        ],
    );
    assert_eq!(client.count("movies", None).await.unwrap(), 5);
    assert_eq!(
        client
            .count("movies", Some(&json!({"term":{"published":true}})))
            .await
            .unwrap(),
        2
    );
    let requests = server.join().unwrap();
    assert!(requests[0].line.starts_with("GET /movies/_count?"));
    assert!(requests[1].line.starts_with("POST /movies/_count?"));
    assert_eq!(requests[1].json(), json!({"query":{"term":{"published":true}}}));
}
