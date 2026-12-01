use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};
use sigmie::search::query as dsl;
use sigmie::semantic::*;

#[derive(Default)]
struct Embeddings {
    limit: usize,
    vectors: HashMap<String, Vec<f64>>,
    calls: Mutex<Vec<(EmbeddingMode, Vec<EmbedInput>)>>,
}

impl EmbeddingProvider for Embeddings {
    fn max_batch_size(&self) -> usize {
        self.limit.max(1)
    }

    fn embed_batch<'a>(&'a self, items: &'a [EmbedInput], mode: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push((mode, items.to_vec()));
            Ok(items.iter().filter_map(|item| self.vectors.get(&item.text).cloned()).collect())
        })
    }
}

fn embeddings(limit: usize, items: &[(&str, &[f64])]) -> Embeddings {
    Embeddings {
        limit,
        vectors: items.iter().map(|(key, value)| ((*key).into(), value.to_vec())).collect(),
        ..Default::default()
    }
}

fn assert_json(actual: &Value, expected: &Value) {
    match (actual, expected) {
        (Value::Number(a), Value::Number(b)) => assert_eq!(a.as_f64(), b.as_f64()),
        (Value::Object(a), Value::Object(b)) => {
            assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>(), "{actual} != {expected}");
            for (key, value) in a {
                assert_json(value, &b[key]);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{actual} != {expected}");
            for (value, expected) in a.iter().zip(b) {
                assert_json(value, expected);
            }
        }
        _ => assert_eq!(actual, expected),
    }
}

fn fields() -> Vec<SemanticField> {
    let first = VectorField::accuracy(3, 4).unwrap();
    let mut second = first.clone();
    second.api = Some("second".into());
    let mut exact = VectorField::accuracy(7, 4).unwrap();
    exact.similarity = Some(Similarity::DotProduct);
    exact.normalize = false;
    let mut image = SemanticField::new("cover", [VectorField::accuracy(1, 4).unwrap()]);
    image.kind = FieldKind::Image;
    vec![
        SemanticField::new("title", [first, second]),
        SemanticField::new("description", [exact]),
        image,
    ]
}

#[test]
fn vector_query_and_mapping_match_php_for_both_engines() {
    let expected: Value = serde_json::from_str(include_str!("../parity/semantic/queries.json")).unwrap();
    let fields = fields();
    for (engine, request, mapping) in [
        (SemanticEngine::Elasticsearch, "knn_and_exact", "elasticsearch_mapping"),
        (SemanticEngine::OpenSearch, "opensearch_knn_and_exact", "opensearch_mapping"),
    ] {
        let search = SemanticSearch { engine, multiplier: 0.25, filter: dsl::must(vec![dsl::term("brand", "book")]), ..Default::default() };
        let mut input = SemanticQuery::new(SemanticInput::Vector(vec![1.0, 0.0, 0.0, 0.0]));
        input.fields = Some(vec!["title".into(), "description".into()]);
        input.weight = 2.0;
        let clauses = search.clauses(&fields, &[input], &HashMap::new()).unwrap();
        let mut body = json!({});
        search.write_body(&mut body, vec![], clauses, true);
        assert_json(&body["query"], &expected[request]["query"]);
        assert_json(&body["knn"], &expected[request]["knn"]);
        assert_json(&embedding_mapping(&fields, engine).unwrap(), &expected[mapping]["_embeddings"]);
    }
}

#[test]
fn image_vector_and_wrong_dimensions_match_php() {
    let expected: Value = serde_json::from_str(include_str!("../parity/semantic/queries.json")).unwrap();
    let fields = fields();
    for (name, field, vector) in [
        ("image", "cover", vec![1.0, 0.0, 0.0, 0.0]),
        ("unmatched_dimensions", "title", vec![1.0, 2.0]),
    ] {
        let search = SemanticSearch::default();
        let mut input = SemanticQuery::new(SemanticInput::Vector(vector));
        input.fields = Some(vec![field.into()]);
        let mut body = json!({});
        let clauses = search.clauses(&fields, &[input], &HashMap::new()).unwrap();
        search.write_body(&mut body, vec![], clauses, true);
        assert_json(&body["query"], &expected[name]["query"]);
        assert_json(&body["knn"], &expected[name]["knn"]);
    }
}

#[test]
fn hybrid_includes_keyword_clauses_and_moves_knn_under_document_boost() {
    let fields = fields();
    let mut search = SemanticSearch {
        candidate_window: 10_001,
        document_boost: Some(DocumentBoost { field: "priority".into() }),
        post_filter: Some(dsl::term("brand", "book")),
        ..Default::default()
    };
    let mut input = SemanticQuery::new(SemanticInput::Vector(vec![1.0, 0.0, 0.0, 0.0]));
    input.fields = Some(vec!["title".into()]);
    let mut body = json!({});
    let keyword = dsl::text("match", "title", "guide", None);
    let inputs = &[input];
    let clauses = search.clauses(&fields, inputs, &HashMap::new()).unwrap();
    search.write_body(&mut body, vec![keyword.clone()], clauses, true);

    assert!(body.get("knn").is_none());
    let main = &body["query"]["function_score"];
    assert_eq!(main["script_score"]["script"]["params"]["field"], "priority");
    let alternatives = &main["query"]["bool"]["must"][1]["bool"]["should"];
    assert_eq!(alternatives[0], keyword);
    assert_eq!(alternatives[1]["knn"]["k"], 10_000);
    assert_eq!(alternatives[1]["knn"]["num_candidates"], 10_000);
    assert_eq!(alternatives[1]["knn"]["filter"]["bool"]["filter"][1], body["post_filter"]);

    search.enabled = false;
    let clauses = search.clauses(&fields, inputs, &HashMap::new()).unwrap();
    search.write_body(&mut body, vec![keyword.clone()], clauses, true);
    assert_eq!(body["query"]["function_score"]["query"]["bool"]["must"][1]["bool"]["should"], json!([keyword]));
}

#[test]
fn mapping_uses_max_inner_product_for_scaled_dot_vectors_and_rejects_opensearch_flat() {
    let mut vector = VectorField::accuracy(3, 4).unwrap();
    vector.boosted_by = Some("weight".into());
    let mapped = vector.mapping(&FieldKind::Text, SemanticEngine::Elasticsearch).unwrap();
    assert_eq!(mapped["similarity"], "max_inner_product");
    vector.index_type("int8_flat").unwrap();
    assert_eq!(vector.mapping(&FieldKind::Text, SemanticEngine::Elasticsearch).unwrap()["index_options"], json!({"type": "int8_flat"}));
    assert!(matches!(vector.mapping(&FieldKind::Text, SemanticEngine::OpenSearch), Err(SemanticError::Configuration(_))));
}

#[tokio::test]
async fn pool_batches_deduplicate_and_keep_the_first_seed() {
    let adapter = embeddings(2, &[("query", &[0.0, 5.0]), ("other", &[4.0, 0.0]), ("third", &[4.0, 4.0])]);
    let input = |text| EmbedInput::new(text, Some(2));
    let mut pool = VectorPool::default();
    pool.seed(input("query"), vec![3.0, 4.0]);
    pool.seed(input("query"), vec![0.0, 5.0]);
    pool.fetch_many(&adapter, &[input("query"), input("other"), input("other"), input("third")]).await.unwrap();
    assert_eq!(pool.get(&input("query")).unwrap(), &[0.6, 0.8]);
    assert_eq!(pool.get(&input("other")).unwrap(), &[1.0, 0.0]);
    assert_eq!(adapter.calls.lock().unwrap().as_slice(), &[(EmbeddingMode::Query, vec![input("other"), input("third")])]);
}

#[tokio::test]
async fn query_pool_routes_models_and_honors_field_and_dimension_scope() {
    let index = embeddings(5, &[("q", &[1.0, 0.0])]);
    let query = embeddings(5, &[("q", &[0.0, 9.0])]);
    let mut vector = VectorField::accuracy(3, 2).unwrap();
    vector.api = Some("index".into());
    vector.search_api = Some("query".into());
    vector.normalize = false;
    let fields = [SemanticField::new("title", [vector])];
    let providers: HashMap<String, &dyn EmbeddingProvider> = HashMap::from([
        ("index".into(), &index as &dyn EmbeddingProvider),
        ("query".into(), &query as &dyn EmbeddingProvider),
    ]);
    let mut pools = HashMap::new();
    let search = SemanticSearch::default();
    let mut input = SemanticQuery::new(SemanticInput::Text("q".into()));
    input.dimensions = Some(2);
    let clauses = search.prepare(&fields, &[input.clone(), input.clone()], &providers, &mut pools).await.unwrap();
    assert_eq!(clauses.knn.len(), 2);
    assert_eq!(clauses.knn[0]["query_vector"], json!([0.0, 9.0]));
    assert_eq!(query.calls.lock().unwrap().len(), 1);
    assert!(index.calls.lock().unwrap().is_empty());

    input.fields = Some(vec![]);
    let scoped = search.prepare(&fields, &[input], &providers, &mut pools).await.unwrap();
    assert!(scoped.knn.is_empty());
    assert_eq!(query.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn unnamed_field_uses_preseeded_pool_without_a_provider() {
    let mut pool = VectorPool::default();
    pool.seed(EmbedInput::new("q", Some(2)), vec![10.0, 0.0]);
    let mut pools = HashMap::from([("default".into(), pool)]);
    let fields = [SemanticField::new("title", [VectorField::accuracy(3, 2).unwrap()])];
    let clauses = SemanticSearch::default().prepare(
        &fields, &[SemanticQuery::new(SemanticInput::Text("q".into()))], &HashMap::new(), &mut pools,
    ).await.unwrap();
    assert_eq!(clauses.knn[0]["query_vector"], json!([1.0, 0.0]));
}

#[tokio::test]
async fn document_batches_nested_values_and_reuses_supplied_vectors() {
    let adapter = embeddings(2, &[("first", &[1.0, 0.0]), ("second", &[0.0, 1.0]), ("third", &[4.0, 0.0])]);
    let providers = HashMap::from([("default".into(), &adapter as &dyn EmbeddingProvider)]);
    let vector = VectorField::accuracy(3, 2).unwrap();
    let name = vector.name(&FieldKind::Text);
    let fields = [SemanticField::new("rows.details.title", [vector])];
    let docs = [
        json!({"rows": [{"details": {"title": "first"}}, {"details.title": ["\t\u{a0}", "second"]}]}),
        json!({"rows.details.title": "third"}),
        json!({"rows.details.title": "uncached text", "_embeddings": {"rows": {"details.title": {name.clone(): [0.0, 1.0]}}}}),
    ];
    let output = embed_documents(&docs, &fields, &providers, None).await.unwrap();
    let path = &output[0]["_embeddings"]["rows"]["details"]["title"][&name];
    assert!((path[0].as_f64().unwrap() - 0.5_f64.sqrt()).abs() < 1e-12);
    assert_eq!(path[0], path[1]);
    assert_eq!(output[1]["_embeddings"]["rows"]["details"]["title"][&name], json!([1.0, 0.0]));
    assert_eq!(output[2], docs[2]);
    assert_eq!(adapter.calls.lock().unwrap().iter().map(|(_, inputs)| inputs.len()).collect::<Vec<_>>(), [2, 1]);
}

#[tokio::test]
async fn document_exact_boost_and_partial_combo_update() {
    let adapter = embeddings(10, &[("zero", &[3.0, 4.0]), ("one", &[0.0, 5.0])]);
    let providers = HashMap::from([("default".into(), &adapter as &dyn EmbeddingProvider)]);
    let mut vector = VectorField::accuracy(7, 2).unwrap();
    vector.boosted_by = Some("rating.value".into());
    let name = vector.name(&FieldKind::Text);
    let title = SemanticField::new("title", [vector]);
    let mut combo = SemanticField::new("details.summary", [VectorField::accuracy(1, 2).unwrap()]);
    combo.kind = FieldKind::Combo(vec!["details.part.name".into()]);
    let docs = [
        json!({"title": ["zero", "one"], "rating": [{"value": 2}], "details.part": {"name": "zero"}}),
        json!({"title": "zero", "rating": {"value": 1e-50}}),
    ];
    let output = embed_documents(&docs, &[title.clone(), combo.clone()], &providers, None).await.unwrap();
    assert_eq!(output[0]["details.summary"], "zero");
    assert_eq!(output[0]["_embeddings"]["title"][&name], json!([{"vector": [1.2, 1.6]}, {"vector": [0.0, 2.0]}]));
    assert_eq!(output[1]["_embeddings"]["title"][&name], json!([{"vector": [0.6, 0.8]}]));

    let mut cleared = output[0].clone();
    cleared["details.part"] = json!({"name": null});
    let changed = vec![vec!["details.summary".into()]];
    let output = embed_documents(&[cleared], &[title, combo], &providers, Some(&changed)).await.unwrap();
    assert_eq!(output[0].get("details.summary"), Some(&Value::Null));
    assert!(output[0]["_embeddings"]["details"]["summary"].is_null());
    assert_eq!(output[0]["_embeddings"]["title"][&name][1]["vector"], json!([0.0, 2.0]));
}

#[tokio::test]
async fn classification_uses_each_batch_and_eligible_label_and_drops_old_centroids() {
    let adapter = embeddings(1, &[
        ("east", &[1.0, 0.0]), ("west", &[-1.0, 0.0]), ("north", &[0.0, 1.0]),
        ("northeast", &[1.0, 1.0]), ("max", &[f64::MAX, f64::MAX]),
    ]);
    let mut classification = Classification::default();
    classification.input("northeast").labels(["10", "20"]).examples([
        Example::new("10", "east"),
        Example::new("10", "west"),
        Example::new("20", "north"),
        Example::new("unlisted", "missing"),
    ]);
    let result = classification.classify(&adapter).await.unwrap();
    assert_eq!(result.label, "20");
    assert_eq!(result.score("10"), Some(0.0));
    assert_eq!(result.score("unlisted"), None);
    assert_eq!(adapter.calls.lock().unwrap().len(), 4);

    classification.input("max").examples([Example::new("10", "max"), Example::new("10", "max")]);
    let result = classification.classify(&adapter).await.unwrap();
    assert_eq!(result.label, "10");
    assert!((result.confidence - 1.0).abs() < 1e-12);
    assert_eq!(result.score("20"), None);
}

#[tokio::test]
async fn classification_validates_before_provider_calls_and_rejects_partial_batch() {
    let adapter = embeddings(2, &[("present", &[1.0, 0.0])]);
    let mut c = Classification::default();
    c.examples([Example::new("x", "present"), Example::new("x", "unavailable")]);
    assert!(matches!(c.classify(&adapter).await, Err(SemanticError::Configuration(_))));
    assert!(adapter.calls.lock().unwrap().is_empty());
    c.input("present");
    assert!(matches!(c.classify(&adapter).await, Err(SemanticError::InvalidResponse(_))));
    assert_eq!(adapter.calls.lock().unwrap().len(), 1);
    c.labels(["absent"]);
    assert!(matches!(c.classify(&adapter).await, Err(SemanticError::Configuration(_))));
    assert_eq!(adapter.calls.lock().unwrap().len(), 1);
}

fn hit(id: &str, source: Value) -> Value {
    json!({"_id": id, "_index": "catalog", "_source": source, "_score": 4})
}

#[test]
fn recommendations_exclude_seed_ids_and_preserve_distinct_field_vectors() {
    let fields = fields();
    let first = "m3_efc19_dims4_cosine_avg";
    let second = "m3_efc19_dims4_cosine_avg_2";
    let a = vec![1.0, 0.0, 0.0, 0.0];
    let b = vec![0.0, 1.0, 0.0, 0.0];
    let seeds = [
        hit("seed\x03id", json!({"_embeddings": {"title": {first: a, second: b}, "description": {
            "exact_dims4_dot_product_script": [{"vector": [0, 0, 1, 0]}]
        }}})),
        hit("seed'2", json!({"_embeddings": {"title": {second: b}}})),
    ];
    let mut recommend = Recommendation {
        fields: vec![("title".into(), 5.0), ("description".into(), 1.0)],
        seed_ids: vec!["seed\x03id".into(), "seed'2".into()],
        rank_constant: 25,
        top_k: 12,
        filter: dsl::should(vec![dsl::term("brand", "a"), dsl::term("brand", "b")]),
        ..Default::default()
    };
    let body = recommend.make(SemanticEngine::Elasticsearch, &fields, &seeds).unwrap();
    let knn = body["knn"].as_array().unwrap();
    assert_eq!(knn.len(), 3);
    assert_eq!(knn[0]["field"], format!("_embeddings.title.{first}"));
    assert_eq!(knn[0]["query_vector"], json!(a));
    assert_eq!(knn[1]["field"], format!("_embeddings.title.{second}"));
    assert_eq!(knn[1]["query_vector"], json!(b));
    assert_eq!(knn[0]["filter"]["bool"]["filter"][0], recommend.filter);
    assert_eq!(knn[0]["filter"]["bool"]["filter"][1]["bool"]["must_not"][0]["ids"]["values"], json!(recommend.seed_ids));
    assert_eq!(body["query"]["bool"]["must"][1]["bool"]["should"][1]["nested"]["path"], "_embeddings.description.exact_dims4_dot_product_script");

    let searches = recommend.seed_searches(SemanticEngine::Elasticsearch, &fields, &seeds).unwrap();
    assert_eq!(searches.len(), 2);
    assert_eq!(searches[0]["size"], 120);
    assert_eq!(searches[1]["size"], 120);
    assert_eq!(recommend.make(SemanticEngine::Elasticsearch, &[], &seeds).unwrap()["query"], dsl::match_none());
    recommend.rank_window = Some(0);
    assert!(recommend.seed_searches(SemanticEngine::Elasticsearch, &fields, &seeds).unwrap().is_empty());
}

#[test]
fn diversification_understands_dotted_fields_and_ignores_weights_without_seeds() {
    let make = |id, vector: [i64; 2]| hit(id, json!({"_embeddings": {"details": {"part.name": vector}}, "title": id}));
    let seed = make("seed", [1, 0]);
    let hits = [make("other", [0, 1]), make("similar", [1, 0])];
    let ranked = diversify(&hits, std::slice::from_ref(&seed), "details.part.name", 1, 0.5).unwrap();
    assert_eq!(ranked[0]["_id"], "similar");

    let mut recommend = Recommendation { fields: vec![("details.part.name".into(), 1.0)], mmr_lambda: Some(0.5), ..Default::default() };
    let lists = [hits.to_vec()];
    let expected = recommend.rank(&lists, std::slice::from_ref(&seed)).unwrap();
    recommend.fields.push(("summary".into(), 2000.0));
    assert_eq!(recommend.rank(&lists, &[seed]).unwrap(), expected);
    assert_eq!(expected[0]["_source"], json!({"title": "similar"}));
}

#[test]
fn reciprocal_rank_fusion_uses_index_identity_and_per_list_weight() {
    let a = hit("same", json!({"title": "a"}));
    let mut b = a.clone();
    b["_index"] = json!("second");
    let c = hit("other", json!({}));
    let fused = reciprocal_rank_fusion(&[vec![a.clone(), c.clone()], vec![b.clone(), c]], &[1.0, 1.0], 60, 3);
    assert_eq!(fused[0]["_id"], "other");
    assert_eq!(fused[1]["_index"], "catalog");
    assert_eq!(fused[2]["_index"], "second");
    assert_eq!(fused[0]["_score"], json!(2.0 / 62.0));
    let ranked = Recommendation { fields: vec![("title".into(), 100.0)], top_k: 2, ..Default::default() };
    assert_eq!(ranked.rank(&[vec![a, b]], &[]).unwrap()[0]["_score"], json!(1.0 / 61.0));
}

struct Scores {
    scores: Vec<Ranking>,
    calls: Mutex<Vec<(Vec<String>, Option<usize>)>>,
}

impl Scores {
    fn new(scores: &[(usize, f64)]) -> Self {
        Self {
            scores: scores.iter().map(|&(index, score)| Ranking { index, score }).collect(),
            calls: Mutex::new(vec![]),
        }
    }
}

impl RerankProvider for Scores {
    fn rerank<'a>(&'a self, documents: &'a [String], _query: &'a str, top_k: Option<usize>) -> ProviderFuture<'a, Vec<Ranking>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push((documents.to_vec(), top_k));
            Ok(self.scores.clone())
        })
    }
}

#[tokio::test]
async fn rerank_preserves_explanations_and_scores_and_rejects_duplicate_indexes() {
    let adapter = Scores::new(&[(0, 0.1), (2, 0.5), (1, 0.9)]);
    let mut hits = [
        hit("first", json!({"title": "first"})),
        hit("best", json!({"title": "best", "pages": 12})),
        hit("middle", json!({"title": "middle"})),
    ];
    hits[1]["highlight"] = json!({"title": ["<em>best</em>"]});
    hits[1]["sort"] = json!([0, "best"]);
    hits[1]["_matches"] = json!({"title": "best"});
    let rerank = Rerank { query: Some("best".into()), top_k: 2, ..Default::default() };
    let result = rerank.run(&hits, &adapter).await.unwrap();
    assert_eq!(result[0]["_id"], "best");
    assert_eq!(result[1]["_id"], "middle");
    for key in ["_score", "highlight", "sort", "_matches"] {
        assert_eq!(result[0][key], hits[1][key]);
    }
    assert_eq!(result[0]["_rerank_score"], json!(0.9));
    let calls = adapter.calls.lock().unwrap();
    assert_eq!(calls[0].1, Some(2));
    assert!(calls[0].0[1].contains("pages: 12"));
    assert!(calls[0].0[1].contains("title:"));
    drop(calls);
    let malformed = Scores::new(&[(1, 0.9), (1, 0.5)]);
    assert!(matches!(rerank.run(&hits, &malformed).await, Err(SemanticError::InvalidResponse(_))));
}

#[tokio::test]
async fn rerank_skips_blank_queries_and_zero_top_k_and_clamps_the_limit() {
    let adapter = Scores::new(&[(0, 0.75)]);
    let hits = [hit("only", json!({"title": "Guide"}))];
    for (query, k, count) in [(" \t\u{a0}", 2, 1), ("guide", 0, 0)] {
        let rerank = Rerank { query: Some(query.into()), top_k: k, ..Default::default() };
        assert_eq!(rerank.run(&hits, &adapter).await.unwrap().len(), count);
    }
    assert!(adapter.calls.lock().unwrap().is_empty());
    let rerank = Rerank { query: Some("guide".into()), top_k: 5, ..Default::default() };
    assert_eq!(rerank.run(&hits, &adapter).await.unwrap()[0]["_id"], "only");
    assert_eq!(adapter.calls.lock().unwrap()[0].1, Some(1));
}

#[tokio::test]
async fn response_rerank_keeps_threshold_and_sends_scalar_arrays_and_nested_fields() {
    let adapter = Scores::new(&[(1, 0.5)]);
    let mut response = json!({"hits": {"total": {"value": 8}, "hits": [
        hit("unscored", json!({"tags": [42, null, false, "book"], "rows": [{"0": "first"}, {"0": "second"}]})),
        hit("boundary", json!({"tags": "guide"})),
    ]}});
    let rerank = Rerank { query: Some("guide".into()), fields: vec!["tags".into(), "rows.0".into()], ..Default::default() };
    rerank.rerank_response(&mut response, &adapter, 0.5).await.unwrap();
    assert_eq!(response["hits"]["total"]["value"], 8);
    let hits = response["hits"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["_id"], "boundary");
    assert_eq!(hits[0]["_score"], 4);
    assert_eq!(hits[0]["_rerank_score"], json!(0.5));
    assert_eq!(adapter.calls.lock().unwrap()[0].0[0], "tags: 42 | false | book | |rows.0: first | second | ");
}

#[tokio::test]
async fn semantic_request_preserves_keyword_filters_and_facet_selection() {
    use sigmie::search::{Field, Properties, Search};
    let properties = Properties::new([Field::new("title", "text"), Field::new("brand", "keyword")]);
    let fields = [SemanticField::new("title", [VectorField::accuracy(1, 2).unwrap()])];
    let mut keywords = Search::new(&properties);
    keywords.query("guide");
    keywords.filters = "brand:docs".into();
    keywords.facets = "brand".into();
    keywords.selection = "brand:book".into();
    keywords.weights.insert("title".into(), 5.0);
    let base = keywords.make_search().unwrap();
    let mut input = SemanticQuery::new(SemanticInput::Vector(vec![0.0, 1.0]));
    input.weight = 2.0;
    let inputs = &[input];
    let search = SemanticSearch::default();
    let request = search.make_request(&keywords, &fields, inputs, &HashMap::new(), &mut HashMap::new(), false).await.unwrap();
    assert_eq!(request["query"], base["query"]);
    assert_eq!(request["aggs"], base["aggs"]);
    assert_eq!(request["knn"][0]["boost"], json!(10.0));
    assert_eq!(request["knn"][0]["filter"]["bool"]["filter"][1], base["post_filter"]);

    let facets = search.make_request(&keywords, &fields, inputs, &HashMap::new(), &mut HashMap::new(), true).await.unwrap();
    assert_eq!(facets["size"], 0);
    assert_eq!(facets["knn"][0]["filter"], base["query"]["bool"]["must"][0]["bool"]["filter"][0]);
}

#[tokio::test]
async fn image_accuracy_one_sends_each_gallery_image_to_the_provider() {
    let one = "https://example.com/first.jpg";
    let two = "https://example.com/second.jpg";
    let embedding = embeddings(10, &[(one, &[1.0, 0.0]), (two, &[0.0, 1.0])]);
    let providers = HashMap::from([("default".into(), &embedding as &dyn EmbeddingProvider)]);
    let vector = VectorField::accuracy(1, 2).unwrap();
    let name = vector.name(&FieldKind::Image);
    let mut gallery = SemanticField::new("gallery", [vector]);
    gallery.kind = FieldKind::Image;
    let docs = [json!({"gallery": [one, two]})];
    let output = embed_documents(&docs, &[gallery], &providers, None).await.unwrap();
    assert_eq!(
        embedding.calls.lock().unwrap()[0].1,
        vec![EmbedInput::new(one, Some(2)), EmbedInput::new(two, Some(2))]
    );
    let pooled = &output[0]["_embeddings"]["gallery"][name];
    assert!((pooled[0].as_f64().unwrap() - 0.5_f64.sqrt()).abs() < 1e-12);
    assert_eq!(pooled[0], pooled[1]);
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_executes_exact_ranking_image_knn_and_recommendations() {
    vector_contract(SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH").await;
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_executes_exact_ranking_image_knn_and_recommendations() {
    vector_contract(SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH").await;
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
async fn vector_pages_batch_facet_counts_and_score_all_fields_before_limiting() {
    use sigmie::engine::{BulkOperation, Client, Refresh};
    use sigmie::search::{analysis::Analysis, Field, MultiSearch, Properties, Search};
    for (engine, variable) in [(SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
                               (SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH")] {
        let client = Client::new(&std::env::var(variable).unwrap(), engine).unwrap();
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let index = format!("sigmie-vector-pages-{nonce}");
        let props = Properties::new([Field::new("title","text"), Field::new("summary","text"),
            Field::new("brand","keyword").disjunctive()]);
        let vector = VectorField::accuracy(1, 2).unwrap();
        let name = vector.name(&FieldKind::Text);
        let fields = [SemanticField::new("title", [vector.clone()]), SemanticField::new("summary", [vector])];
        let mut definition = Analysis::default().index_body(&props, 1, 0);
        definition["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine).unwrap();
        if engine == SemanticEngine::OpenSearch { definition["settings"]["index.knn"] = json!(true); }
        client.put_index(&index, &definition).await.unwrap();
        let run = async {
            let rows = [("title","dell",[1.,0.],[-1.,0.]), ("summary","dell",[-1.,0.],[1.,0.]),
                        ("both","hp",[0.8,0.6],[0.8,0.6])];
            let writes = rows.map(|(id,brand,title,summary)| BulkOperation::upsert(id, json!({
                "title":id,"summary":id,"brand":brand,"_embeddings":{"title":{&name:title},"summary":{&name:summary}}
            })));
            let bulk = client.bulk(&index, &writes, Refresh::Immediate, false).await?;
            if bulk.failures().next().is_some() { return Err(SemanticError::InvalidResponse(format!("{bulk:?}"))); }
            let semantic = SemanticSearch { engine, ..Default::default() };
            let inputs = [SemanticQuery::new(SemanticInput::Vector(vec![1.,0.]))];
            let mut search = Search::new(&props);
            search.no_keyword_search = true;
            search.size = 1;
            let providers = HashMap::new();
            let mut pools = HashMap::new();
            let page = semantic.prepare_search(&search, &fields, &inputs, &providers, &mut pools).await?
                .execute(&client,&index).await?;
            search.offset(1);
            let second = semantic.prepare_search(&search, &fields, &inputs, &providers, &mut pools).await?
                .execute(&client,&index).await?;
            search.offset(0);
            search.size = 2;
            let mut grouped = search.clone();
            grouped.unique_by("brand", 0);
            let groups = semantic.prepare_search(&grouped, &fields, &inputs, &providers, &mut pools).await?
                .execute(&client,&index).await?;
            search.facets = "brand".into();
            search.selection = "brand:'dell'".into();
            let prepared = semantic.prepare_search(&search, &fields, &inputs, &providers, &mut pools).await?;
            let selected = prepared.execute(&client,&index).await?;
            let mut batch = MultiSearch::new();
            let mut hp = Search::new(&props);
            hp.filters = "brand:'hp'".into();
            batch.semantic(&index,"selected",prepared).add(&index,"hp",hp);
            let batched = batch.execute(&client).await?;
            Ok::<_,SemanticError>((page,second,groups,selected,batched))
        }.await;
        client.delete_index(&index).await.unwrap();
        let (page,second,groups,selected,batched) = run.unwrap();
        assert_eq!(page["hits"][0]["_id"], "both", "{engine:?}");
        assert_eq!(page["total"], 3);
        assert_eq!(second["total"], 3);
        assert_ne!(second["hits"][0]["_id"], "both");
        assert_eq!(groups["hits"].as_array().unwrap().len(), 2);
        assert_ne!(groups["hits"][0]["_source"]["brand"], groups["hits"][1]["_source"]["brand"]);
        assert_eq!(selected["facets"]["brand"], json!({"dell":2,"hp":1}));
        assert_eq!(selected["semantic"], true);
        assert_eq!(selected["hits"].as_array().unwrap().len(), 2);
        for hit in selected["hits"].as_array().unwrap() { assert_eq!(hit["_source"]["brand"], "dell"); }
        assert_eq!(batched.results[0].1["facets"], selected["facets"]);
        assert_eq!(batched.results[0].1["semantic"], true);
        assert_eq!(batched.results[1].1["semantic"], false);
        assert_eq!(batched.results[1].1["hits"][0]["_id"], "both");
    }
}

async fn vector_contract(engine: SemanticEngine, endpoint_var: &str) {
    use sigmie::engine::{BulkOperation, Client, Refresh};
    use sigmie::search::{Field, Properties, Search};

    let endpoint = std::env::var(endpoint_var).unwrap();
    let client = Client::new(&endpoint, engine).unwrap();
    let index = format!("sigmie-rust-semantic-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    let image = "https://example.com/cover.jpg";
    let mut exact = VectorField::accuracy(7, 4).unwrap();
    exact.similarity = Some(Similarity::DotProduct);
    exact.normalize = false;
    let mut cover = SemanticField::new("cover", [VectorField::accuracy(1, 4).unwrap()]);
    cover.kind = FieldKind::Image;
    let fields = [SemanticField::new("title", [exact]), cover];
    let props = Properties::new([Field::new("title", "text"), Field::new("cover", "keyword"), Field::new("brand", "keyword")]);

    let mut definition = sigmie::search::analysis::Analysis::default().index_body(&props, 1, 0);
    definition["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine).unwrap();
    if engine == SemanticEngine::OpenSearch { definition["settings"]["index.knn"] = json!(true); }
    client.put_index(&index, &definition).await.unwrap();
    let result: sigmie::semantic::Result<(Vec<String>, Vec<String>, Vec<Value>)> = async {
        let adapter = embeddings(10, &[
            ("better", &[-2.0, 0.0, 0.0, 0.0]),
            ("worse", &[-3.0, 0.0, 0.0, 0.0]),
            (image, &[1.0, 0.0, 0.0, 0.0]),
            ("https://example.com/other.jpg", &[0.0, 1.0, 0.0, 0.0]),
        ]);
        let providers = HashMap::from([("default".into(), &adapter as &dyn EmbeddingProvider)]);
        let docs = embed_documents(&[
            json!({"title": "better", "cover": image, "brand": "books"}),
            json!({"title": "worse", "cover": "https://example.com/other.jpg", "brand": "music"}),
        ], &fields, &providers, None).await?;
        let ops = [BulkOperation::upsert("better", docs[0].clone()), BulkOperation::upsert("worse", docs[1].clone())];
        let bulk = client.bulk(&index, &ops, Refresh::WaitFor, false).await?;
        if bulk.failures().next().is_some() {
            return Err(SemanticError::InvalidResponse(format!("Failed to index semantic fixtures: {bulk:?}")));
        }

        let search = SemanticSearch { engine, ..Default::default() };
        let mut keywords = Search::new(&props);
        keywords.engine = engine;
        keywords.no_keyword_search = true;
        let mut exact_query = SemanticQuery::new(SemanticInput::Vector(vec![1.0, 0.0, 0.0, 0.0]));
        exact_query.fields = Some(vec!["title".into()]);
        let body = search.make_request(&keywords, &fields, &[exact_query], &providers, &mut HashMap::new(), false).await?;
        let exact = client.search(&index, &body).await?.hits()?.into_iter().filter_map(|hit| hit.document.id).collect();

        keywords.filters = "brand:books".into();
        let mut query_image = SemanticQuery::new(SemanticInput::Image(image.into()));
        query_image.fields = Some(vec!["cover".into()]);
        let body = search.make_request(&keywords, &fields, &[query_image], &providers, &mut HashMap::new(), false).await?;
        let image = client.search(&index, &body).await?.hits()?.into_iter().filter_map(|hit| hit.document.id).collect();
        let recommend = Recommendation {
            fields: vec![("title".into(), 1.0)],
            seed_ids: vec!["better".into()],
            top_k: 2,
            ..Default::default()
        };
        let recommended = recommend.hits(&client, &index, &fields).await?;
        Ok((exact, image, recommended))
    }.await;
    client.delete_index(&index).await.unwrap();
    let (exact, images, recommended) = result.unwrap();
    assert_eq!(exact, ["better", "worse"]);
    assert_eq!(images, ["better"]);
    assert_eq!(recommended.len(), 1);
    assert_eq!(recommended[0]["_id"], "worse");
    assert!(recommended[0]["_source"].get("_embeddings").is_none());
}

#[path = "semantic/providers_cases.rs"]
mod provider_cases;

#[tokio::test]
async fn prepared_vectors_respect_scoped_fields_weights_pagination_and_highlighting() {
    use sigmie::search::{Field, Properties, Search};
    let fields = ["title","1","01","body"].map(|path| SemanticField::new(path,[VectorField::accuracy(1,2).unwrap()]));
    let props = Properties::new(fields.iter().map(|field| Field::new(&field.path,"text")));
    let empty = HashMap::new();
    let mut pools = HashMap::new();
    let build = SemanticSearch::default();
    let query = SemanticQuery::new(SemanticInput::Vector(vec![1.,0.]));
    let mut search = Search::new(&props);
    search.no_keyword_search = true;
    search.weights.insert("title".into(),4.);
    search.highlighting(&["title"],"<em>","</em>");
    search.size=1;
    search.after(vec![json!(1)]);
    let body = build.make_request(&search,&fields,std::slice::from_ref(&query),&empty,&mut pools,false).await.unwrap();
    let clauses = body["knn"].as_array().unwrap();
    assert_eq!(clauses.len(),4);
    let options = |name:&str| clauses.iter().find(|clause|clause["field"].as_str().unwrap().starts_with(&format!("_embeddings.{name}."))).unwrap();
    assert_eq!(options("title")["boost"],4.);
    assert_eq!(options("body")["boost"],1.);
    assert!(options("title")["k"].as_u64().unwrap()>1);
    assert_eq!(body["highlight"]["fields"]["title"]["type"],"unified");
    assert_eq!(body["search_after"],json!([1]));
    assert_eq!(body.pointer("/query/bool/must/1/bool/should/0"),Some(&dsl::match_none()));

    let mut exact_name = query.clone();
    exact_name.fields=Some(vec!["01".into()]);
    search.fields=Some(vec!["title".into()]);
    let body = build.make_request(&search,&fields,&[exact_name],&empty,&mut pools,false).await.unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(),1);
    assert!(body["knn"][0]["field"].as_str().unwrap().starts_with("_embeddings.01."));
    let named = props.with_name("product");
    let mut relative = query.clone();
    relative.fields=Some(vec!["title".into()]);
    let body = build.make_request(&Search::new(&named),&fields,&[relative],&empty,&mut pools,false).await.unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(),1);
    assert!(body["knn"][0]["field"].as_str().unwrap().starts_with("_embeddings.product.title."));

    let mut empty_query = SemanticQuery::new(SemanticInput::Image("https://example.com/image.jpg".into()));
    empty_query.fields = Some(vec!["unmapped".into()]);
    let body = build.make_request(&Search::new(&named),&fields,&[empty_query],&empty,&mut pools,false).await.unwrap();
    assert!(body.get("knn").is_none());
    assert_eq!(body.pointer("/query/bool/must/1/bool/should/0"),Some(&dsl::match_none()));
}

#[tokio::test]
async fn providers_send_requested_dimensions_and_normalize_only_the_selected_field() {
    use sigmie::search::{Field, Properties, Search};
    let vector = |dimension,api:&str| {
        let mut field = VectorField::accuracy(1,dimension).unwrap();
        field.api=Some(api.into());
        field
    };
    let mut scaled = vector(2,"0");
    scaled.normalize=false;
    scaled.similarity=Some(Similarity::Euclidean);
    let mut unit = vector(2,"0");
    unit.similarity=Some(Similarity::DotProduct);
    let mut photo=SemanticField::new("photo",[vector(2,"clip")]);
    photo.kind=FieldKind::Image;
    let fields=[SemanticField::new("raw",[scaled]),SemanticField::new("unit",[unit,vector(3,"other")]),photo];
    let props=Properties::new(fields.iter().map(|f|Field::new(&f.path,"text")));
    let search=Search::new(&props);
    let text=embeddings(8,&[("guide",&[3.,4.])]);
    let other=embeddings(8,&[("guide",&[1.,2.,3.])]);
    let image=embeddings(8,&[("https://example.com/book.jpg",&[0.,2.])]);
    let providers:HashMap<String,&dyn EmbeddingProvider>=HashMap::from([
        ("0".into(),&text as &dyn EmbeddingProvider),("other".into(),&other as &dyn EmbeddingProvider),("clip".into(),&image as &dyn EmbeddingProvider)
    ]);
    let mut query=SemanticQuery::new(SemanticInput::Text("guide".into()));
    query.fields=Some(vec!["raw".into(),"unit".into()]);
    query.dimensions=Some(2);
    let builder=SemanticSearch::default();
    let mut pools=HashMap::new();
    let body=builder.make_request(&search,&fields,&[query.clone()],&providers,&mut pools,false).await.unwrap();
    let clauses=body["knn"].as_array().unwrap();
    assert_eq!(clauses.len(),2);
    assert_eq!(clauses[0]["query_vector"],json!([3.,4.]));
    assert_eq!(clauses[1]["query_vector"],json!([0.6,0.8]));
    assert_eq!(text.calls.lock().unwrap().as_slice(),[(EmbeddingMode::Query,vec![EmbedInput::new("guide",Some(2))])]);
    assert!(other.calls.lock().unwrap().is_empty());
    assert!(image.calls.lock().unwrap().is_empty());

    query.input=SemanticInput::Image("https://example.com/book.jpg".into());
    query.fields=Some(vec!["photo".into()]);
    let body=builder.make_request(&search,&fields,&[query],&providers,&mut pools,false).await.unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(),1);
    assert!(body["knn"][0]["field"].as_str().unwrap().starts_with("_embeddings.photo."));
    assert_eq!(image.calls.lock().unwrap().len(),1);
    assert_eq!(text.calls.lock().unwrap().len(),1);
    let mut supplied=SemanticQuery::new(SemanticInput::Vector(vec![3.,4.]));
    supplied.fields=Some(vec!["unit".into()]);
    let body=builder.make_request(&search,&fields,&[supplied],&providers,&mut pools,false).await.unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(),1);
    assert_eq!(body["knn"][0]["query_vector"],json!([0.6,0.8]));
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
async fn exact_similarity_scores_and_document_boosts_match_both_engines() -> std::result::Result<(),Box<dyn std::error::Error>> {
    use sigmie::engine::{BulkOperation,Client,Refresh};
    use sigmie::search::{analysis::Analysis, Field, Properties, Search};
    for (engine,variable) in [(SemanticEngine::Elasticsearch,"SIGMIE_TEST_ELASTICSEARCH"), (SemanticEngine::OpenSearch,"SIGMIE_TEST_OPENSEARCH")] {
        let client=Client::new(&std::env::var(variable)?,engine)?;
        let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let index=format!("sigmie-exact-scores-{nonce}");
        let mut fields=Vec::new();
        for (field,similarity) in [("dot",Similarity::DotProduct),("max",Similarity::MaxInnerProduct),
                                   ("euclidean",Similarity::Euclidean),("cosine",Similarity::Cosine)] {
            let mut vector=VectorField::accuracy(7,2)?;
            vector.similarity=Some(similarity);
            fields.push(SemanticField::new(field,[vector]));
        }
        fields.push(SemanticField::new("nearest",[VectorField::accuracy(1,2)?]));
        let mut props=Properties::new(fields.iter().map(|field|Field::new(&field.path,"text")));
        props.insert(Field::new("priority","float"));
        let mut definition=Analysis::default().index_body(&props,1,0);
        definition["mappings"]["properties"]["_embeddings"]=embedding_mapping(&fields,engine)?;
        if engine==SemanticEngine::OpenSearch { definition["settings"]["index.knn"]=json!(true); }
        client.put_index(&index,&definition).await?;
        let work=async {
            let mut writes=Vec::new();
            for (id,source,priority) in [("one",[-0.6,0.8],1),("same",[1.,0.],1),("opposite",[-1.,0.],1),("boosted",[0.,1.],5)] {
                let mut stored=json!({});
                for field in &fields {
                    let name=field.named_vectors().next().unwrap().1;
                    stored[&field.path][name]=if field.path=="nearest" {json!(source)} else {json!([{"vector":source}])};
                }
                writes.push(BulkOperation::upsert(id,json!({"nearest":id,"priority":priority,"_embeddings":stored})));
            }
            client.bulk(&index,&writes,Refresh::Immediate,false).await?;
            let execute=|path:&str, filter:&str, multiplier:f64, boost:bool| {
                let mut search=Search::new(&props);
                search.no_keyword_search=true;
                search.filters=filter.to_owned();
                search.size=1;
                let query=SemanticQuery {fields:Some(vec![path.to_owned()]), ..SemanticQuery::new(SemanticInput::Vector(vec![1.,0.]))};
                let semantic=SemanticSearch {engine,multiplier,document_boost:boost.then(|| DocumentBoost{field:"priority".into()}),..Default::default()};
                let fields=&fields;
                let client=&client;
                let index=&index;
                async move {
                    semantic.prepare_search(&search,fields,&[query],&HashMap::new(),&mut HashMap::new()).await?
                        .execute(client,index).await.map_err(SemanticError::from)
                }
            };
            let mut scores=Vec::new();
            for path in ["dot","max","euclidean","cosine"] {
                let response=execute(path,"_id:one",1.,false).await?;
                scores.push(response["hits"][0]["_score"].as_f64().ok_or("missing exact score")?);
            }
            let scaled=execute("cosine","_id:same",3.,false).await?;
            let opposite=execute("cosine","_id:opposite",1.,false).await?;
            let ranked=execute("nearest","",1.,true).await?;
            Ok::<_,Box<dyn std::error::Error>>((scores,scaled,opposite,ranked))
        }.await;
        client.delete_index(&index).await?;
        let (scores,scaled,opposite,ranked)=work?;
        for (actual,expected) in scores.iter().zip([0.4,1./1.6,1./(1.+3.2_f64.sqrt()),0.4]) {
            assert!((actual-expected).abs()<0.00001,"{engine:?} {actual} {expected}");
        }
        assert_eq!(scaled["hits"][0]["_score"],6.);
        assert_eq!(opposite["hits"][0]["_score"],0.);
        assert_eq!(ranked["hits"][0]["_id"],"boosted");
    }
    Ok(())
}
