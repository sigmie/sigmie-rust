use std::collections::HashMap;

use serde_json::{Value, json};
use sigmie::{
    engine::Engine,
    semantic::{NoopReranker, Rerank, RerankProvider},
};

use super::fakes::{FakeEmbeddings, FakeReranker};

#[tokio::test]
async fn formatted_reranking_defaults_to_the_search_page_size() {
    let hits: Vec<_> = (0..12)
        .map(|id| json!({"_id":id,"_source":{"title":"Guide"}}))
        .collect();
    let mut response = json!({"query_strings":[" ","guide"],"per_page":12,"hits":hits});
    let rerank = Rerank::default();
    let ranked = rerank.run_formatted(&response, &NoopReranker).await.unwrap();
    assert_eq!(ranked.len(), 12);

    let capped = Rerank {
        top_k: Some(3),
        ..Default::default()
    };
    assert_eq!(capped.run_formatted(&response, &NoopReranker).await.unwrap().len(), 3);

    response["per_page"] = json!(0);
    let ranked = rerank.run_formatted(&response, &NoopReranker).await.unwrap();
    assert_eq!(ranked.len(), 10);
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
        top_k: Some(1),
    };
    let ranked = plan.run(&hits, &NoopReranker).await.unwrap();
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0]["_id"], "1");
    assert_eq!(ranked[0]["_rerank_score"], 0.);
    let fake = FakeReranker::default();
    let mut response = json!({"hits":{"hits":hits}});
    plan.rerank_response(&mut response, &fake, 0.).await.unwrap();
    assert_eq!(
        fake.0.lock().unwrap()[0].0[0],
        "experience: Artist | Graphic Design | Creative Director | "
    );
}

#[tokio::test]
async fn legacy_reranker_sends_php_experience_text() {
    let cases = [
        (
            "Engineer in R&D at Acme from 2020 to 2022: works",
            "Engineer in R&D at Acme from 2020 to 2022: works",
        ),
        (
            "Engineering: Lead at Acme from 2020 to 2022 in Search: works",
            "Engineering: Lead at Acme from 2020 to 2022: works",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in North America: works",
            "Engineer at Acme from 2020 to 2022: works",
        ),
        (
            "Engineer at Acme from 2020 to 2022: works",
            "Engineer at Acme from 2020 to 2022: works",
        ),
        (
            "Engineer in R&D at Acme from 2020 to 2022 in Search in Europe: works",
            "Engineer in R&D at Acme from 2020 to 2022: works",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in Search: built tools: shipped",
            "Engineer at Acme from 2020 to 2022: shipped",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in Search: ",
            "Engineer at Acme from 2020 to 2022 in Search: ",
        ),
        (
            " at Acme from 2020 to 2022 in Search: works",
            " at Acme from 2020 to 2022 in Search: works",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in : works",
            "Engineer at Acme from 2020 to 2022 in : works",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in Search: works\n",
            "Engineer at Acme from 2020 to 2022: works",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in Search: works\r\n",
            "Engineer at Acme from 2020 to 2022: works\r",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in Search: works\nagain",
            "Engineer at Acme from 2020 to 2022 in Search: works\nagain",
        ),
        (
            "Engineer at Acme from 2020 to 2022 in Search: works\n\n",
            "Engineer at Acme from 2020 to 2022 in Search: works\n\n",
        ),
        (
            "Ingénieure at München from 2020 to 2022 in Québec: écrit",
            "Ingénieure at München from 2020 to 2022: écrit",
        ),
    ];
    let hits = cases.map(|(entry, _)| json!({"_source": {"experience": [entry]}}));
    let mut response = json!({"hits": {"hits": hits}});
    let rerank = Rerank {
        query: Some("engineering".into()),
        fields: vec!["experience".into()],
        ..Default::default()
    };
    let provider = FakeReranker::default();
    rerank.rerank_response(&mut response, &provider, 0.0).await.unwrap();

    let calls = provider.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let documents = &calls[0].0;
    assert_eq!(documents.len(), cases.len());
    for (document, (entry, expected)) in documents.iter().zip(cases) {
        assert_eq!(document, &format!("experience: {expected} | "), "{entry:?}");
    }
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
    assert_eq!(rankings.iter().map(|rank| rank.index).collect::<Vec<_>>(), [1, 0]);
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
        top_k: Some(1),
        ..Default::default()
    };
    assert_eq!(rank.run(&hits, &fake).await.unwrap()[0]["_id"], "b");
    assert!(fake.rerank(&["{}".into()], "query", Some(0)).await.unwrap().is_empty());
    assert_eq!(fake.0.lock().unwrap().last().unwrap().2, Some(0));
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
    let response = Rerank {
        query: Some("Red".into()),
        ..Default::default()
    }
    .run(&raw, &NoopReranker)
    .await
    .unwrap();
    let reranked = response
        .iter()
        .map(|row| Hit::from_raw(row).unwrap())
        .collect::<Vec<_>>();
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
    verify(
        "title",
        vec![
            hit("same", "title", json!([1., 0.])),
            hit("anti", "title", json!([-1., 0.])),
            hit("slight", "title", json!([0.2, 0.96_f64.sqrt()])),
        ],
        hit("seed", "title", json!([1., 0.])),
        2,
        0.2,
        json!(["same", "anti"]),
    );
    verify(
        "title",
        vec![
            hit("mediocre", "title", json!([{"vector":[0.6,0.8]}])),
            hit(
                "second-matches",
                "title",
                json!([{"vector":[0.,1.]},{"vector":[1.,0.]}]),
            ),
        ],
        hit("seed", "title", json!([1., 0.])),
        1,
        1.,
        json!(["second-matches"]),
    );
    verify(
        "title",
        vec![
            hit("swapped", "title", json!({"model_a":[0,1],"model_b":[1,0]})),
            hit("same", "title", json!({"model_a":[1,0],"model_b":[0,1]})),
        ],
        hit("seed", "title", json!({"model_a":[1,0],"model_b":[0,1]})),
        1,
        1.,
        json!(["same"]),
    );
    verify(
        "title",
        vec![
            hit("wrong", "title", json!([1, 0, 0])),
            hit("same", "title", json!([1, 0])),
        ],
        hit("seed", "title", json!([1, 0])),
        1,
        1.,
        json!(["same"]),
    );
    verify(
        "0",
        vec![
            hit("off", "0", json!({"title_7_2":[0,1]})),
            hit("same", "0", json!({"title_7_2":[1,0]})),
        ],
        hit("seed", "0", json!({"title_7_2":[1,0]})),
        1,
        1.,
        json!(["same"]),
    );
}

#[test]
fn rrf_keeps_zero_ids_distinct_indices_and_uses_positional_weights() {
    let a = json!({"_id":"0","_index":"a","_score":100.0});
    let b = json!({"_id":"0","_index":"b","_score":200.0});
    let extra = json!({"_id":0,"_index":"a","_score":300.0});
    let lists = [vec![b.clone(), a], vec![extra, b]];
    let hits = sigmie::semantic::reciprocal_rank_fusion(&lists, &[1., 2.], 60, 2);
    assert_eq!(hits[0]["_index"], "a");
    assert_eq!(hits[0]["_id"], "0");
    assert_eq!(hits[1]["_index"], "b");
    assert_eq!(hits[0]["_score"], 1. / 62. + 2. / 61.);
    assert_eq!(hits[1]["_score"], 1. / 61. + 2. / 62.);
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
        query: Some("0".into()),
        top_k: Some(1),
        fields: [
            "title",
            "0",
            "known",
            "items.part.name",
            "items.part.author.name",
            "items.part.author",
            "missing",
        ]
        .map(str::to_owned)
        .to_vec(),
    };
    let ranked = policy.run(&raw, &provider).await.unwrap();
    let calls = provider.0.lock().unwrap();
    assert_eq!((calls[0].1.as_str(), calls[0].2), ("0", Some(1)));
    assert_eq!(
        calls[0].0,
        [
            concat!(
                "title: 'Aurora Phone'\n",
                "0: zero\n",
                "known: null\n",
                "items.part.name: [Ada, Grace]\n",
                "items.part.author.name: [Ada, Grace]\n",
                "items.part.author: [{ name: Ada }, { name: Grace }]\n",
            ),
            "title: Second\n",
        ]
    );
    assert_eq!(ranked[0]["_id"], "aurora");
    assert_eq!(ranked[0]["_source"]["title"], "Aurora Phone");
    assert!(ranked[0].get("_index").is_none());
    assert!(ranked[0]["_rerank_score"].is_number());
}

#[tokio::test]
async fn reranker_sends_php_yaml_documents() {
    let fixture: Value = serde_json::from_str(include_str!("../../parity/semantic/rerank.json")).unwrap();
    let hits = fixture["hits"].as_array().unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let provider = FakeReranker::default();
        let rerank = Rerank {
            query: Some("phone".into()),
            fields: serde_json::from_value(case["fields"].clone()).unwrap(),
            ..Default::default()
        };
        rerank.run(hits, &provider).await.unwrap();
        let calls = provider.0.lock().unwrap();
        assert_eq!(json!(calls[0].0), case["documents"], "fields: {:?}", rerank.fields);
    }
}

#[tokio::test]
#[ignore = "requires live search engines"]
async fn live_formatted_response_helpers_resolve_registered_rerankers_and_guard_blank_queries() {
    use sigmie::{
        Provider, Sigmie,
        engine::{Client, Document, Hit, Refresh},
        search::{Field, Properties, Search},
    };
    use std::{
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };
    for (engine, env) in [
        (Engine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (Engine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(env).unwrap(), engine).unwrap();
        let name = format!(
            "sigmie-response-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        );
        let properties = Properties::new([Field::new("title", "text"), Field::new("category", "keyword")]);
        let mut sigmie = Sigmie::new(client.clone());
        let provider = Arc::new(FakeReranker::default());
        let embedding_provider = Arc::new(FakeEmbeddings::new(8, 8, false));
        sigmie
            .register_api("test-rerank", Provider::Rerank(provider.clone()))
            .register_api("invalid-rerank", Provider::Embeddings(embedding_provider));
        let mut index = sigmie.index(&name, properties.clone()).unwrap();
        index.replicas = 0;
        index.create().await.unwrap();
        let work = async {
            index
                .merge(
                    &[
                        Document::new(json!({"title":"Alpha Search Manual","category":"docs"})).with_id("alpha"),
                        Document::new(json!({"title":"Beta Archive","category":"archive"})).with_id("beta"),
                    ],
                    Refresh::Immediate,
                )
                .await?;
            let mut search = Search::new(&properties);
            search.query(" ").query("Alpha");
            search.fields = Some(vec!["title".into()]);
            search.facets = "category".into();
            search.size = 1;
            let response = search.execute(&client, &name).await?;
            let blank = index.search("").size(1).get().await?;
            let empty_schema = Properties::default();
            let guard = sigmie::semantic::SemanticSearch {
                engine,
                ..Default::default()
            }
            .prepare_search(
                &Search::new(&empty_schema),
                &[],
                &[],
                &HashMap::new(),
                &mut HashMap::new(),
            )
            .await?;
            Ok::<_, Box<dyn std::error::Error>>((response, blank, guard.body().clone()))
        }
        .await;
        index.delete().await.unwrap();
        let (response, blank, guard) = work.unwrap();
        assert_eq!(response["total"], 1);
        assert_eq!(response["facets_string"], "category");
        assert_eq!(response["facets"]["category"], json!({"docs":1}));
        assert_eq!(
            (response["page"].as_u64(), response["per_page"].as_u64()),
            (Some(1), Some(1))
        );
        assert_eq!(response["autocomplete"], json!([]));
        assert!(guard.get("knn").is_none());
        let raw = Hit::from_raw(&response["hits"][0]).unwrap().to_raw();
        assert_eq!(raw["_id"], "alpha");
        assert!(raw["_score"].is_number() && raw["_index"].is_string());
        assert_eq!(raw["_source"]["title"], "Alpha Search Manual");
        let rerank = Rerank {
            fields: vec!["title".into()],
            top_k: Some(1),
            ..Default::default()
        };
        let ranked = rerank
            .run_formatted(&response, sigmie.reranker("test-rerank").unwrap())
            .await
            .unwrap();
        let mut expected = raw.clone();
        expected["_rerank_score"] = ranked[0]["_rerank_score"].clone();
        assert!(expected["_rerank_score"].is_number());
        assert_eq!(Hit::from_raw(&ranked[0]).unwrap().to_raw(), expected);
        assert!(matches!(sigmie.reranker("invalid-rerank"), Err(error) if
            error.to_string() == r#"Registered API "invalid-rerank" is not a reranking provider."#));
        assert_eq!(
            rerank.run_formatted(blank.php(), provider.as_ref()).await.unwrap(),
            *blank.php()["hits"].as_array().unwrap(),
        );
        let calls = provider.0.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!((calls[0].1.as_str(), calls[0].2), ("Alpha", Some(1)));
    }
}

#[tokio::test]
#[ignore = "requires live search engines"]
async fn live_nested_matches_keep_request_order_totals_and_rerank_metadata() {
    use sigmie::{
        engine::{Client, Document, Hit, Refresh},
        search::{Field, InnerHits, Properties, Search},
    };
    for (engine, env) in [
        (Engine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (Engine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(env).unwrap(), engine).unwrap();
        let name = format!(
            "sigmie-matches-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let properties = Properties::new(
            ["reviews", "questions", "answers"]
                .map(|path| Field::container(path, "nested", Properties::new([Field::new("text", "text")]))),
        );
        let copy = |text: &str, count| {
            (0..count)
                .map(|offset| json!({"text":format!("{text} {offset}")}))
                .collect::<Vec<_>>()
        };
        let mut index = sigmie::SigmieIndex::new(client.clone(), &name, properties.clone()).unwrap();
        index.replicas = 0;
        index.create().await.unwrap();
        let mut search = Search::new(&properties);
        search.query("battery");
        let work = async {
            index
                .merge(
                    &[
                        Document::new(json!({"reviews":copy("battery",10),"questions":copy("battery",7),
                "answers":copy("battery",6)}))
                        .with_id("phone"),
                    ],
                    Refresh::Immediate,
                )
                .await?;
            let plain = search.execute(&client, &name).await?;
            search.inner_hits.request(&properties, &["reviews"], 10).unwrap();
            search
                .inner_hits
                .request(&properties, &["questions", "answers"], 5)
                .unwrap();
            let matched = search.execute(&client, &name).await?;
            Ok::<_, sigmie::engine::Error>((plain, matched))
        }
        .await;
        index.delete().await.unwrap();
        let (plain, matched) = work.unwrap();
        assert!(
            Hit::from_raw(&plain["hits"][0])
                .unwrap()
                .to_raw()
                .get("_matches")
                .is_none()
        );
        let hit = &matched["hits"][0];
        assert_eq!(
            search.inner_hits.matching_paths(hit).collect::<Vec<_>>(),
            ["reviews", "questions", "answers"]
        );
        let (total, reviews) = InnerHits::matches(hit, "reviews");
        assert_eq!((total, reviews.len()), (10, 10));
        assert!(reviews[0]["text"].as_str().unwrap().contains("battery"));
        let (total, questions) = InnerHits::matches(hit, "questions");
        assert_eq!((total, questions.len()), (7, 5));
        assert_eq!(InnerHits::matches(hit, "questions.text"), (total, questions));
        assert_eq!(InnerHits::matches(hit, "answers").0, 6);
        assert_eq!(InnerHits::matches(hit, "missing"), (0, &[][..]));
        let ranked = Rerank {
            query: Some("battery".into()),
            ..Default::default()
        }
        .run_formatted(&matched, &NoopReranker)
        .await
        .unwrap();
        let raw = Hit::from_raw(&ranked[0]).unwrap().to_raw();
        assert_eq!(raw["_matches"], hit["_matches"]);
    }
}
