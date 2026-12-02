use sigmie::{
    semantic::{EmbedInput, EmbeddingMode, EmbeddingProvider, EmbeddingValue, ImageInput, RerankProvider},
    vector::is_normalized,
};

use super::fakes::{FakeEmbeddings, FakeReranker, vector};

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
    assert_eq!(vectors.iter().map(Vec::len).collect::<Vec<_>>(), [256, 16, 16, 384]);
    assert_ne!(vectors[1], vectors[2]);
    assert!(vectors.iter().all(|v| is_normalized(v, 1e-12)));

    let model = FakeEmbeddings::new(512, 8, true);
    let paths = [
        "https://example.com/voilier-étoile.png",
        "https://example.com/voilier-%C3%A9toile.png",
    ];
    let inputs = paths.map(|path| EmbedInput::image(ImageInput::parse(path).unwrap(), Some(32)));
    let out = model.embed_batch(&inputs, EmbeddingMode::Query).await.unwrap();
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
    let result = reranker.rerank(&["empty".into(), "0".into()], "0", None).await.unwrap();
    assert_eq!(result.iter().map(|rank| rank.index).collect::<Vec<_>>(), [1, 0]);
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
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("sigmie-clip-tracking-{}-{stamp}.gif", std::process::id()));
    let name = path.to_str().unwrap();
    let file = EmbedInput::new(name, Some(3));
    image
        .embed_batch(std::slice::from_ref(&file), EmbeddingMode::Document)
        .await
        .unwrap();
    std::fs::write(&path, &gif).unwrap();
    let after_write = image
        .embed_batch(std::slice::from_ref(&file), EmbeddingMode::Document)
        .await
        .unwrap();
    assert_eq!(after_write, [vector(name, 3)]);
    assert!(ImageInput::parse(name).is_err());
    let trusted = ImageInput::from_trusted_path(&path).await.unwrap();
    std::fs::write(&path, "not an image").unwrap();
    let invalid = ImageInput::from_trusted_path(&path).await;
    std::fs::remove_file(path).unwrap();
    assert!(matches!(invalid, Err(SemanticError::Image(_))));
    assert_eq!(trusted.fetch().await.unwrap(), gif);
    let url = "https://example.com/chart.png";
    let recorded = [
        EmbedInput::image(ImageInput::parse(url).unwrap(), Some(8)),
        EmbedInput::new("running shoes", Some(3)),
    ];
    let vectors = image.embed_batch(&recorded, EmbeddingMode::Document).await.unwrap();
    assert_eq!(vectors.iter().map(Vec::len).collect::<Vec<_>>(), [8, 3]);
    {
        let calls = image.calls.lock().unwrap();
        assert_eq!(calls[0].images, [false]);
        assert_eq!(calls[1].inputs, [file]);
        assert!(calls[1].batch);
        assert_eq!(calls[1].images, [false]);
        assert_eq!(calls[2].inputs, recorded);
        assert_eq!(calls[2].images, [true, false]);
        assert!(
            !calls
                .iter()
                .any(|call| call.images.iter().filter(|&&image| image).count() == 2
                    && call.images.iter().filter(|&&image| !image).count() == 2)
        );
        assert!(
            !calls
                .iter()
                .flat_map(|call| &call.inputs)
                .any(|input| matches!(&input.value, EmbeddingValue::Image(image)
                    if image.url() == Some("https://example.com/missing.jpg")))
        );
    }

    for clip in [false, true] {
        let model = FakeEmbeddings::new(384, 8, clip);
        model
            .embed(&EmbedInput::new("single", Some(2)), EmbeddingMode::Document)
            .await
            .unwrap();
        model
            .embed_batch(&[EmbedInput::new("batch", Some(2))], EmbeddingMode::Document)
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
                .any(|input| input.text() == Some("single"))
        );
        assert!(!calls.iter().any(|call| call.batch && call.inputs.len() == 3));
        assert!(
            !calls
                .iter()
                .filter(|call| !call.batch)
                .flat_map(|call| &call.inputs)
                .any(|input| input.text() == Some("missing"))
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
async fn fake_providers_keep_non_latin_embedding_and_rerank_tokens() {
    assert_ne!(vector("東京", 128), vector("Αθήνα", 128));
    let provider = FakeReranker::default();
    let ranked = provider
        .rerank(&["東京".into(), "Αθήνα".into()], "ΑΘΉΝΑ", Some(1))
        .await
        .unwrap();
    assert_eq!(ranked[0].index, 1);
}
