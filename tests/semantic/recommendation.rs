use serde_json::json;
use sigmie::{
    engine::Engine,
    semantic::{FieldKind, Recommendation, Rerank, SemanticField, VectorField},
};

use super::fakes::{FakeEmbeddings, FakeReranker};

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
        recommendation.make(Engine::Elasticsearch, &fields, &[]).unwrap()["query"]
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
        let stamps = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let index = format!("sigmie-provider-rank-{}-{stamps}", std::process::id());
        let mut body = Analysis::default().try_index_body_for(&props, 1, 0, engine).unwrap();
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
        collection
            .merge(&[
                Document::new(json!({"title":"Notebook","category":"stationery","price":80})).with_id(seed),
                Document::new(json!({"title":"Notebook refill","category":"stationery","price":30})).with_id("refill"),
                Document::new(json!({"title":"Notebook refill","category":"stationery","price":100}))
                    .with_id("expensive-refill"),
                Document::new(json!({"title":"Notebook refill","category":"clearance","price":20}))
                    .with_id("clearance-refill"),
                Document::new(json!({"title":"Laptop case","category":"electronics","price":100})).with_id("case"),
                Document::new(json!({"title":"Wireless Earbuds","category":"electronics","price":150}))
                    .with_id("wireless-earbuds"),
                Document::new(json!({"title":"Wireless Earbuds 2","category":"electronics","price":150}))
                    .with_id("wireless-earbuds-2"),
                Document::new(json!({"title":"Wireless Earbuds 3","category":"electronics","price":150}))
                    .with_id("wireless-earbuds-3"),
                Document::new(
                    json!({"title":"Laravel PHP web framework","category":"software","experience":[
                "Staff Engineer at Sigmie from 2020 to 2024 in Search: Built Elasticsearch relevance",
                "Developer at Acme from 2018 to 2020: Built Laravel APIs"]}),
                )
                .with_id("php"),
                Document::new(json!({"title":"React JavaScript library","category":"software"})).with_id("react"),
                Document::new(json!({"title":"Django Python web framework","category":"software"})).with_id("django"),
            ])
            .await
            .unwrap();

        let recommendation = Recommendation {
            fields: vec![("title".into(), 1.)],
            seed_ids: vec![seed.into()],
            top_k: 1001,
            ..Default::default()
        }
        .with_filter(&props, "category:'stationery' AND price<=30")
        .unwrap();
        let seed_doc = collection.get(seed).await.unwrap().unwrap();
        let stored_seed = json!({"_id":seed,"_source":seed_doc.source});
        let make = recommendation.make(engine, &fields, &[stored_seed]).unwrap();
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
                assert!(
                    hits.iter()
                        .all(|hit| { hit["_id"].as_str().unwrap().starts_with("wireless-earbuds-") })
                );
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
            top_k: Some(2),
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
        rank.rerank_response(&mut response, &reranker, 0.5).await.unwrap();
        assert_eq!(response["hits"]["hits"].as_array().unwrap().len(), 2);
        let mut empty = json!({"hits":{"hits":[]}});
        assert!(rank.run(&[], &reranker).await.unwrap().is_empty());
        rank.rerank_response(&mut empty, &reranker, 0.).await.unwrap();
        assert_eq!(empty, json!({"hits":{"hits":[]}}));
        let blank = Rerank {
            query: Some("   ".into()),
            ..Default::default()
        };
        assert_eq!(blank.run(&docs, &reranker).await.unwrap(), docs);
        let mut response = engine_hits.raw().clone();
        let untouched = response.clone();
        blank.rerank_response(&mut response, &reranker, 0.).await.unwrap();
        assert_eq!(response, untouched);
        let only_php = docs.into_iter().find(|hit| hit["_id"] == "php").unwrap();
        let mut legacy = json!({"hits":{"hits":[only_php]}});
        Rerank {
            query: Some("search relevance".into()),
            fields: vec!["experience".into()],
            top_k: Some(1),
        }
        .rerank_response(&mut legacy, &reranker, 0.)
        .await
        .unwrap();
        {
            let calls = reranker.0.lock().unwrap();
            let payload = &calls.last().unwrap().0[0];
            assert!(payload.contains("Staff Engineer at Sigmie from 2020 to 2024: Built Elasticsearch relevance"));
            assert!(payload.contains("Developer at Acme from 2018 to 2020: Built Laravel APIs"));
        }
        client.delete_index(&index).await.unwrap();
    }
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
        assert_eq!(exact["path"], "_embeddings.title.exact_dims256_cosine_script");
        assert_eq!(
            exact["query"]["function_score"]["script_score"]["script"]["params"]["query_vector"],
            json!(vec![0.25; 256])
        );
    }
}
