use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::json;
use sigmie::{
    engine::Engine,
    semantic::{
        Classification, EmbedInput, EmbeddingMode, EmbeddingProvider, Example, FieldKind,
        ImageSource, NoopReranker, ProviderFuture, Ranking, Recommendation, Rerank, RerankProvider,
        SemanticField, Strategy, VectorField, VectorPool, fetch_image,
    },
    vector::{average, centroid, cosine_similarity, is_normalized, normalize},
};

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn crc32(text: &str) -> usize {
    let mut crc = u32::MAX;
    for byte in text.bytes() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    (!crc) as usize
}

fn vector(text: &str, dimensions: usize) -> Vec<f64> {
    let dimensions = dimensions.max(1);
    let mut vector = vec![0.001; dimensions];
    let tokens = words(text);
    for token in &tokens {
        vector[crc32(token) % dimensions] += 0.25;
    }
    let semantic_groups = [
        "accountant accounting financial finance ledger tax audit bookkeeping gaap quickbooks xero reconciliation",
        "sales selling quota revenue pipeline client prospect crm contract saas acquisition retention",
        "trainer training coach fitness workshop onboarding instructional learning wellness certification",
        "woman lady queen princess female royal crown monarch regal chess",
        "king man male",
        "web framework php laravel django python development",
        "javascript react library interfaces",
        "pirate pirates ship sailing ocean sea adventure treasure caribbean",
        "car vehicle automobile racing ferrari speed sedan",
        "basketball basket orange",
        "tennis green",
        "beach vacation puzzle",
        "motorcycle bike wheels",
        "red",
        "blue",
    ];
    for (i, group) in semantic_groups.iter().enumerate() {
        for term in group.split_whitespace() {
            if tokens.iter().any(|token| token == term) {
                vector[i % dimensions] += 4.0;
            }
        }
    }
    normalize(&vector)
}

fn decoded_filename(url: &str) -> String {
    let url = reqwest::Url::parse(url).unwrap();
    let filename = url.path().rsplit('/').next().unwrap_or_default();
    let mut bytes = filename.as_bytes().iter();
    let mut decoded = vec![];
    while let Some(&byte) = bytes.next() {
        if byte == b'%' {
            let high = (*bytes.next().unwrap() as char).to_digit(16).unwrap() as u8;
            let low = (*bytes.next().unwrap() as char).to_digit(16).unwrap() as u8;
            decoded.push(high * 16 + low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded)
        .unwrap()
        .replace(['-', '_', '.'], " ")
}

#[derive(Debug)]
struct EmbeddingCall {
    mode: EmbeddingMode,
    inputs: Vec<EmbedInput>,
    images: Vec<bool>,
    batch: bool,
}

struct FakeEmbeddings {
    default_width: usize,
    batch_limit: usize,
    clip: bool,
    calls: Mutex<Vec<EmbeddingCall>>,
}
impl FakeEmbeddings {
    fn new(default_width: usize, batch_limit: usize, clip: bool) -> Self {
        Self {
            default_width,
            batch_limit,
            clip,
            calls: Mutex::new(vec![]),
        }
    }

    async fn run(
        &self,
        inputs: &[EmbedInput],
        mode: EmbeddingMode,
        batch: bool,
    ) -> sigmie::semantic::Result<Vec<Vec<f64>>> {
        assert!(inputs.len() <= self.batch_limit);
        let sources: Vec<_> = inputs
            .iter()
            .map(|input| {
                if self.clip {
                    ImageSource::detect(&input.text)
                } else {
                    ImageSource::Text(&input.text)
                }
            })
            .collect();
        self.calls.lock().unwrap().push(EmbeddingCall {
            mode,
            inputs: inputs.to_vec(),
            images: sources.iter().map(ImageSource::is_image).collect(),
            batch,
        });

        let mut embeddings = vec![];
        for (input, source) in inputs.iter().zip(sources) {
            let text = match source {
                ImageSource::Url(url) => decoded_filename(url),
                ImageSource::File(_) | ImageSource::Encoded { .. } => {
                    let bytes = fetch_image(&input.text).await?;
                    let hash = ring::digest::digest(&ring::digest::SHA256, &bytes);
                    match &hash.as_ref()[..8] {
                        [0xe8, 0xef, 0xb9, 0xce, 0xa1, 0x5e, 0xb8, 0x19] => {
                            "basketball orange basket".into()
                        }
                        [0x15, 0xf8, 0x73, 0x87, 0x24, 0xbe, 0x87, 0x93] => "tennis green".into(),
                        _ => "data image".into(),
                    }
                }
                ImageSource::Text(text) => text.to_owned(),
            };
            embeddings.push(vector(
                &text,
                input.dimensions.unwrap_or(self.default_width),
            ));
        }
        Ok(embeddings)
    }
}
impl EmbeddingProvider for FakeEmbeddings {
    fn max_batch_size(&self) -> usize {
        self.batch_limit
    }

    fn embed<'a>(
        &'a self,
        input: &'a EmbedInput,
        mode: EmbeddingMode,
    ) -> ProviderFuture<'a, Vec<f64>> {
        Box::pin(async move {
            Ok(self
                .run(std::slice::from_ref(input), mode, false)
                .await?
                .remove(0))
        })
    }

    fn embed_batch<'a>(
        &'a self,
        inputs: &'a [EmbedInput],
        mode: EmbeddingMode,
    ) -> ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(self.run(inputs, mode, true))
    }
}

#[derive(Default)]
struct FakeReranker(Mutex<Vec<(Vec<String>, String, Option<usize>)>>);
impl RerankProvider for FakeReranker {
    fn rerank<'a>(
        &'a self,
        documents: &'a [String],
        query: &'a str,
        top_k: Option<usize>,
    ) -> ProviderFuture<'a, Vec<Ranking>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .push((documents.to_vec(), query.into(), top_k));
            if documents.is_empty() || top_k == Some(0) {
                return Ok(vec![]);
            }
            let tokens = words(query);
            let mut ranked: Vec<_> = documents
                .iter()
                .enumerate()
                .map(|(index, document)| {
                    let words = words(document);
                    let overlap =
                        tokens.iter().filter(|token| words.contains(token)).count() as f64;
                    let length = words.len() as f64;
                    Ranking {
                        index,
                        score: (overlap + length / (1000. + length)) / (tokens.len() as f64 + 1.),
                    }
                })
                .collect();
            ranked.sort_by(|a, b| b.score.total_cmp(&a.score));
            if let Some(top_k) = top_k {
                ranked.truncate(top_k);
            }
            Ok(ranked)
        })
    }
}

#[tokio::test]
// PHP AiApisTest::test_batch_dimensions_match_the_fake_request
// PHP AiApisTest::test_fake_embeddings_distinguish_zero_from_an_empty_input
// PHP AiApisTest::test_fake_rerank_scores_fit_the_provider_range
// PHP AiApisTest::test_fake_reranker_matches_zero_as_a_token
// PHP AiApisTest::test_scalar_embedding_batch_items_use_the_default_dimensions
// PHP ImageSearchCorrectnessTest::test_clip_fake_embeds_literal_and_escaped_image_filenames_identically
// PHP ImageSearchCorrectnessTest::a_clip_embed_records_the_call
async fn deterministic_fakes_keep_dimensions_tokens_and_image_identity() {
    let model = FakeEmbeddings::new(384, 8, false);
    let vectors = model
        .embed_batch(
            &[
                EmbedInput::new("guide", Some(256)),
                EmbedInput::new("", Some(16)),
                EmbedInput::new("0", Some(16)),
                EmbedInput::new("default", None),
            ],
            EmbeddingMode::Document,
        )
        .await
        .unwrap();
    assert_eq!(
        vectors.iter().map(Vec::len).collect::<Vec<_>>(),
        [256, 16, 16, 384]
    );
    assert_ne!(vectors[1], vectors[2]);
    assert!(vectors.iter().all(|v| is_normalized(v, 1e-12)));

    let model = FakeEmbeddings::new(512, 8, true);
    let paths = [
        "https://example.com/voilier-étoile.png",
        "https://example.com/voilier-%C3%A9toile.png",
    ];
    let inputs = paths.map(|path| EmbedInput::new(path, Some(32)));
    let out = model
        .embed_batch(&inputs, EmbeddingMode::Query)
        .await
        .unwrap();
    assert_eq!(out[0], out[1]);
    {
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls[0].mode, EmbeddingMode::Query);
        assert_eq!(calls[0].inputs, inputs);
    }

    let reranker = FakeReranker::default();
    let result = reranker
        .rerank(&["red book".into(), "red".into()], "red book", None)
        .await
        .unwrap();
    assert!(result[0].score <= 1. && result[0].score > result[1].score);
    let result = reranker
        .rerank(&["empty".into(), "0".into()], "0", None)
        .await
        .unwrap();
    assert_eq!(
        result.iter().map(|rank| rank.index).collect::<Vec<_>>(),
        [1, 0]
    );
}

#[tokio::test]
// PHP ClassificationTest::centroid_based_classification
async fn independent_examples_contribute_to_each_centroid() {
    let provider = FakeEmbeddings::new(384, 2, false);
    let mut classification = Classification::default();
    classification
        .labels(["accountant", "trainer", "sales"])
        .examples([
            Example::new("accountant", "financial reporting ledger tax"),
            Example::new("accountant", "bookkeeping gaap xero analysis"),
            Example::new("accountant", "senior accountant financial reporting"),
            Example::new("trainer", "coach trainer fitness personal training"),
            Example::new("trainer", "onboarding workshops instructional learning"),
            Example::new("sales", "account executive sales client retention"),
            Example::new("sales", "sales pipeline quota revenue experienced"),
        ]);
    for (label, input) in [
        (
            "accountant",
            "accountant bookkeeping reconciliation financial",
        ),
        ("trainer", "trainer wellness coach strength training"),
        ("sales", "outside sales client acquisition sales quota"),
    ] {
        let result = classification
            .input(input)
            .classify(&provider)
            .await
            .unwrap();
        assert_eq!(result.label, label);
        assert!(result.confidence > 0.7);
    }
    assert!(
        provider
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.inputs.len() <= 2)
    );
}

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

#[test]
// PHP RecommendationsCorrectnessTest::test_a_zero_rank_window_returns_no_recommendations
// PHP RecommendationsCorrectnessTest::test_changing_only_the_rrf_constant_keeps_the_default_candidate_window
// PHP RecommendationsCorrectnessTest::rrf_rank_window_sets_the_size_of_each_seed_search
// PHP RecommendationsCorrectnessTest::make_returns_a_search_when_seed_is_missing
// PHP RecommendationsCorrectnessTest::a_seed_without_embeddings_returns_no_hits
fn recommendation_seed_plans_preserve_windows_and_missing_data() {
    let vector = VectorField::accuracy(3, 128).unwrap();
    let name = vector.name(&FieldKind::Text);
    let fields = [SemanticField::new("title", [vector])];
    let seed = json!({"_id":"seed","_source":{"_embeddings":{"title":{name:vec![0.1;128]}}}});
    let no_vectors = json!({"_id":"seed","_source":{"title":"empty"}});
    let mut recommendation = Recommendation {
        fields: vec![("title".into(), 1.)],
        seed_ids: vec!["seed".into()],
        top_k: 5,
        rank_constant: 80,
        ..Default::default()
    };
    assert_eq!(
        recommendation
            .seed_searches(Engine::Elasticsearch, &fields, std::slice::from_ref(&seed))
            .unwrap()[0]["size"],
        50
    );
    assert!(
        recommendation
            .seed_searches(Engine::Elasticsearch, &fields, &[no_vectors])
            .unwrap()
            .is_empty()
    );
    assert!(
        recommendation
            .make(Engine::Elasticsearch, &fields, &[])
            .unwrap()["query"]
            .get("match_none")
            .is_some()
    );
    for window in [Some(7), Some(0)] {
        recommendation.rank_window = window;
        let plans = recommendation
            .seed_searches(Engine::Elasticsearch, &fields, std::slice::from_ref(&seed))
            .unwrap();
        if window == Some(0) {
            assert!(plans.is_empty());
        } else {
            assert_eq!(plans[0]["size"], 7);
        }
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
// PHP ImageSearchTest::define_image_field_with_semantic_embeddings
// PHP ImageSearchTest::index_documents_with_image_urls
// PHP ImageSearchTest::index_documents_with_base64_images
// PHP ImageSearchTest::image_to_image_search_using_query_string
// PHP ImageSearchTest::direct_query_image_vector_searches_elasticsearch_image_field
// PHP ImageSearchTest::query_image_scoped_to_non_vector_field_matches_nothing
// PHP ImageSearchTest::text_to_image_search_with_clip
// PHP ImageSearchTest::multiple_images_field_gallery
// PHP ImageSearchTest::nested_image_fields
// PHP ImageSearchTest::mixed_text_and_image_semantic_fields
// PHP ImageSearchTest::api_isolation_different_apis_for_text_vs_image
// PHP ImageSearchTest::image_field_without_semantic_stores_raw_value
// PHP AiApisTest::multiple_apis_are_isolated_in_search
// PHP AiApisTest::document_processor_uses_correct_apis_for_each_field
// PHP AiApisTest::separate_api_for_indexing_and_searching
// PHP EmbeddingsStorageTest::embeddings_are_stored_and_retrieved_correctly_per_field
// PHP ImageSearchTest::comprehensive_text_to_image_search
// PHP ImageSearchTest::ecommerce_product_search_with_text_to_image
// PHP ImageSearchTest::multimodal_document_with_text_and_images
// PHP EmbeddingsStorageTest::embeddings_use_md5_keys_for_field_identification
// PHP EmbeddingsTest::vectorize_documents
async fn deterministic_multimodal_documents_search_on_both_engines() {
    use sigmie::{
        engine::{Client, Document, Refresh},
        search::{Field, Properties, Search, analysis::Analysis},
        semantic::{SemanticInput, SemanticQuery, SemanticSearch, embedding_mapping},
    };
    use std::{
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };
    let text = Arc::new(FakeEmbeddings::new(32, 8, false));
    let clips = Arc::new(FakeEmbeddings::new(32, 8, true));
    let search_clips = FakeEmbeddings::new(32, 8, true);
    let pirate = "https://example.com/pirates-sailing.jpg";
    let sports = "https://example.com/tennis-green.jpg";
    let red_car = "https://example.com/red_car.png";
    let queen = "https://example.com/royal_queen.jpg";
    let base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aMSIAAAAASUVORK5CYII=";
    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("description", "text"),
        Field::new("in_stock", "boolean"),
        Field::new("price", "float"),
        Field::combo("searchable", ["title", "description"]),
        Field::new("photo", "image"),
        Field::new("gallery", "image"),
        Field::new("raw_photo", "image"),
        Field::container(
            "items",
            "nested",
            Properties::new([Field::new("thumbnail", "image")]),
        ),
    ]);
    let mut image = VectorField::accuracy(1, 32).unwrap();
    image.api = Some("clip-document".into());
    image.search_api = Some("clip-query".into());
    let mut word = VectorField::accuracy(1, 32).unwrap();
    word.api = Some("text".into());
    let mut photo = SemanticField::new("photo", [image.clone()]);
    photo.kind = FieldKind::Image;
    let mut gallery = SemanticField::new("gallery", [image.clone()]);
    gallery.kind = FieldKind::Image;
    let mut thumbnail = SemanticField::new("items.thumbnail", [image]);
    thumbnail.kind = FieldKind::Image;
    let fields = vec![
        SemanticField::new("title", [word.clone()]),
        SemanticField::new("description", [word.clone()]),
        SemanticField::new("searchable", [word]),
        photo,
        gallery,
        thumbnail,
    ];

    for (engine, env) in [
        (Engine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (Engine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(env).unwrap(), engine).unwrap();
        let stamps = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let index = format!("sigmie-provider-images-{}-{stamps}", std::process::id());
        let mut body = Analysis::default()
            .try_index_body_for(&props, 1, 0, engine)
            .unwrap();
        body["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine).unwrap();
        if engine == Engine::OpenSearch {
            body["settings"]["knn"] = json!(true);
        }
        client.put_index(&index, &body).await.unwrap();
        let collection = client
            .collection(&index)
            .with_properties(props.clone())
            .with_semantic_fields(fields.clone())
            .with_embedding_provider("text", text.clone())
            .with_embedding_provider("clip-document", clips.clone())
            .with_refresh(Refresh::WaitFor);
        collection
            .merge(&[
                Document::new(json!({"title":"Ocean sailing adventure","photo":pirate,
                "gallery":[pirate,sports],"items":[{"thumbnail":pirate}],"raw_photo":red_car,
                "description":"Treasure sea and ocean", "in_stock":true,"price":49.99}))
                .with_id("pirate"),
                Document::new(json!({"title":"Fast racing Ferrari","photo":red_car,
                "gallery":[red_car,sports],"items":[{"thumbnail":red_car}],
                "description":"Red sports car automobile", "in_stock":true,"price":89.99}))
                .with_id("car"),
                Document::new(json!({"title":"Royal crown queen","photo":queen,"description":"chess royal monarch",
                    "in_stock":false,"price":199.99})).with_id("queen"),
                Document::new(json!({"title":"Pixel","photo":base64})).with_id("encoded"),
            ])
            .await
            .unwrap();
        let stored = collection.get_many(&["pirate", "encoded"]).await.unwrap();
        assert_eq!(stored[0].source["raw_photo"], red_car);
        assert!(stored[0].source["_embeddings"].get("raw_photo").is_none());
        for name in ["title", "description", "searchable", "photo", "gallery"] {
            let item = &stored[0].source["_embeddings"][name];
            assert_eq!(
                item.as_object()
                    .unwrap()
                    .values()
                    .next()
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                32
            );
        }
        assert!(stored[0].source["_embeddings"]["items"]["thumbnail"].is_object());
        assert_eq!(stored[1].source["photo"], base64);
        assert!(stored[1].source["_embeddings"]["photo"].is_object());
        collection
            .merge(&[Document::new(json!({"title":"Pixel"})).with_id("repeated")])
            .await
            .unwrap();
        let repeated = collection.get("repeated").await.unwrap().unwrap();
        let name = fields[0].vectors[0].name(&FieldKind::Text);
        assert!(
            name.starts_with("m")
                && name.contains("_efc")
                && name.contains("_dims32_cosine_concat")
        );
        assert_eq!(
            stored[1].source["_embeddings"]["title"][&name],
            repeated.source["_embeddings"]["title"][&name]
        );

        let mut request = Search::new(&props);
        request.engine = engine;
        request.no_keyword_search = true;
        request.size = 1;
        let vectors = SemanticSearch {
            engine,
            ..Default::default()
        };
        let apis = HashMap::from([
            ("text".into(), text.as_ref() as &dyn EmbeddingProvider),
            ("clip-query".into(), &search_clips as &dyn EmbeddingProvider),
        ]);
        let mut queries = vec![
            (
                SemanticInput::Image(pirate.to_owned()),
                "photo",
                Some("pirate"),
            ),
            (
                SemanticInput::Text("pirates adventure sailing".into()),
                "photo",
                Some("pirate"),
            ),
            (
                SemanticInput::Text("fast car racing".into()),
                "title",
                Some("car"),
            ),
            (
                SemanticInput::Image(pirate.to_owned()),
                "items.thumbnail",
                Some("pirate"),
            ),
            (SemanticInput::Image(pirate.to_owned()), "raw_photo", None),
            (
                SemanticInput::Image(pirate.to_owned()),
                "gallery",
                Some("pirate"),
            ),
            (
                SemanticInput::Text("royal chess".into()),
                "photo",
                Some("queen"),
            ),
        ];
        let direct = search_clips
            .embed(&EmbedInput::new(pirate, Some(32)), EmbeddingMode::Query)
            .await
            .unwrap();
        queries.push((SemanticInput::Vector(direct), "photo", Some("pirate")));
        let mut results = vec![];
        for (input, field, expected) in queries {
            let mut query = SemanticQuery::new(input);
            query.fields = Some(vec![field.into()]);
            let plan = vectors
                .make_request(
                    &request,
                    &fields,
                    &[query],
                    &apis,
                    &mut HashMap::new(),
                    false,
                )
                .await
                .unwrap();
            let response = client.search(&index, &plan).await.unwrap();
            results.push((
                field,
                response.raw()["hits"]["hits"][0]["_id"]
                    .as_str()
                    .map(str::to_owned),
                expected,
            ));
        }
        let mut multimodal =
            SemanticQuery::new(SemanticInput::Text("sailing pirates treasure".into()));
        multimodal.fields = Some(vec![
            "photo".into(),
            "title".into(),
            "description".into(),
            "searchable".into(),
        ]);
        let body = vectors
            .make_request(
                &request,
                &fields,
                &[multimodal],
                &apis,
                &mut HashMap::new(),
                false,
            )
            .await
            .unwrap();
        let mixed = client.search(&index, &body).await.unwrap();
        assert_eq!(mixed.raw()["hits"]["hits"][0]["_id"], "pirate");

        request.filter_clauses = vec![
            json!({"term":{"in_stock":true}}),
            json!({"range":{"price":{"lte":100}}}),
        ];
        let mut product = SemanticQuery::new(SemanticInput::Text("Ferrari automobile".into()));
        product.fields = Some(vec!["photo".into()]);
        let body = vectors
            .make_request(
                &request,
                &fields,
                &[product],
                &apis,
                &mut HashMap::new(),
                false,
            )
            .await
            .unwrap();
        let recommended = client.search(&index, &body).await.unwrap();
        assert_eq!(recommended.raw()["hits"]["hits"][0]["_id"], "car");

        client.delete_index(&index).await.unwrap();
        for (field, actual, expected) in results {
            assert_eq!(actual.as_deref(), expected, "{field} on {engine:?}");
        }
    }
    let text = text.calls.lock().unwrap();
    assert!(
        text.iter()
            .flat_map(|call| &call.inputs)
            .all(|item| !ImageSource::detect(&item.text).is_image())
    );
    let docs = clips.calls.lock().unwrap();
    assert!(docs.iter().all(|call| call.mode == EmbeddingMode::Document));
    assert!(
        docs.iter()
            .flat_map(|call| &call.inputs)
            .any(|item| item.text == sports)
    );
    assert!(
        search_clips
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.mode == EmbeddingMode::Query)
    );
}

#[tokio::test]
// PHP ImageSearchCorrectnessTest::a_clip_image_source_embeds_the_decoded_bytes
// PHP ImageSearchTest::image_preprocessing_resizes_to_224px
async fn image_preprocessing_is_independent_of_base64_form() {
    use base64::{Engine as _, engine::general_purpose};
    use image::{DynamicImage, GenericImageView, ImageFormat, Rgb, RgbImage};
    use sigmie::semantic::resize_image;
    use std::io::Cursor;
    let pixels = DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 300, Rgb([100, 50, 0])));
    let mut raw = Cursor::new(Vec::new());
    pixels.write_to(&mut raw, ImageFormat::Png).unwrap();
    let data = raw.into_inner();
    let thumb = resize_image(&data, 224).unwrap();
    assert_eq!(
        image::load_from_memory(&thumb).unwrap().dimensions(),
        (224, 112)
    );
    let payload = general_purpose::STANDARD.encode(&data);
    let model = FakeEmbeddings::new(32, 8, true);
    for header in [
        "",
        "data:image/png;base64,",
        "data:image/PNG;base64,",
        "data:image/png;charset=utf-8;base64,",
    ] {
        let input = EmbedInput::new(format!("{header}{payload}"), Some(32));
        assert_eq!(fetch_image(&input.text).await.unwrap(), data);
        assert_eq!(
            model.embed(&input, EmbeddingMode::Document).await.unwrap(),
            vector("data image", 32)
        );
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
// PHP RecommendationsTest::test_default_recommendation_window_fits_the_search_result_limit
// PHP RecommendationsTest::fusion
// PHP RecommendationsTest::make_builds_elasticsearch_search_and_empty_recommendations_return_no_hits
// PHP RecommendationsTest::test_recommendations_return_the_source_without_stored_vectors
// PHP RecommendationsCorrectnessTest::hits_excludes_a_seed_id_that_contains_a_quote
// PHP RerankerTest::semantic_reranker_reorders_elasticsearch_hits
// PHP RerankerTest::new_rerank_accepts_raw_elasticsearch_hits
// PHP RerankerTest::semantic_reranker_leaves_empty_elasticsearch_results_untouched
// PHP RerankerTest::semantic_reranker_leaves_blank_queries_untouched
// PHP RerankerTest::new_rerank_leaves_empty_elasticsearch_hits_untouched
// PHP RerankerTest::rerank_threshold
// PHP RerankerTest::rerank_scores_returned_hits_without_a_total
// PHP RerankerTest::semantic_reranker_formats_array_semantic_fields_from_elasticsearch_hits
// PHP ApiAssertionsExampleTest::rerank_assertions_verify_elasticsearch_results
async fn live_recommendations_and_reranking_keep_engine_identity_and_scores() {
    use sigmie::{
        engine::{Client, Document, Refresh},
        search::{Field, Properties, analysis::Analysis},
        semantic::embedding_mapping,
    };
    use std::{
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };
    let provider = Arc::new(FakeEmbeddings::new(128, 8, false));
    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("category", "keyword"),
        Field::new("price", "integer"),
        Field::new("experience", "text"),
    ]);
    let fields = [
        SemanticField::new("title", [VectorField::accuracy(1, 128).unwrap()]),
        SemanticField::new("category", [VectorField::accuracy(4, 128).unwrap()]),
    ];
    let seed = "seed\"quoted";
    for (engine, env) in [
        (Engine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (Engine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(env).unwrap(), engine).unwrap();
        let stamps = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let index = format!("sigmie-provider-rank-{}-{stamps}", std::process::id());
        let mut body = Analysis::default()
            .try_index_body_for(&props, 1, 0, engine)
            .unwrap();
        body["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine).unwrap();
        if engine == Engine::OpenSearch {
            body["settings"]["knn"] = json!(true);
        }
        client.put_index(&index, &body).await.unwrap();
        let collection = client
            .collection(&index)
            .with_properties(props.clone())
            .with_semantic_fields(fields.clone())
            .with_embedding_provider("default", provider.clone())
            .with_refresh(Refresh::WaitFor);
        collection.merge(&[
            Document::new(json!({"title":"Notebook","category":"stationery","price":80})).with_id(seed),
            Document::new(json!({"title":"Notebook refill","category":"stationery","price":30})).with_id("refill"),
            Document::new(json!({"title":"Laptop case","category":"electronics","price":100})).with_id("case"),
            Document::new(json!({"title":"Wireless Earbuds","category":"electronics","price":150})).with_id("wireless-earbuds"),
            Document::new(json!({"title":"Wireless Earbuds 2","category":"electronics","price":150})).with_id("wireless-earbuds-2"),
            Document::new(json!({"title":"Wireless Earbuds 3","category":"electronics","price":150})).with_id("wireless-earbuds-3"),
            Document::new(json!({"title":"Laravel PHP web framework","category":"software","experience":[
                "Staff Engineer at Sigmie from 2020 to 2024 in Search: Built Elasticsearch relevance",
                "Developer at Acme from 2018 to 2020: Built Laravel APIs"]})).with_id("php"),
            Document::new(json!({"title":"React JavaScript library","category":"software"})).with_id("react"),
            Document::new(json!({"title":"Django Python web framework","category":"software"})).with_id("django"),
        ]).await.unwrap();

        let recommendation = Recommendation {
            fields: vec![("title".into(), 1.)],
            seed_ids: vec![seed.into()],
            top_k: 1001,
            filter: json!({"term":{"category":"stationery"}}),
            ..Default::default()
        };
        let seed_doc = collection.get(seed).await.unwrap().unwrap();
        let stored_seed = json!({"_id":seed,"_source":seed_doc.source});
        let make = recommendation
            .make(engine, &fields, &[stored_seed])
            .unwrap();
        assert_eq!(make["size"], 1001);
        let planned = client.search(&index, &make).await.unwrap();
        assert_eq!(planned.raw()["hits"]["hits"][0]["_id"], "refill");
        let matches = recommendation.hits(&client, &index, &fields).await.unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["_id"], "refill");
        assert!(matches[0]["_source"].get("_embeddings").is_none());
        assert!(
            Recommendation::default()
                .hits(&client, &index, &fields)
                .await
                .unwrap()
                .is_empty()
        );
        let mut fusion = Recommendation {
            fields: vec![("category".into(), 2.), ("title".into(), 1.)],
            seed_ids: vec!["wireless-earbuds".into()],
            top_k: 2,
            rank_window: Some(10),
            mmr_lambda: Some(0.1),
            filter: json!({"terms":{"category":["electronics"]}}),
            ..Default::default()
        };
        for mmr in [Some(0.1), None] {
            fusion.mmr_lambda = mmr;
            let hits = fusion.hits(&client, &index, &fields).await.unwrap();
            assert_eq!(hits.len(), 2);
            assert!(hits.iter().all(|hit| hit["_id"] != "wireless-earbuds"));
            if mmr.is_none() {
                assert!(hits.iter().all(|hit| {
                    hit["_id"]
                        .as_str()
                        .unwrap()
                        .starts_with("wireless-earbuds-")
                }));
            }
        }

        let engine_hits = client
            .search(&index, &json!({"query":{"term":{"category":"software"}}}))
            .await
            .unwrap();
        let mut response = engine_hits.raw().clone();
        let docs = response["hits"]["hits"].as_array().unwrap().clone();
        let reranker = FakeReranker::default();
        let rank = Rerank {
            query: Some("web framework".into()),
            fields: vec!["title".into()],
            top_k: 2,
        };
        let ranked = rank.run(&docs, &reranker).await.unwrap();
        assert_eq!(ranked.len(), 2);
        assert!(
            ranked
                .iter()
                .all(|hit| matches!(hit["_id"].as_str(), Some("php" | "django")))
        );
        let expected = ranked.iter().find(|hit| hit["_id"] == "php").unwrap();
        assert_eq!(
            expected["_score"],
            docs.iter().find(|hit| hit["_id"] == "php").unwrap()["_score"]
        );
        assert!(expected["_rerank_score"].is_f64());
        response["hits"].as_object_mut().unwrap().remove("total");
        rank.rerank_response(&mut response, &reranker, 0.5)
            .await
            .unwrap();
        assert_eq!(response["hits"]["hits"].as_array().unwrap().len(), 2);
        let mut empty = json!({"hits":{"hits":[]}});
        assert!(rank.run(&[], &reranker).await.unwrap().is_empty());
        rank.rerank_response(&mut empty, &reranker, 0.)
            .await
            .unwrap();
        assert_eq!(empty, json!({"hits":{"hits":[]}}));
        let blank = Rerank {
            query: Some("   ".into()),
            ..Default::default()
        };
        assert_eq!(blank.run(&docs, &reranker).await.unwrap(), docs);
        let mut response = engine_hits.raw().clone();
        let untouched = response.clone();
        blank
            .rerank_response(&mut response, &reranker, 0.)
            .await
            .unwrap();
        assert_eq!(response, untouched);
        let only_php = docs.into_iter().find(|hit| hit["_id"] == "php").unwrap();
        let mut legacy = json!({"hits":{"hits":[only_php]}});
        Rerank {
            query: Some("search relevance".into()),
            fields: vec!["experience".into()],
            top_k: 1,
        }
        .rerank_response(&mut legacy, &reranker, 0.)
        .await
        .unwrap();
        {
            let calls = reranker.0.lock().unwrap();
            let payload = &calls.last().unwrap().0[0];
            assert!(
                payload.contains(
                    "Staff Engineer at Sigmie from 2020 to 2024: Built Elasticsearch relevance"
                )
            );
            assert!(payload.contains("Developer at Acme from 2018 to 2020: Built Laravel APIs"));
        }
        client.delete_index(&index).await.unwrap();
    }
}

#[tokio::test]
// PHP RerankerTest::noop_honors_the_requested_result_limit
// PHP RerankerTest::rerank_sends_plain_strings_from_a_semantic_array
// PHP RerankerTest::reranking_accepts_nested_arrays_of_text
async fn reranker_keeps_existing_order_for_noop_and_formats_nested_inputs() {
    let source = json!({"experience":["Artist",["Graphic Design","Creative Director"]]});
    let hits = [
        json!({"_id":"1","_source":source}),
        json!({"_id":"2","_source":{"experience":"Other"}}),
    ];
    let plan = Rerank {
        query: Some("drawing".into()),
        fields: vec!["experience".into()],
        top_k: 1,
    };
    let ranked = plan.run(&hits, &NoopReranker).await.unwrap();
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0]["_id"], "1");
    assert_eq!(ranked[0]["_rerank_score"], 0.);
    let fake = FakeReranker::default();
    let mut response = json!({"hits":{"hits":hits}});
    plan.rerank_response(&mut response, &fake, 0.)
        .await
        .unwrap();
    assert_eq!(
        fake.0.lock().unwrap()[0].0[0],
        "experience: Artist | Graphic Design | Creative Director | "
    );
}

#[tokio::test]
// PHP ClassificationTest::test_vector_scores"large finite vectors"
// PHP ClassificationTest::test_vector_scores"different dimensions"
// PHP ClassificationTest::test_no_eligible_examples"empty examples"
// PHP ClassificationTest::test_no_eligible_examples"no matching label"
// PHP ClassificationTest::test_no_eligible_examples"empty allowlist"
async fn classification_scores_only_eligible_examples_with_finite_confidence() {
    struct Fixed<'a> {
        vectors: &'a [&'a [f64]; 2],
        calls: Mutex<Vec<String>>,
    }
    impl EmbeddingProvider for Fixed<'_> {
        fn max_batch_size(&self) -> usize {
            1
        }
        fn embed_batch<'a>(
            &'a self,
            inputs: &'a [EmbedInput],
            _: EmbeddingMode,
        ) -> ProviderFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .extend(inputs.iter().map(|input| input.text.clone()));
                Ok(inputs
                    .iter()
                    .map(|input| self.vectors[usize::from(input.text == "query")].to_vec())
                    .collect())
            })
        }
    }

    for (example, query, expected) in [
        (
            [1e200, 0.].as_slice(),
            [1e200, 1e200].as_slice(),
            0.5_f64.sqrt(),
        ),
        ([1.].as_slice(), [1., 0.].as_slice(), 0.),
    ] {
        let adapter = Fixed {
            vectors: &[example, query],
            calls: Mutex::new(vec![]),
        };
        let mut plan = Classification::default();
        plan.input("query")
            .examples([Example::new("pet", "example")]);
        let result = plan.classify(&adapter).await.unwrap();
        assert_eq!(result.label, "pet");
        assert!((result.confidence - expected).abs() < 1e-12);
        assert_eq!(*adapter.calls.lock().unwrap(), ["example", "query"]);
    }
    let adapter = Fixed {
        vectors: &[&[1., 0.], &[1., 0.]],
        calls: Mutex::new(vec![]),
    };
    for (labels, examples) in [
        (vec!["pet"], vec![]),
        (vec!["other"], vec![Example::new("pet", "example")]),
        (vec![], vec![Example::new("pet", "example")]),
    ] {
        let mut plan = Classification::default();
        plan.input("query").labels(labels).examples(examples);
        assert!(plan.classify(&adapter).await.is_err());
    }
    assert!(adapter.calls.lock().unwrap().is_empty());
}

#[tokio::test]
// PHP ImageSearchTest::local_image_path
// PHP ImageSearchTest::error_handling_for_invalid_image_sources
// PHP ImageSearchCorrectnessTest::a_file_finfo_cannot_read_is_not_an_image
async fn supported_image_sources_reject_invalid_local_content() {
    use base64::{Engine as _, engine::general_purpose};
    use sigmie::semantic::SemanticError;
    use std::time::{SystemTime, UNIX_EPOCH};

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "sigmie-native-image-{}-{stamp}.gif",
        std::process::id()
    ));
    let gif = general_purpose::STANDARD
        .decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
        .unwrap();
    std::fs::write(&path, &gif).unwrap();
    let source = path.to_str().unwrap();
    assert!(matches!(ImageSource::detect(source), ImageSource::File(_)));
    assert_eq!(fetch_image(source).await.unwrap(), gif);
    let provider = FakeEmbeddings::new(32, 8, true);
    let stored = provider
        .embed(&EmbedInput::new(source, Some(32)), EmbeddingMode::Document)
        .await
        .unwrap();
    assert_eq!(stored, vector("data image", 32));
    std::fs::write(&path, "not an image").unwrap();
    assert!(matches!(
        fetch_image(source).await,
        Err(SemanticError::Image(_))
    ));
    std::fs::remove_file(&path).unwrap();
    for invalid in [source, "not-a-url-base64-or-file"] {
        assert!(matches!(
            fetch_image(invalid).await,
            Err(SemanticError::Image(_))
        ));
    }
}

#[tokio::test]
#[ignore = "requires openssl for a disposable self-signed loopback endpoint"]
// PHP ImageSearchCorrectnessTest::an_image_host_with_an_untrusted_certificate_is_refused
async fn image_tls_certificate_verification_cannot_be_bypassed() {
    use sigmie::semantic::SemanticError;
    use std::{
        net::{TcpListener, TcpStream},
        process::{Command, Stdio},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "sigmie-provider-tls-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&dir).unwrap();
    let generated = Command::new("openssl")
        .current_dir(&dir)
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-keyout",
            "key.pem",
            "-out",
            "cert.pem",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(generated.success());
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = reserved.local_addr().unwrap();
    drop(reserved);
    let mut tls = Command::new("openssl")
        .current_dir(&dir)
        .args([
            "s_server",
            "-accept",
            &addr.to_string(),
            "-cert",
            "cert.pem",
            "-key",
            "key.pem",
            "-quiet",
            "-www",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let ready = (0..100).any(|_| {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(10)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
        false
    });
    let outcome = if ready {
        Some(fetch_image(&format!("https://{addr}/photo.jpg")).await)
    } else {
        None
    };
    tls.kill().unwrap();
    tls.wait().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let error = outcome.expect("TLS endpoint did not start").unwrap_err();
    assert!(
        matches!(&error, SemanticError::Transport(error) if {
            let diagnostic = format!("{error:?}");
            diagnostic.contains("InvalidCertificate") || diagnostic.contains("UnknownIssuer")
        }),
        "{error:?}"
    );
}

#[tokio::test]
// PHP ImageSearchTest::image_helper_exception_paths_are_backed_by_elasticsearch_hits"invalid content"
// PHP ImageSearchTest::image_helper_exception_paths_are_backed_by_elasticsearch_hits"invalid url"
// PHP ImageSearchTest::image_helper_exception_paths_are_backed_by_elasticsearch_hits"missing url"
async fn image_helpers_reject_http_errors_and_non_image_content() {
    use sigmie::semantic::{SemanticError, resize_image};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    assert!(matches!(
        resize_image(b"not image content", 224),
        Err(SemanticError::Image(_))
    ));
    assert!(!ImageSource::detect(&"not-base64!".repeat(20)).is_image());
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        for (request, status) in [("/missing", "404 Not Found"), ("/html", "200 OK")] {
            let (mut client, _) = socket.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert!(first.starts_with(&format!("GET {request} ")));
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            write!(client,"HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: 4\r\nConnection: close\r\n\r\nhtml").unwrap();
        }
    });
    let missing = fetch_image(&format!("http://{address}/missing"))
        .await
        .unwrap_err();
    assert!(
        matches!(missing,SemanticError::Transport(error) if error.status().is_some_and(|code|code==404))
    );
    let invalid = fetch_image(&format!("http://{address}/html"))
        .await
        .unwrap_err();
    assert!(matches!(invalid, SemanticError::Image(_)));
    worker.join().unwrap();
}

#[test]
// PHP RecommendationsCorrectnessTest::hits_sends_the_accuracy_7_vector
fn recommendation_seed_plans_pass_exact_vectors_through_to_script_score() {
    let v = VectorField::accuracy(7, 256).unwrap();
    let name = v.name(&FieldKind::Text);
    let seed = json!({"_id":"seed","_source":{"_embeddings":{"title":{name:[{"vector":vec![0.25;256]}]}}}});
    let recommendation = Recommendation {
        fields: vec![("title".into(), 1.)],
        seed_ids: vec!["seed".into()],
        top_k: 2,
        ..Default::default()
    };
    for engine in [Engine::Elasticsearch, Engine::OpenSearch] {
        let fields = [SemanticField::new("title", [v.clone()])];
        let queries = recommendation
            .seed_searches(engine, &fields, std::slice::from_ref(&seed))
            .unwrap();
        let query = &queries[0];
        assert_eq!(query["size"], 20);
        let exact = &query["query"]["bool"]["must"][1]["bool"]["should"][1]["nested"];
        assert_eq!(
            exact["path"],
            "_embeddings.title.exact_dims256_cosine_script"
        );
        assert_eq!(
            exact["query"]["function_score"]["script_score"]["script"]["params"]["query_vector"],
            json!(vec![0.25; 256])
        );
    }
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
            .find_semantic(&[image], |search, _| {
                search.no_keyword_search = true;
                search.size = 1;
            })
            .await
            .unwrap();
        assert_eq!(ranking["hits"][0]["_id"], "pirate");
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

#[tokio::test]
// PHP ApiAssertionsExampleTest::test_clip_records_failed_batch_attempts
// PHP ApiAssertionsExampleTest::clip_rejects_non_image_files
// PHP ApiAssertionsExampleTest::a_recorded_text_call_stays_text_when_an_image_appears_at_that_path
// PHP ApiAssertionsExampleTest::fake_clip_records_the_requested_batch_dimensions
// PHP ApiAssertionsExampleTest::batch_assertions_match_only_batch_calls
// PHP UtilityCoverageTest::fake_api_tracking_paths_are_backed_by_elasticsearch_hits
// PHP UtilityCoverageTest::fake_clip_mixed_batch_image_assertion_checks_batch_items_after_elasticsearch_hit
// PHP UtilityCoverageTest::fake_clip_missing_batch_mix_assertion_fails_after_elasticsearch_hit
// PHP UtilityCoverageTest::fake_embedding_missing_text_assertion_fails_after_elasticsearch_hit
// PHP UtilityCoverageTest::fake_embedding_missing_batch_count_assertion_fails_after_elasticsearch_hit
// PHP UtilityCoverageTest::fake_rerank_missing_query_assertion_fails_after_elasticsearch_hit
// PHP UtilityCoverageTest::fake_clip_missing_image_source_assertion_fails_after_elasticsearch_hit
async fn fake_provider_tracking_keeps_modality_width_failures_and_call_kind() {
    use base64::{Engine as _, engine::general_purpose};
    use sigmie::semantic::SemanticError;
    use std::time::{SystemTime, UNIX_EPOCH};

    let image = FakeEmbeddings::new(512, 8, true);
    let gif = general_purpose::STANDARD
        .decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
        .unwrap();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "sigmie-clip-tracking-{}-{stamp}.gif",
        std::process::id()
    ));
    let name = path.to_str().unwrap();
    let file = EmbedInput::new(name, Some(3));
    image
        .embed_batch(std::slice::from_ref(&file), EmbeddingMode::Document)
        .await
        .unwrap();
    std::fs::write(&path, &gif).unwrap();
    assert!(matches!(ImageSource::detect(name), ImageSource::File(_)));
    assert_eq!(image.calls.lock().unwrap()[0].images, [false]);
    std::fs::write(&path, "not an image").unwrap();
    let invalid = [file, EmbedInput::new("caption", None)];
    let error = image
        .embed_batch(&invalid, EmbeddingMode::Document)
        .await
        .unwrap_err();
    std::fs::remove_file(path).unwrap();
    assert!(matches!(error, SemanticError::Image(_)));
    let url = "https://example.com/chart.png";
    let recorded = [
        EmbedInput::new(url, Some(8)),
        EmbedInput::new("running shoes", Some(3)),
    ];
    let vectors = image
        .embed_batch(&recorded, EmbeddingMode::Document)
        .await
        .unwrap();
    assert_eq!(vectors.iter().map(Vec::len).collect::<Vec<_>>(), [8, 3]);
    {
        let calls = image.calls.lock().unwrap();
        assert_eq!(calls[1].inputs, invalid);
        assert!(calls[1].batch);
        assert_eq!(calls[1].images, [true, false]);
        assert_eq!(calls[2].inputs, recorded);
        assert_eq!(calls[2].images, [true, false]);
        assert!(!calls.iter().any(
            |call| call.images.iter().filter(|&&image| image).count() == 2
                && call.images.iter().filter(|&&image| !image).count() == 2
        ));
        assert!(
            !calls
                .iter()
                .flat_map(|call| call.inputs.iter().zip(&call.images))
                .any(|(input, is_image)| *is_image && input.text == "missing.jpg")
        );
    }

    for clip in [false, true] {
        let model = FakeEmbeddings::new(384, 8, clip);
        model
            .embed(&EmbedInput::new("single", Some(2)), EmbeddingMode::Document)
            .await
            .unwrap();
        model
            .embed_batch(
                &[EmbedInput::new("batch", Some(2))],
                EmbeddingMode::Document,
            )
            .await
            .unwrap();
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|call| call.batch).count(), 1);
        assert_eq!(calls.iter().filter(|call| !call.batch).count(), 1);
        assert!(
            !calls
                .iter()
                .filter(|call| call.batch)
                .flat_map(|call| &call.inputs)
                .any(|input| input.text == "single")
        );
        assert!(
            !calls
                .iter()
                .any(|call| call.batch && call.inputs.len() == 3)
        );
        assert!(
            !calls
                .iter()
                .filter(|call| !call.batch)
                .flat_map(|call| &call.inputs)
                .any(|input| input.text == "missing")
        );
    }
    let fake = FakeReranker::default();
    fake.rerank(
        &["accounting guide".into(), "sales handbook".into()],
        "accounting",
        None,
    )
    .await
    .unwrap();
    let calls = fake.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(!calls.iter().any(|(_, query, _)| query == "missing"));
}

#[tokio::test]
// PHP ApiAssertionsExampleTest::test_rerank_indices_follow_input_order
// PHP ApiAssertionsExampleTest::test_rerank_prefers_a_match_to_long_unrelated_text
// PHP ApiAssertionsExampleTest::fake_rerank_accepts_structured_documents
// PHP ApiAssertionsExampleTest::test_zero_rerank_results_skip_document_conversion
async fn deterministic_rerank_handles_structured_and_long_unrelated_documents() {
    let fake = FakeReranker::default();
    let rankings = fake
        .rerank(&["apples".to_owned(), "pears".to_owned()], "pears", None)
        .await
        .unwrap();
    assert_eq!(
        rankings.iter().map(|rank| rank.index).collect::<Vec<_>>(),
        [1, 0]
    );
    let rankings = fake
        .rerank(&["other ".repeat(1100), "pear".into()], "pear", Some(1))
        .await
        .unwrap();
    assert_eq!(rankings[0].index, 1);
    let hits = [
        json!({"_id":"a","_source":{"text":"bicycles"}}),
        json!({"_id":"b","_source":{"text":"running shoes"}}),
    ];
    let rank = Rerank {
        query: Some("running".into()),
        top_k: 1,
        ..Default::default()
    };
    assert_eq!(rank.run(&hits, &fake).await.unwrap()[0]["_id"], "b");
    assert!(
        fake.rerank(&["{}".into()], "query", Some(0))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fake.0.lock().unwrap().last().unwrap().2, Some(0));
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
async fn reranked_hits_serialize_their_original_metadata_and_anonymous_identity() {
    use sigmie::{engine::Hit, search::InnerHits, semantic::NoopReranker};

    let raw = [
        json!({"_index":"books-2","_routing":"tenant","_ignored":["bad"],
            "_id":"1","_score":null,"sort":["g"],"_source":{"title":"Red"},
            "fields":{"genre":["novel"]},"inner_hits":{"group":{"hits":{"hits":[]}}},
            "_matches":{"0":{"total":1,"items":[{"sku":"A"}]}}}),
        json!({"_index":"books","_score":1}),
        json!({"_id":"unindexed", "_source":{}}),
        json!({"_id":"zero", "_index":"0", "_source":{}}),
        json!({"_id":"null-index", "_index":null}),
    ];
    let search = sigmie::engine::SearchResponse::decode(200, json!({"hits":{"hits":raw}})).unwrap();
    let hits = search.hits().unwrap();
    assert_eq!(hits[0].to_raw(), raw[0]);
    assert_eq!(hits[1].to_raw()["_id"], serde_json::Value::Null);
    let response = Rerank { query: Some("Red".into()), ..Default::default() }
        .run(&raw, &NoopReranker).await.unwrap();
    let reranked = response.iter().map(|row| Hit::from_raw(row).unwrap()).collect::<Vec<_>>();
    let mut ranked = raw[0].clone();
    ranked["_rerank_score"] = json!(0.0);
    assert_eq!(reranked[0].to_raw(), ranked);
    assert_eq!(InnerHits::matches(&reranked[0].to_raw(), "0").0, 1);
    assert_eq!(reranked[1].document.index.as_deref(), Some("books"));
    assert_eq!(reranked[1].document.id, None);
    assert_eq!(reranked[1].to_raw()["_rerank_score"], 0.0);
    assert_eq!(reranked[2].document.id.as_deref(), Some("unindexed"));
    assert!(reranked[2].to_raw().get("_index").is_none());
    assert_eq!(reranked[3].document.index.as_deref(), Some("0"));
    assert_eq!(reranked[4].document.index, None);
}

#[test]
fn mmr_uses_signed_similarity_all_vectors_and_matching_spaces() {
    use serde_json::Value;
    let hit = |id: &str, field: &str, vector: Value| json!({"_id":id,"_source":{"_embeddings":{field:vector}}});
    assert!(sigmie::semantic::document_vectors(&hit("empty", "title", json!([])), "title").is_empty());
    let verify = |field, hits: Vec<Value>, seed, count, lambda, ids| {
        let ranked = sigmie::semantic::diversify(&hits, &[seed], field, count, lambda).unwrap();
        assert_eq!(json!(ranked.iter().map(|hit| &hit["_id"]).collect::<Vec<_>>()), ids);
    };
    verify("title", vec![hit("same","title",json!([1.,0.])), hit("anti","title",json!([-1.,0.])),
        hit("slight","title",json!([0.2,0.96_f64.sqrt()]))], hit("seed","title",json!([1.,0.])),
        2, 0.2, json!(["same","anti"]));
    verify("title", vec![hit("mediocre","title",json!([{"vector":[0.6,0.8]}])),
        hit("second-matches","title",json!([{"vector":[0.,1.]},{"vector":[1.,0.]}]))],
        hit("seed","title",json!([1.,0.])), 1, 1., json!(["second-matches"]));
    verify("title", vec![hit("swapped","title",json!({"model_a":[0,1],"model_b":[1,0]})),
        hit("same","title",json!({"model_a":[1,0],"model_b":[0,1]}))],
        hit("seed","title",json!({"model_a":[1,0],"model_b":[0,1]})), 1, 1., json!(["same"]));
    verify("title", vec![hit("wrong","title",json!([1,0,0])), hit("same","title",json!([1,0]))],
        hit("seed","title",json!([1,0])), 1, 1., json!(["same"]));
    verify("0", vec![hit("off","0",json!({"title_7_2":[0,1]})), hit("same","0",json!({"title_7_2":[1,0]}))],
        hit("seed","0",json!({"title_7_2":[1,0]})), 1, 1., json!(["same"]));
}

#[test]
fn rrf_keeps_zero_ids_distinct_indices_and_uses_positional_weights() {
    let a = json!({"_id":"0","_index":"a","_score":100.0});
    let b = json!({"_id":"0","_index":"b","_score":200.0});
    let extra = json!({"_id":0,"_index":"a","_score":300.0});
    let lists = [vec![b.clone(),a], vec![extra,b]];
    let hits = sigmie::semantic::reciprocal_rank_fusion(&lists, &[1.,2.], 60, 2);
    assert_eq!(hits[0]["_index"], "a");
    assert_eq!(hits[0]["_id"], "0");
    assert_eq!(hits[1]["_index"], "b");
    assert_eq!(hits[0]["_score"], 1./62.+2./61.);
    assert_eq!(hits[1]["_score"], 1./61.+2./62.);
}

#[tokio::test]
async fn rerank_zero_query_payloads_keep_nulls_literal_keys_and_nested_objects() {
    let raw = [
        json!({"_id":"aurora","_score":1.0,"_source":{"title":"Aurora Phone","0":"zero","known":null,
            "items":[{"part.name":"Ada","part.author":{"name":"Ada"}},
                     {"part.name":"Grace","part":{"author":{"name":"Grace"}}}]}}),
        json!({"_id":"second","_source":{"title":"Second"}}),
    ];
    let provider = FakeReranker::default();
    let policy = Rerank {
        query: Some("0".into()), top_k:1,
        fields:["title","0","known","items.part.name","items.part.author.name","items.part.author","missing"]
            .map(str::to_owned).to_vec(),
    };
    let ranked = policy.run(&raw,&provider).await.unwrap();
    let calls = provider.0.lock().unwrap();
    assert_eq!((calls[0].1.as_str(),calls[0].2), ("0", Some(1)));
    assert_eq!(calls[0].0, policy.payload(&raw));
    let payload = &calls[0].0[0];
    for expected in [r#""0": "zero""#, "known: null", r#"items.part.name: ["Ada","Grace"]"#,
        r#"items.part.author.name: ["Ada","Grace"]"#, r#"items.part.author: [{"name":"Ada"},{"name":"Grace"}]"#] {
        assert!(payload.contains(expected), "{payload}");
    }
    assert!(!payload.contains("missing"));
    assert_eq!(ranked[0]["_id"], "aurora");
    assert_eq!(ranked[0]["_source"]["title"], "Aurora Phone");
    assert!(ranked[0].get("_index").is_none());
    assert!(ranked[0]["_rerank_score"].is_number());
}

#[tokio::test]
async fn fake_providers_keep_non_latin_embedding_and_rerank_tokens() {
    assert_ne!(vector("東京", 128), vector("Αθήνα", 128));
    let provider = FakeReranker::default();
    let ranked = provider.rerank(&["東京".into(),"Αθήνα".into()],"ΑΘΉΝΑ",Some(1)).await.unwrap();
    assert_eq!(ranked[0].index, 1);
}

#[tokio::test]
#[ignore = "requires live search engines"]
async fn live_formatted_response_helpers_resolve_registered_rerankers_and_guard_blank_queries() {
    use sigmie::{Provider, Sigmie, engine::{Client, Document, Hit, Refresh},
        search::{Field, Properties, Search}};
    use std::{sync::Arc, time::{SystemTime,UNIX_EPOCH}};
    for (engine, env) in [(Engine::Elasticsearch,"SIGMIE_TEST_ELASTICSEARCH"), (Engine::OpenSearch,"SIGMIE_TEST_OPENSEARCH")] {
        let client = Client::new(&std::env::var(env).unwrap(),engine).unwrap();
        let name = format!("sigmie-response-{}-{}",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
        let properties = Properties::new([Field::new("title","text"),Field::new("category","keyword")]);
        let mut sigmie = Sigmie::new(client.clone());
        let provider = Arc::new(FakeReranker::default());
        let embedding_provider = Arc::new(FakeEmbeddings::new(8, 8, false));
        sigmie.register_api("test-rerank",Provider::Rerank(provider.clone()))
            .register_api("invalid-rerank",Provider::Embeddings(embedding_provider));
        let mut index = sigmie.index(&name,properties.clone()).unwrap();
        index.replicas = 0;
        index.create().await.unwrap();
        let work = async {
            index.merge(&[
                Document::new(json!({"title":"Alpha Search Manual","category":"docs"})).with_id("alpha"),
                Document::new(json!({"title":"Beta Archive","category":"archive"})).with_id("beta"),
            ],Refresh::Immediate).await?;
            let mut search = Search::new(&properties);
            search.query(" ").query("Alpha");
            search.fields = Some(vec!["title".into()]);
            search.facets = "category".into();
            search.size = 1;
            let response = search.execute(&client,&name).await?;
            let blank = index.find(|search| search.size = 1).await?;
            let empty_schema = Properties::default();
            let guard = sigmie::semantic::SemanticSearch {engine,..Default::default()}
                .prepare_search(&Search::new(&empty_schema),&[],&[],&HashMap::new(),&mut HashMap::new()).await?;
            Ok::<_,Box<dyn std::error::Error>>((response,blank,guard.body().clone()))
        }.await;
        index.delete().await.unwrap();
        let (response,blank,guard) = work.unwrap();
        assert_eq!(response["total"], 1);
        assert_eq!(response["facets_string"], "category");
        assert_eq!(response["facets"]["category"], json!({"docs":1}));
        assert_eq!((response["page"].as_u64(),response["per_page"].as_u64()), (Some(1),Some(1)));
        assert_eq!(response["autocomplete"], json!([]));
        assert!(guard.get("knn").is_none());
        let raw = Hit::from_raw(&response["hits"][0]).unwrap().to_raw();
        assert_eq!(raw["_id"], "alpha");
        assert!(raw["_score"].is_number() && raw["_index"].is_string());
        assert_eq!(raw["_source"]["title"], "Alpha Search Manual");
        let rerank = Rerank { fields:vec!["title".into()],top_k:1,..Default::default() };
        let ranked = rerank.run_formatted(&response,sigmie.reranker("test-rerank").unwrap()).await.unwrap();
        let mut expected = raw.clone();
        expected["_rerank_score"] = ranked[0]["_rerank_score"].clone();
        assert!(expected["_rerank_score"].is_number());
        assert_eq!(Hit::from_raw(&ranked[0]).unwrap().to_raw(),expected);
        assert!(matches!(sigmie.reranker("invalid-rerank"), Err(error) if
            error.to_string() == r#"Registered API "invalid-rerank" is not a reranking provider."#));
        assert_eq!(rerank.run_formatted(&blank,provider.as_ref()).await.unwrap(),blank["hits"].as_array().unwrap().clone());
        let calls = provider.0.lock().unwrap();
        assert_eq!(calls.len(),1);
        assert_eq!((calls[0].1.as_str(),calls[0].2), ("Alpha",Some(1)));
    }
}

#[tokio::test]
#[ignore = "requires live search engines"]
async fn live_nested_matches_keep_request_order_totals_and_rerank_metadata() {
    use sigmie::{engine::{Client,Document,Hit,Refresh}, search::{Field,InnerHits,Properties,Search}};
    for (engine,env) in [(Engine::Elasticsearch,"SIGMIE_TEST_ELASTICSEARCH"),(Engine::OpenSearch,"SIGMIE_TEST_OPENSEARCH")] {
        let client=Client::new(&std::env::var(env).unwrap(),engine).unwrap();
        let name=format!("sigmie-matches-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        let properties=Properties::new(["reviews","questions","answers"].map(|path|
            Field::container(path,"nested",Properties::new([Field::new("text","text")]))));
        let copy = |text:&str, count| (0..count).map(|offset| json!({"text":format!("{text} {offset}")})).collect::<Vec<_>>();
        let mut index = sigmie::SigmieIndex::new(client.clone(),&name,properties.clone()).unwrap();
        index.replicas=0;
        index.create().await.unwrap();
        let mut search=Search::new(&properties);
        search.query("battery");
        let work = async {
            index.merge(&[Document::new(json!({"reviews":copy("battery",10),"questions":copy("battery",7),
                "answers":copy("battery",6)})).with_id("phone")],Refresh::Immediate).await?;
            let plain=search.execute(&client,&name).await?;
            search.inner_hits.request(&properties,&["reviews"],10).unwrap();
            search.inner_hits.request(&properties,&["questions","answers"],5).unwrap();
            let matched=search.execute(&client,&name).await?;
            Ok::<_,sigmie::engine::Error>((plain,matched))
        }.await;
        index.delete().await.unwrap();
        let (plain,matched)=work.unwrap();
        assert!(Hit::from_raw(&plain["hits"][0]).unwrap().to_raw().get("_matches").is_none());
        let hit=&matched["hits"][0];
        assert_eq!(search.inner_hits.matching_paths(hit).collect::<Vec<_>>(),["reviews","questions","answers"]);
        let (total, reviews)=InnerHits::matches(hit,"reviews");
        assert_eq!((total,reviews.len()),(10,10));
        assert!(reviews[0]["text"].as_str().unwrap().contains("battery"));
        let (total, questions)=InnerHits::matches(hit,"questions");
        assert_eq!((total,questions.len()),(7,5));
        assert_eq!(InnerHits::matches(hit,"questions.text"),(total,questions));
        assert_eq!(InnerHits::matches(hit,"answers").0,6);
        assert_eq!(InnerHits::matches(hit,"missing"),(0,&[][..]));
        let ranked=Rerank{ query:Some("battery".into()), ..Default::default() }
            .run_formatted(&matched,&NoopReranker).await.unwrap();
        let raw=Hit::from_raw(&ranked[0]).unwrap().to_raw();
        assert_eq!(raw["_matches"],hit["_matches"]);
    }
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
