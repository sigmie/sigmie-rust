use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sigmie::{
    engine::{Client, Document, Engine, Error, IndexMetadata, Refresh},
    testing::{IndexAssertions, MetadataAssertions},
};

#[test]
fn metadata_assertions_distinguish_configured_flat_projected_and_empty_indices() {
    // ApiAssertionsExampleTest::test_scalar_analysis_rules_match_the_configured_list
    // ApiAssertionsExampleTest::test_missing_shard_settings_fail_the_assertion
    // ApiAssertionsExampleTest::test_projected_settings_fail_the_pipeline_assertion
    // ApiAssertionsExampleTest::analyzer_assertions_treat_omitted_filter_lists_as_empty
    // ApiAssertionsExampleTest::index_assertions_distinguish_configured_and_empty_indices
    // ApiAssertionsExampleTest::a_disabled_default_pipeline_counts_as_no_pipeline
    // ApiAssertionsExampleTest::mapping_assertions_follow_object_and_multifield_paths
    // ApiAssertionsExampleTest::embeddings_mapping_assertions_compare_boolean_values
    let configured = MetadataAssertions::new(IndexMetadata {
        name: "configured".into(),
        raw: json!({
            "settings":{
                "index.number_of_shards":"2", "index.number_of_replicas":"0",
                "index.default_pipeline":"pipeline",
                "index.analysis.analyzer.custom.type":"custom",
                "index.analysis.analyzer.custom.tokenizer":"standard",
                "index.analysis.analyzer.custom.filter":"lowercase",
                "index.analysis.analyzer.custom.char_filter":["html_strip"],
                "index.analysis.analyzer.plain.type":"custom",
                "index.analysis.analyzer.plain.tokenizer":"whitespace",
                "index.analysis.normalizer.normalized.type":"custom",
                "index.analysis.char_filter.strip.type":"html_strip",
                "index.analysis.tokenizer.words.type":"standard",
                "index.analysis.filter.stops.type":"stop",
                "index.analysis.filter.stops.stopwords":["a"],
                "index.analysis.filter.aliases.synonyms":"bike => cycle",
                "index.analysis.filter.stems.rules":"cats => cat"
            },
            "mappings":{"properties":{
                "item":{"properties":{
                    "title":{"type":"text","fields":{"raw":{"type":"keyword"}}},
                    "published":{"type":"date","meta":{"format":"local"}}
                }},
                "code":{"type":"keyword","meta":{"format":"01"},"normalizer":"normalized"},
                "_embeddings":{"properties":{
                    "product.title":{"type":"dense_vector","dims":3,"index":true}
                }}
            }}
        }),
    });
    let missing = MetadataAssertions::new(IndexMetadata {
        name: "projected".into(),
        raw: json!({"mappings":{"properties":{"title":{"type":"text"}}}}),
    });
    assert!(
        missing
            .assert_setting("number_of_shards", &json!(1))
            .is_err()
    );
    assert!(
        missing
            .assert_setting("number_of_replicas", &json!(0))
            .is_err()
    );
    assert!(missing.assert_pipeline(Some("ingest")).is_err());
    let disabled = MetadataAssertions::new(IndexMetadata {
        name: "disabled".into(),
        raw: json!({"settings":{"index":{"default_pipeline":"_none"}},"mappings":{}}),
    });
    disabled.assert_pipeline(None).unwrap();
    disabled.assert_mapped(false).unwrap();
    assert!(disabled.assert_mapped(true).is_err());

    configured
        .assert_setting("number_of_shards", &json!(2))
        .unwrap();
    configured
        .assert_setting("index.number_of_replicas", &json!(0))
        .unwrap();
    configured.assert_pipeline(Some("pipeline")).unwrap();
    assert!(configured.assert_pipeline(None).is_err());
    configured.assert_mapped(true).unwrap();
    configured
        .assert_component("normalizer", "normalized", true)
        .unwrap();
    configured
        .assert_component("normalizer", "missing", false)
        .unwrap();
    configured
        .assert_component_eq("char_filter", "strip", &json!({"type":"html_strip"}))
        .unwrap();
    configured
        .assert_component_eq("tokenizer", "words", &json!({"type":"standard"}))
        .unwrap();
    configured
        .assert_component_eq("filter", "stops", &json!({"type":"stop","stopwords":["a"]}))
        .unwrap();
    configured
        .assert_component_setting("analyzer", "custom", "tokenizer", &json!("standard"))
        .unwrap();
    configured
        .assert_component_setting("analyzer", "plain", "tokenizer", &json!("whitespace"))
        .unwrap();
    configured
        .assert_analysis_list("filter", "stops", "stopwords", &["a"])
        .unwrap();
    configured
        .assert_analysis_list("filter", "aliases", "synonyms", &["bike => cycle"])
        .unwrap();
    configured
        .assert_analysis_list("filter", "stems", "rules", &["cats => cat"])
        .unwrap();
    assert!(
        configured
            .analysis_list("analyzer", "custom", "filter")
            .unwrap()
            .contains(&"lowercase")
    );
    assert!(
        configured
            .analysis_list("analyzer", "custom", "char_filter")
            .unwrap()
            .contains(&"html_strip")
    );
    configured
        .assert_analysis_list("analyzer", "plain", "filter", &[])
        .unwrap();
    configured
        .assert_analysis_list("analyzer", "plain", "char_filter", &[])
        .unwrap();
    assert!(
        configured
            .assert_analysis_list("analyzer", "custom", "filter", &[])
            .is_err()
    );
    assert!(
        configured
            .analysis_list("analyzer", "missing", "filter")
            .is_err()
    );

    configured.assert_property("item.title.raw").unwrap();
    assert!(configured.assert_property("item.raw").is_err());
    configured
        .assert_property_eq("item.title", "type", &json!("text"))
        .unwrap();
    configured
        .assert_property_eq("item.published", "type", &json!("date"))
        .unwrap();
    configured
        .assert_property_eq("item.published", "meta.format", &json!("local"))
        .unwrap();
    configured
        .assert_property_eq("code", "normalizer", &json!("normalized"))
        .unwrap();
    assert!(
        configured
            .assert_property_eq("code", "meta.format", &json!("1"))
            .is_err()
    );
    configured
        .assert_embedding_eq("product.title.dims", &json!("3"))
        .unwrap();
    configured
        .assert_embedding_eq("product.title.index", &json!("true"))
        .unwrap();
    assert!(
        configured
            .assert_embedding_eq("product.title.index", &json!("false"))
            .is_err()
    );
    assert!(
        configured
            .assert_embedding_eq("missing.type", &json!(""))
            .is_err()
    );
}

#[tokio::test]
async fn document_assertions_require_an_assigned_id_before_accessing_the_engine() {
    // ApiAssertionsExampleTest::test_document_identity_checks_require_an_assigned_id
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let index = IndexAssertions::new(&client, "drafts");
    for expected in [true, false] {
        assert!(matches!(
            index
                .assert_document(&Document::new(json!({"title":"Draft"})), expected)
                .await,
            Err(Error::InvalidInput(
                "document assertion requires an assigned ID"
            ))
        ));
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_assertions_support_hidden_indices_projections_and_small_windows() {
    live_assertions("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch).await;
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_assertions_support_hidden_indices_projections_and_small_windows() {
    live_assertions("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch).await;
}

async fn live_assertions(endpoint: &str, engine: Engine) {
    let client = Client::new(&std::env::var(endpoint).unwrap(), engine).unwrap();
    let prefix = format!(
        ".sigmie-rust-assert-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let first = format!("{prefix}-a");
    let second = format!("{prefix}-b");
    let worker = client.clone();
    let names = [prefix, first.clone(), second.clone()];
    let result =
        tokio::spawn(async move { verify_live(&worker, &names[0], &names[1], &names[2]).await })
            .await;
    client.delete_indices(&[&first, &second]).await.unwrap();
    result.unwrap().unwrap();
}

async fn verify_live(
    client: &Client,
    prefix: &str,
    first: &str,
    second: &str,
) -> Result<(), Error> {
    // ApiAssertionsExampleTest::test_index_callback_identifies_the_matched_index
    // ApiAssertionsExampleTest::test_index_assertions_accept_flat_settings
    // ApiAssertionsExampleTest::an_index_assert_callback_can_count_documents
    // ApiAssertionsExampleTest::a_bound_assert_can_verify_a_document_exists
    // ApiAssertionsExampleTest::an_index_callback_requires_one_matching_index
    // ApiAssertionsExampleTest::wildcard_existence_requires_a_matching_index
    // ApiAssertionsExampleTest::document_assertions_verify_elasticsearch_documents
    // ApiAssertionsExampleTest::test_document_match_checks_work_with_a_small_result_window
    // HttpAddressedTest::test_document_assertions_check_dot_ids_without_putting_them_in_the_path
    let expression = format!("{prefix}*");
    let matching = IndexAssertions::new(client, &expression);
    matching.assert_exists(false).await?;
    assert!(matching.inspect(&[]).await.is_err());
    let mapping = json!({"properties":{"title":{"type":"text"},"rank":{"type":"integer"}}});
    let settings = json!({"index.hidden":true,"number_of_shards":1,"number_of_replicas":0,"max_result_window":1});
    client.create_index(first, &settings, &mapping).await?;
    matching.assert_exists(true).await?;
    assert!(matching.assert_exists(false).await.is_err());
    let schema = matching.inspect(&[("flat_settings", "true")]).await?;
    assert_eq!(schema.metadata().name, first);
    schema.assert_setting("number_of_shards", &json!(1))?;
    schema.assert_setting("number_of_replicas", &json!(0))?;
    let projection = matching.inspect(&[("filter_path", "*.mappings")]).await?;
    projection.assert_property_eq("title", "type", &json!("text"))?;
    assert!(projection.assert_pipeline(Some("ingest")).is_err());

    let doc = Document::new(json!({"title":"Assertion Guide","rank":1})).with_id(".");
    let collection = client.collection(first).with_refresh(Refresh::Immediate);
    collection.add(doc.clone()).await?;
    let index = IndexAssertions::new(client, first);
    index.assert_count(1).await?;
    assert!(index.assert_count(2).await.is_err());
    index
        .assert_match(&[json!({"term":{"rank":1}})], true)
        .await?;
    index
        .assert_match(&[json!({"term":{"rank":2}})], false)
        .await?;
    assert!(
        index
            .assert_match(&[json!({"term":{"rank":1}})], false)
            .await
            .is_err()
    );
    index.assert_document(&doc, true).await?;
    index
        .assert_document(&Document::new(Value::Null).with_id(".."), false)
        .await?;
    assert!(index.assert_document(&doc, false).await.is_err());

    client.create_index(second, &settings, &mapping).await?;
    matching.assert_exists(true).await?;
    assert!(matching.inspect(&[]).await.is_err());
    Ok(())
}
