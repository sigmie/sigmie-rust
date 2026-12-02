use serde_json::json;
use sigmie::{
    engine::Engine,
    semantic::{EmbedInput, EmbeddingMode, EmbeddingProvider, FieldKind, ProviderFuture, SemanticField, Strategy, VectorField, VectorPool},
    vector::{average, centroid, cosine_similarity, is_normalized, normalize},
};

use super::fakes::FakeEmbeddings;

#[test]
// PHP VectorNormalizationTest::normalizes_vector_to_unit_length
// PHP VectorNormalizationTest::handles_already_normalized_vector
// PHP VectorNormalizationTest::handles_zero_vector
// PHP VectorNormalizationTest::detects_normalized_vectors
// PHP VectorNormalizationTest::normalizes_high_dimensional_vector
// PHP VectorStrategyNormalizationTest::test_average_rejects_inconsistent_example_widths
// PHP VectorStrategyNormalizationTest::test_average_keeps_small_components_after_cancellation
// PHP VectorStrategyNormalizationTest::test_cosine_is_exact_for_identical_mixed_numeric_types
// PHP VectorStrategyNormalizationTest::test_stored_vector_components_are_json_lists
// PHP VectorStrategyNormalizationTest::cosine_similarity_stays_in_its_documented_range
// PHP VectorStrategyNormalizationTest::average_strategy_produces_normalized_vectors
// PHP VectorStrategyNormalizationTest::concatenate_strategy_preserves_normalization
// PHP VectorStrategyNormalizationTest::average_strategy_with_three_vectors
// PHP VectorStrategyNormalizationTest::concatenate_and_script_score_normalize_when_requested
// PHP VectorStrategyNormalizationTest::average_format_reads_the_only_embedding_whatever_its_key
// PHP VectorStrategyNormalizationTest::centroid_averages_vectors_that_are_not_a_list
// PHP VectorStrategyNormalizationTest::an_exact_unit_vector_is_normalized_at_zero_tolerance
// PHP VectorStrategyNormalizationTest::a_vector_keeps_its_components_when_the_keys_are_not_packed
// PHP VectorStrategyNormalizationTest::a_cosine_pairs_components_in_order
// PHP VectorStrategyNormalizationTest::identical_finite_vectors_have_cosine_one
// PHP VectorStrategyNormalizationTest::test_normalization_at_float_limits#0
// PHP VectorStrategyNormalizationTest::test_normalization_at_float_limits#1
// PHP VectorStrategyNormalizationTest::test_centroid_of_repeated_maximum_components
// PHP VectorStrategyNormalizationTest::test_average_strategy_preserves_a_finite_mean
// PHP VectorStrategyNormalizationTest::test_script_score_emits_a_list_for_keyed_embeddings
// PHP VectorStrategyNormalizationTest::test_concatenate_reads_a_keyed_embedding
fn ordered_vector_math_preserves_components_and_numeric_limits() {
    fn close(actual: &[f64], expected: &[f64]) {
        assert_eq!(actual.len(), expected.len());
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 1e-12),
            "got {actual:?}, expected {expected:?}"
        );
    }
    close(&normalize(&[3., 4., 0.]), &[0.6, 0.8, 0.]);
    close(&normalize(&[0.6, 0.8, 0.]), &[0.6, 0.8, 0.]);
    assert_eq!(normalize(&[0., 0., 0.]), vec![0.; 3]);
    assert!(is_normalized(&[0.6, 0.8], 1e-6));
    assert!(!is_normalized(&[3., 4.], 1e-6));
    assert_eq!(normalize(&[1.; 256]), vec![0.0625; 256]);
    assert!(average(&[&[1., 2.], &[3.]]).is_err());
    assert_eq!(
        average(&[&[1e16, 0.], &[3., 3.], &[-1e16, 0.]]).unwrap(),
        [1., 1.]
    );
    assert_eq!(cosine_similarity(&[1., 2.], &[1f64, 2f64]), 1.);
    assert_eq!(cosine_similarity(&[1e200, 1e200], &[1e200, 1e200]), 1.);
    assert!((-1.0..=1.0).contains(&cosine_similarity(&[1., 0.01], &[-2., -0.02])));
    assert!((cosine_similarity(&[1., 0.], &[1., 1.]) - 0.5_f64.sqrt()).abs() < 1e-12);
    assert!(is_normalized(&[1., 0.], 0.0));
    for size in [f64::MAX, f64::from_bits(1)] {
        close(&normalize(&[size, size]), &[0.5_f64.sqrt(); 2]);
    }
    assert_eq!(centroid(&[&[f64::MAX, 0.][..]; 3]).unwrap(), [1., 0.]);
    assert_eq!(average(&[&[f64::MAX][..]; 3]).unwrap(), [f64::MAX]);

    let inputs = [
        Some(vec![3., 4.]),
        None,
        Some(vec![0., 5.]),
        Some(vec![0., 0.]),
    ];
    let packed = inputs.into_iter().flatten().collect::<Vec<_>>();
    let averages = Strategy::Average.format(&packed, true).unwrap();
    let actual = averages
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_f64().unwrap())
        .collect::<Vec<_>>();
    close(&actual, &normalize(&[1., 3.]));
    assert_eq!(
        Strategy::Average.format(&packed[..1], false).unwrap(),
        json!([3.0, 4.0])
    );
    let concatenated = Strategy::Concatenate.format(&packed[..1], true).unwrap();
    assert_eq!(concatenated, json!([0.6, 0.8]));
    let exact = Strategy::ScriptScore.format(&packed, true).unwrap();
    assert_eq!(
        exact,
        json!([{"vector":[0.6,0.8]},{"vector":[0.0,1.0]},{"vector":[0.0,0.0]}])
    );
}

#[tokio::test]
// PHP VectorStrategyNormalizationTest::test_preloaded_pool_respects_normalization
// PHP VectorStrategyNormalizationTest::test_pool_batches_unique_missing_text_dimension_pairs
// PHP VectorStrategyNormalizationTest::test_unrequested_batch_results_cannot_replace_cached_queries
// PHP AiApisTest::a_null_dimension_stays_apart_from_dimension_zero
async fn vector_pool_only_populates_requested_text_and_dimension_pairs() {
    let source = FakeEmbeddings::new(4, 4, false);
    let known = EmbedInput::new("cached", Some(2));
    let none = EmbedInput::new("same", None);
    let zero = EmbedInput::new("same", Some(0));
    let mut pool = VectorPool::new(true);
    pool.seed(known.clone(), vec![3., 4.]);
    pool.fetch_many(
        &source,
        &[known.clone(), none.clone(), none.clone(), zero.clone()],
    )
    .await
    .unwrap();
    assert_eq!(pool.get(&known).unwrap(), [0.6, 0.8]);
    assert_eq!(pool.get(&none).unwrap().len(), 4);
    assert_eq!(pool.get(&zero).unwrap().len(), 1);
    {
        let calls = source.calls.lock().unwrap();
        assert_eq!(calls[0].mode, EmbeddingMode::Query);
        assert_eq!(calls[0].inputs, vec![none, zero]);
    }

    struct Extra;
    impl EmbeddingProvider for Extra {
        fn max_batch_size(&self) -> usize {
            5
        }
        fn embed_batch<'a>(
            &'a self,
            _: &'a [EmbedInput],
            _: EmbeddingMode,
        ) -> ProviderFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async { Ok(vec![vec![1., 0.], vec![0., 1.]]) })
        }
    }
    let missing = EmbedInput::new("new", Some(2));
    assert!(pool.fetch_many(&Extra, &[missing.clone()]).await.is_err());
    assert!(pool.get(&missing).is_none());
    assert_eq!(pool.get(&known).unwrap(), [0.6, 0.8]);
    let mut unnormalized = VectorPool::new(false);
    unnormalized.seed(known.clone(), vec![3., 4.]);
    assert_eq!(unnormalized.get(&known).unwrap(), [3., 4.]);
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
// PHP ApiAssertionsExampleTest::embedding_assertions_verify_elasticsearch_results
// PHP UtilityCoverageTest::semantic_field_rejects_invalid_dimensions_after_elasticsearch_hit
// PHP UtilityCoverageTest::semantic_field_rejects_invalid_accuracy_after_elasticsearch_hit
async fn one_index_blueprint_authors_and_replays_semantic_fields() {
    use sigmie::{
        Provider, Sigmie,
        engine::{Client, Document, Refresh},
        search::{Field, Mappings, Properties},
        semantic::{SemanticInput, SemanticQuery, Similarity, Strategy},
    };
    use std::{
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };

    let documents = Arc::new(FakeEmbeddings::new(32, 8, true));
    let queries = Arc::new(FakeEmbeddings::new(32, 8, true));
    let photo = "https://example.com/pirates.jpg";
    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("description", "text"),
        Field::new("photo", "image"),
        Field::combo("summary", ["title", "description"]),
    ]);
    let mut image = VectorField::accuracy(1, 32).unwrap();
    image.api = Some("catalog".into());
    image.search_api = Some("queries".into());
    image.m = Some(16);
    image.ef_construction = Some(32);
    let mut exact = VectorField::accuracy(7, 32).unwrap();
    exact.api = Some("catalog".into());
    exact.search_api = Some("queries".into());
    let mut summary = SemanticField::new("summary", [exact]);
    summary.weight = 2.;
    let fields = [SemanticField::new("photo", [image]), summary];
    for (engine, env) in [
        (Engine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (Engine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(env).unwrap(), engine).unwrap();
        let stamps = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let index_name = format!("sigmie-provider-blueprint-{}-{stamps}", std::process::id());
        let mut sigmie = Sigmie::new(client.clone());
        sigmie
            .register_api("catalog", Provider::Embeddings(documents.clone()))
            .register_api("queries", Provider::Embeddings(queries.clone()));
        let mut index = sigmie.index(&index_name, props.clone())
            .unwrap()
            .with_semantic_fields(fields.clone());
        index.replicas = 0;
        index.create().await.unwrap();
        index.merge(&[
            Document::new(json!({"title":"Ocean Adventure","description":"pirate sailing","photo":photo})).with_id("pirate"),
            Document::new(json!({"title":"Sports Car","description":"racing Ferrari","photo":"https://example.com/ferrari.jpg"})).with_id("car"),
        ],Refresh::WaitFor).await.unwrap();
        let stored = index.collect().get("pirate").await.unwrap().unwrap();
        let raw = client.get_index(&index_name).await.unwrap().unwrap();
        let physical = raw.as_object().unwrap().values().next().unwrap();
        let mappings = Mappings::from_raw(physical).unwrap();
        let replay = mappings.semantic_fields().unwrap();
        let photo_field = replay.iter().find(|field| field.path == "photo").unwrap();
        let summary = replay.iter().find(|field| field.path == "summary").unwrap();
        let vector = &photo_field.vectors[0];
        let source_key = vector.name(&photo_field.kind);
        assert_eq!(vector.dimensions, 32);
        assert_eq!(vector.m, Some(16));
        assert_eq!(vector.ef_construction, Some(32));
        assert_eq!(vector.api.as_deref(), Some("catalog"));
        assert_eq!(vector.search_api.as_deref(), Some("queries"));
        assert_eq!(
            vector.effective_similarity(&photo_field.kind),
            Similarity::Euclidean
        );
        assert_eq!(photo_field.kind, FieldKind::Image);
        assert_eq!(
            summary.kind,
            FieldKind::Combo(vec!["title".into(), "description".into()])
        );
        assert_eq!(summary.weight, 2.);
        assert_eq!(summary.vectors[0].strategy(), Strategy::ScriptScore);
        assert_eq!(stored.source["summary"], "Ocean Adventure pirate sailing");
        assert_eq!(
            stored.source["_embeddings"]["photo"][&source_key]
                .as_array()
                .unwrap()
                .len(),
            32
        );

        let mut image = SemanticQuery::new(SemanticInput::Image(photo.into()));
        image.fields = Some(vec!["photo".into()]);
        let ranking = index
            .search("")
            .semantic(&[image])
            .size(1)
            .get()
            .await
            .unwrap();
        assert_eq!(ranking.hits()[0].document.id.as_deref(), Some("pirate"));
        let mut combo = SemanticQuery::new(SemanticInput::Text("pirate sailing ocean".into()));
        combo.fields = Some(vec!["summary".into()]);
        let prepared = index
            .prepare_semantic_search(&[combo], |search, _| {
                search.no_keyword_search = true;
                search.size = 1;
            })
            .await
            .unwrap();
        assert!(
            prepared
                .body()
                .to_string()
                .contains("exact_dims32_cosine_script")
        );
        let ranking = prepared.execute(&client, &index_name).await.unwrap();
        index.delete().await.unwrap();
        assert_eq!(ranking["hits"][0]["_id"], "pirate");
        assert_eq!(ranking["semantic"], true);
        assert_eq!(
            VectorField::accuracy(1, 0).unwrap_err().to_string(),
            "Dimensions must be positive."
        );
        assert_eq!(
            VectorField::accuracy(8, 128).unwrap_err().to_string(),
            "Accuracy level must be between 1 and 7."
        );
    }
    assert!(
        documents
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.mode == EmbeddingMode::Document)
    );
    assert!(
        queries
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.mode == EmbeddingMode::Query)
    );
}

#[test]
// PHP ApiAssertionsExampleTest::test_embedding_assertion_reads_literal_dotted_names
// PHP ApiAssertionsExampleTest::embeddings_mapping_assertions_compare_boolean_values
fn embedding_mappings_resolve_literal_names_and_keep_boolean_index_flags() {
    use sigmie::search::Mappings;
    let mapping = Mappings::from_raw(&json!({"properties":{"_embeddings":{
        "type":"object","subobjects":false,
        "properties":{"product.title":{"type":"dense_vector","dims":3,"index":false}}
    }}}))
    .unwrap();
    let (field, _) = mapping
        .properties
        .resolve("_embeddings.product.title")
        .unwrap();
    assert_eq!(field.name, "product.title");
    assert_eq!(field.to_raw()["dims"], 3);
    assert_eq!(field.to_raw()["index"].as_bool(), Some(false));
}

#[tokio::test]
async fn utility_runtime_vectors_normalize_and_keep_fallback_order() {
    use serde_json::Value;
    let sv = sigmie::semantic::diversify;
    let seed = |value| json!({"_source":{"_embeddings":{"title":value}}});
    let hits = [json!({"_id":"first","_source":{"title":"First"}}),
        json!({"_id":"second","_source":{"title":"Second"}})];
    for (value, limit) in [(json!([[0.,0.]]),1),(json!([[1.,0.]]),2)] {
        assert_eq!(sv(&hits,&[seed(value)],"title",limit,0.5).unwrap(), hits[..limit]);
    }
    for (candidate, seeds) in [
        (hits[0].clone(), vec![json!({"_source":{}})]),
        (json!({"_id":"missing-source"}), vec![seed(json!([1.,0.]))]),
        (json!({"_id":"invalid-vector","_source":{"_embeddings":{"title":"invalid"}}}), vec![seed(json!([1.,0.]))]),
    ] {
        assert_eq!(sv(std::slice::from_ref(&candidate),&seeds,"title",1,0.5).unwrap(), [candidate]);
    }
    let valid_seed = [seed(json!({"vector":[1.,0.]}))];
    let alpha = json!({"_id":"alpha","_source":{"_embeddings":{"title":{"vector":[1.,0.]}}}});
    let beta = json!({"_id":"beta","_source":{"_embeddings":{"title":{"vector":[0.,1.]}}}});
    assert!(sv(&[],&valid_seed,"title",2,0.7).unwrap().is_empty());
    assert_eq!(sv(std::slice::from_ref(&alpha),&[],"title",1,0.7).unwrap(), [alpha.clone()]);
    assert_eq!(sv(&[beta.clone(),alpha.clone()],&valid_seed,"title",2,0.7).unwrap(), [alpha,beta]);

    let provider = FakeEmbeddings::new(2, 2, false);
    let mut pool = VectorPool::default();
    let cached = EmbedInput::new("cached",Some(2));
    pool.seed(cached.clone(),vec![1.,0.]);
    let normalized = EmbedInput::new("another",Some(2));
    pool.fetch_many(&provider,&[cached.clone(),normalized.clone()]).await.unwrap();
    assert_eq!(pool.get(&cached),Some(&[1.,0.][..]));
    assert_eq!(pool.get(&normalized).unwrap().len(),2);
    assert!(is_normalized(pool.get(&normalized).unwrap(),1e-6));
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls[0].inputs,[normalized]);
    assert!(centroid(&[]).unwrap().is_empty());
    assert_eq!(cosine_similarity(&[],&[1.]),0.);
    assert_eq!(cosine_similarity(&[0.],&[1.]),0.);
    assert_eq!(sigmie::vector::scale(&[1.,2.],2.),[2.,4.]);
    let raw = [vec![json!({"_id":"array"}),json!({"_source":{"title":"missing"}})],
        vec![json!({"_id":"object","_index":"utility","_score":1})]];
    let ranked = sigmie::semantic::reciprocal_rank_fusion(&raw,&[1.,2.],10,2);
    assert_eq!(ranked.iter().map(|value| &value["_id"]).collect::<Vec<&Value>>(), [&json!("object"), &json!("array")]);
    assert_eq!(ranked[0]["_score"],2./11.);
}
