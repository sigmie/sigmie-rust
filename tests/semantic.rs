#[path = "support/loopback.rs"]
#[allow(dead_code)]
mod loopback;

#[path = "support/json_fixture.rs"]
mod json_fixture;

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
            Ok(items
                .iter()
                .filter_map(|item| {
                    let source = match &item.value {
                        EmbeddingValue::Text(text) => text,
                        EmbeddingValue::Image(image) => image.url()?,
                    };
                    self.vectors.get(source).cloned()
                })
                .collect())
        })
    }
}

fn embeddings(limit: usize, items: &[(&str, &[f64])]) -> Embeddings {
    Embeddings {
        limit,
        vectors: items
            .iter()
            .map(|(key, value)| ((*key).into(), value.to_vec()))
            .collect(),
        ..Default::default()
    }
}

fn php_vector_number(path: &str, expected: &Value, actual: &Value) -> bool {
    let Some((parent, key)) = path.rsplit_once('/') else {
        return false;
    };
    let vector_component =
        key.parse::<usize>().is_ok() && (parent.ends_with("/query_vector") || parent.ends_with("/vector"));
    let knn_boost = key == "boost"
        && parent
            .strip_prefix("/knn/")
            .is_some_and(|index| index.parse::<usize>().is_ok());
    (vector_component || knn_boost) && json_fixture::php_integral_float(expected, actual)
}

fn assert_query_fixture(case: &str, expected: &Value, actual: &Value) {
    // The Rust writer handles query and kNN clauses. The other fields in the
    // capture belong to the outer PHP search builder.
    let clauses = |body: &Value| {
        Value::Object(
            ["query", "knn"]
                .into_iter()
                .filter_map(|key| body.get(key).map(|value| (key.into(), value.clone())))
                .collect(),
        )
    };
    if let Some(error) = json_fixture::diff_with(&clauses(expected), &clauses(actual), "", &php_vector_number) {
        panic!("{case} {error}");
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
        (
            SemanticEngine::OpenSearch,
            "opensearch_knn_and_exact",
            "opensearch_mapping",
        ),
    ] {
        let search = SemanticSearch {
            engine,
            multiplier: 0.25,
            filter: dsl::must(vec![dsl::term("brand", "book")]),
            ..Default::default()
        };
        let mut input = SemanticQuery::new(SemanticInput::Vector(vec![1.0, 0.0, 0.0, 0.0]));
        input.fields = Some(vec!["title".into(), "description".into()]);
        input.weight = 2.0;
        let clauses = search.clauses(&fields, &[input], &HashMap::new()).unwrap();
        let mut body = json!({});
        search.write_body(&mut body, vec![], clauses, true);
        assert_query_fixture(request, &expected[request], &body);
        let actual_mapping = embedding_mapping(&fields, engine).unwrap();
        if let Some(error) = json_fixture::diff(&expected[mapping]["_embeddings"], &actual_mapping, "/_embeddings") {
            panic!("{mapping} {error}");
        }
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
        assert_query_fixture(name, &expected[name], &body);
    }
}

#[test]
fn elasticsearch_knn_preserves_the_requested_k_and_caps_candidates() {
    let fields = [SemanticField::new("title", [VectorField::accuracy(3, 128).unwrap()])];
    let inputs = [SemanticQuery::new(SemanticInput::Vector(vec![9.; 128]))];
    for (k, candidates) in [(20, 1000), (1020, 10_000)] {
        let search = SemanticSearch {
            candidate_window: k,
            ..Default::default()
        };
        let clauses = search.clauses(&fields, &inputs, &HashMap::new()).unwrap();
        assert_eq!(clauses.knn[0]["k"], k);
        assert_eq!(clauses.knn[0]["num_candidates"], candidates);
    }
}

#[test]
fn hybrid_includes_keyword_clauses_and_moves_knn_under_document_boost() {
    let fields = fields();
    let mut search = SemanticSearch {
        candidate_window: 10_001,
        document_boost: Some(DocumentBoost {
            field: "priority".into(),
        }),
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
    assert_eq!(
        alternatives[1]["knn"]["filter"]["bool"]["filter"][1],
        body["post_filter"]
    );

    search.enabled = false;
    let clauses = search.clauses(&fields, inputs, &HashMap::new()).unwrap();
    search.write_body(&mut body, vec![keyword.clone()], clauses, true);
    assert_eq!(
        body["query"]["function_score"]["query"]["bool"]["must"][1]["bool"]["should"],
        json!([keyword])
    );
}

#[test]
fn mapping_uses_max_inner_product_for_scaled_dot_vectors_and_rejects_opensearch_flat() {
    let mut vector = VectorField::accuracy(3, 4).unwrap();
    vector.boosted_by = Some("weight".into());
    let mapped = vector.mapping(&FieldKind::Text, SemanticEngine::Elasticsearch).unwrap();
    assert_eq!(mapped["similarity"], "max_inner_product");
    vector.index_type("int8_flat").unwrap();
    assert_eq!(
        vector.mapping(&FieldKind::Text, SemanticEngine::Elasticsearch).unwrap()["index_options"],
        json!({"type": "int8_flat"})
    );
    assert!(matches!(
        vector.mapping(&FieldKind::Text, SemanticEngine::OpenSearch),
        Err(SemanticError::Configuration(_))
    ));
}

#[tokio::test]
async fn pool_batches_deduplicate_and_keep_the_first_seed() {
    let adapter = embeddings(
        2,
        &[("query", &[0.0, 5.0]), ("other", &[4.0, 0.0]), ("third", &[4.0, 4.0])],
    );
    let input = |text| EmbedInput::new(text, Some(2));
    let mut pool = VectorPool::default();
    pool.seed(input("query"), vec![3.0, 4.0]);
    pool.seed(input("query"), vec![0.0, 5.0]);
    pool.fetch_many(
        &adapter,
        &[input("query"), input("other"), input("other"), input("third")],
    )
    .await
    .unwrap();
    assert_eq!(pool.get(&input("query")).unwrap(), &[0.6, 0.8]);
    assert_eq!(pool.get(&input("other")).unwrap(), &[1.0, 0.0]);
    assert_eq!(
        adapter.calls.lock().unwrap().as_slice(),
        &[(EmbeddingMode::Query, vec![input("other"), input("third")])]
    );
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
    let clauses = search
        .prepare(&fields, &[input.clone(), input.clone()], &providers, &mut pools)
        .await
        .unwrap();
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
    let clauses = SemanticSearch::default()
        .prepare(
            &fields,
            &[SemanticQuery::new(SemanticInput::Text("q".into()))],
            &HashMap::new(),
            &mut pools,
        )
        .await
        .unwrap();
    assert_eq!(clauses.knn[0]["query_vector"], json!([1.0, 0.0]));
}

#[tokio::test]
async fn document_batches_nested_values_and_reuses_supplied_vectors() {
    let adapter = embeddings(
        2,
        &[("first", &[1.0, 0.0]), ("second", &[0.0, 1.0]), ("third", &[4.0, 0.0])],
    );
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
    assert_eq!(
        output[1]["_embeddings"]["rows"]["details"]["title"][&name],
        json!([1.0, 0.0])
    );
    assert_eq!(output[2], docs[2]);
    assert_eq!(
        adapter
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, inputs)| inputs.len())
            .collect::<Vec<_>>(),
        [2, 1]
    );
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
    let output = embed_documents(&docs, &[title.clone(), combo.clone()], &providers, None)
        .await
        .unwrap();
    assert_eq!(output[0]["details.summary"], "zero");
    assert_eq!(
        output[0]["_embeddings"]["title"][&name],
        json!([{"vector": [1.2, 1.6]}, {"vector": [0.0, 2.0]}])
    );
    assert_eq!(
        output[1]["_embeddings"]["title"][&name],
        json!([{"vector": [0.6, 0.8]}])
    );

    let mut cleared = output[0].clone();
    cleared["details.part"] = json!({"name": null});
    let changed = vec![vec!["details.summary".into()]];
    let output = embed_documents(&[cleared], &[title, combo], &providers, Some(&changed))
        .await
        .unwrap();
    assert_eq!(output[0].get("details.summary"), Some(&Value::Null));
    assert!(output[0]["_embeddings"]["details"]["summary"].is_null());
    assert_eq!(output[0]["_embeddings"]["title"][&name][1]["vector"], json!([0.0, 2.0]));
}

#[tokio::test]
async fn normalized_embeddings_keep_direction_at_the_smallest_positive_boost() {
    let mut vector = VectorField::accuracy(1, 128).unwrap();
    vector.boosted_by = Some("weight".into());
    let mut exact = VectorField::accuracy(7, 128).unwrap();
    exact.boosted_by = vector.boosted_by.clone();
    let approximate_name = vector.name(&FieldKind::Text);
    let exact_name = exact.name(&FieldKind::Text);
    let fields = [
        SemanticField::new("title", [vector]),
        SemanticField::new("exact", [exact]),
    ];
    let adapter = embeddings(10, &[("hello", &[1., 2., 3.])]);
    let providers = HashMap::from([("default".into(), &adapter as &dyn EmbeddingProvider)]);
    let documents = [
        json!({"title":"hello","exact":"hello","weight":1.0}),
        json!({"title":"hello","exact":"hello","weight":f64::from_bits(1)}),
    ];
    let output = embed_documents(&documents, &fields, &providers, None).await.unwrap();
    let regular = &output[0]["_embeddings"];
    let normalized = json!([1.0 / 14_f64.sqrt(), 2.0 / 14_f64.sqrt(), 3.0 / 14_f64.sqrt()]);
    assert_eq!(regular["title"][approximate_name], normalized);
    assert_eq!(regular["exact"][exact_name][0]["vector"], normalized);
    assert_eq!(&output[1]["_embeddings"], regular);
}

#[tokio::test]
async fn classification_uses_each_batch_and_eligible_label_and_drops_old_centroids() {
    let adapter = embeddings(
        1,
        &[
            ("east", &[1.0, 0.0]),
            ("west", &[-1.0, 0.0]),
            ("north", &[0.0, 1.0]),
            ("northeast", &[1.0, 1.0]),
            ("max", &[f64::MAX, f64::MAX]),
        ],
    );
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

    classification
        .input("max")
        .examples([Example::new("10", "max"), Example::new("10", "max")]);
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
    assert!(matches!(
        c.classify(&adapter).await,
        Err(SemanticError::Configuration(_))
    ));
    assert!(adapter.calls.lock().unwrap().is_empty());
    c.input("present");
    assert!(matches!(
        c.classify(&adapter).await,
        Err(SemanticError::InvalidResponse(_))
    ));
    assert_eq!(adapter.calls.lock().unwrap().len(), 1);
    c.labels(["absent"]);
    assert!(matches!(
        c.classify(&adapter).await,
        Err(SemanticError::Configuration(_))
    ));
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
        hit(
            "seed\x03id",
            json!({"_embeddings": {"title": {first: a, second: b}, "description": {
                "exact_dims4_dot_product_script": [{"vector": [0, 0, 1, 0]}]
            }}}),
        ),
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
    assert_eq!(
        knn[0]["filter"]["bool"]["filter"][1]["bool"]["must_not"][0]["ids"]["values"],
        json!(recommend.seed_ids)
    );
    assert_eq!(
        body["query"]["bool"]["must"][1]["bool"]["should"][1]["nested"]["path"],
        "_embeddings.description.exact_dims4_dot_product_script"
    );

    let searches = recommend
        .seed_searches(SemanticEngine::Elasticsearch, &fields, &seeds)
        .unwrap();
    assert_eq!(searches.len(), 2);
    assert_eq!(searches[0]["size"], 120);
    assert_eq!(searches[1]["size"], 120);
    assert_eq!(
        recommend.make(SemanticEngine::Elasticsearch, &[], &seeds).unwrap()["query"],
        dsl::match_none()
    );
    recommend.rank_window = Some(0);
    assert!(
        recommend
            .seed_searches(SemanticEngine::Elasticsearch, &fields, &seeds)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn diversification_understands_dotted_fields_and_ignores_weights_without_seeds() {
    let make = |id, vector: [i64; 2]| {
        hit(
            id,
            json!({"_embeddings": {"details": {"part.name": vector}}, "title": id}),
        )
    };
    let seed = make("seed", [1, 0]);
    let hits = [make("other", [0, 1]), make("similar", [1, 0])];
    let ranked = diversify(&hits, std::slice::from_ref(&seed), "details.part.name", 1, 0.5).unwrap();
    assert_eq!(ranked[0]["_id"], "similar");

    let mut recommend = Recommendation {
        fields: vec![("details.part.name".into(), 1.0)],
        mmr_lambda: Some(0.5),
        ..Default::default()
    };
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
    let ranked = Recommendation {
        fields: vec![("title".into(), 100.0)],
        top_k: 2,
        ..Default::default()
    };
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
    fn rerank<'a>(
        &'a self,
        documents: &'a [String],
        _query: &'a str,
        top_k: Option<usize>,
    ) -> ProviderFuture<'a, Vec<Ranking>> {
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
    let rerank = Rerank {
        query: Some("best".into()),
        top_k: Some(2),
        ..Default::default()
    };
    let result = rerank.run(&hits, &adapter).await.unwrap();
    assert_eq!(result[0]["_id"], "best");
    assert_eq!(result[1]["_id"], "middle");
    for key in ["_score", "highlight", "sort", "_matches"] {
        assert_eq!(result[0][key], hits[1][key]);
    }
    assert_eq!(result[0]["_rerank_score"], json!(0.9));
    {
        let calls = adapter.calls.lock().unwrap();
        assert_eq!(calls[0].1, Some(2));
        assert!(calls[0].0[1].contains("pages: 12"));
        assert!(calls[0].0[1].contains("title:"));
    }
    let malformed = Scores::new(&[(1, 0.9), (1, 0.5)]);
    assert!(matches!(
        rerank.run(&hits, &malformed).await,
        Err(SemanticError::InvalidResponse(_))
    ));
}

#[tokio::test]
async fn rerank_skips_blank_queries_and_zero_top_k_and_clamps_the_limit() {
    let adapter = Scores::new(&[(0, 0.75)]);
    let hits = [hit("only", json!({"title": "Guide"}))];
    for (query, k, count) in [(" \t\u{a0}", 2, 1), ("guide", 0, 0)] {
        let rerank = Rerank {
            query: Some(query.into()),
            top_k: Some(k),
            ..Default::default()
        };
        assert_eq!(rerank.run(&hits, &adapter).await.unwrap().len(), count);
    }
    assert!(adapter.calls.lock().unwrap().is_empty());
    let rerank = Rerank {
        query: Some("guide".into()),
        top_k: Some(5),
        ..Default::default()
    };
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
    let rerank = Rerank {
        query: Some("guide".into()),
        fields: vec!["tags".into(), "rows.0".into()],
        ..Default::default()
    };
    rerank.rerank_response(&mut response, &adapter, 0.5).await.unwrap();
    assert_eq!(response["hits"]["total"]["value"], 8);
    let hits = response["hits"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["_id"], "boundary");
    assert_eq!(hits[0]["_score"], 4);
    assert_eq!(hits[0]["_rerank_score"], json!(0.5));
    assert_eq!(
        adapter.calls.lock().unwrap()[0].0[0],
        "tags: 42 | false | book | |rows.0: first | second | "
    );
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
    let request = search
        .make_request(&keywords, &fields, inputs, &HashMap::new(), &mut HashMap::new(), false)
        .await
        .unwrap();
    assert_eq!(request["query"], base["query"]);
    assert_eq!(request["aggs"], base["aggs"]);
    assert_eq!(request["knn"][0]["boost"], json!(10.0));
    assert_eq!(request["knn"][0]["filter"]["bool"]["filter"][1], base["post_filter"]);

    let facets = search
        .make_request(&keywords, &fields, inputs, &HashMap::new(), &mut HashMap::new(), true)
        .await
        .unwrap();
    assert_eq!(facets["size"], 0);
    assert_eq!(
        facets["knn"][0]["filter"],
        base["query"]["bool"]["must"][0]["bool"]["filter"][0]
    );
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
        [one, two].map(|source| EmbedInput::image(ImageInput::parse(source).unwrap(), Some(2)))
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
async fn disabling_semantic_search_drops_the_live_knn_hit() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use sigmie::SigmieIndex;
    use sigmie::engine::{Client, Document, Refresh};
    use sigmie::search::{Field, Properties};
    use std::sync::Arc;

    for (engine, variable) in [
        (SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(variable)?, engine)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let name = format!("sigmie-semantic-toggle-{}-{nonce}", std::process::id());
        let props = Properties::new([Field::new("title", "text")]);
        let field = SemanticField::new("title", [VectorField::accuracy(3, 128)?]);
        let vector = vec![0.1; 128];
        let provider = embeddings(1, &[("telephone", &vector)]);
        let index = SigmieIndex::new(client, name, props)?
            .with_semantic_fields([field])
            .with_embedding_provider("default", Arc::new(provider));
        index.create().await?;
        let result = async {
            index
                .collect()
                .with_refresh(Refresh::WaitFor)
                .add(Document::new(json!({"title":"telephone"})).with_id("one"))
                .await?;
            let inputs = [SemanticQuery::new(SemanticInput::Vector(vector))];
            let search = index.search("penguin").semantic_with(&inputs, |settings| {
                settings.candidate_window = 1020;
            });
            let enabled = search.get().await?;
            let disabled = search
                .semantic_with(&inputs, |settings| settings.enabled = false)
                .get()
                .await?;
            Ok::<_, sigmie::engine::Error>((enabled, disabled))
        }
        .await;
        index.delete().await?;
        let (enabled, disabled) = result?;
        assert_eq!(enabled.hits().len(), 1, "{engine:?}");
        assert_eq!(enabled.hits()[0].document.id.as_deref(), Some("one"), "{engine:?}");
        assert!(disabled.hits().is_empty(), "{engine:?}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
async fn vector_pages_batch_facet_counts_and_score_all_fields_before_limiting() {
    use sigmie::engine::{BulkOperation, Client, Refresh};
    use sigmie::search::{Field, MultiSearch, Properties, Search, analysis::Analysis};
    for (engine, variable) in [
        (SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(variable).unwrap(), engine).unwrap();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let index = format!("sigmie-vector-pages-{nonce}");
        let props = Properties::new([
            Field::new("title", "text"),
            Field::new("summary", "text"),
            Field::new("brand", "keyword").disjunctive(),
        ]);
        let vector = VectorField::accuracy(1, 2).unwrap();
        let name = vector.name(&FieldKind::Text);
        let fields = [
            SemanticField::new("title", [vector.clone()]),
            SemanticField::new("summary", [vector]),
        ];
        let mut definition = Analysis::default().index_body(&props, 1, 0);
        definition["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine).unwrap();
        if engine == SemanticEngine::OpenSearch {
            definition["settings"]["index.knn"] = json!(true);
        }
        client.put_index(&index, &definition).await.unwrap();
        let run = async {
            let rows = [
                ("title", "dell", [1., 0.], [-1., 0.]),
                ("summary", "dell", [-1., 0.], [1., 0.]),
                ("both", "hp", [0.8, 0.6], [0.8, 0.6]),
            ];
            let writes = rows.map(|(id,brand,title,summary)| BulkOperation::upsert(id, json!({
                "title":id,"summary":id,"brand":brand,"_embeddings":{"title":{&name:title},"summary":{&name:summary}}
            })));
            let bulk = client.bulk(&index, &writes, Refresh::Immediate, false).await?;
            if bulk.failures().next().is_some() {
                return Err(SemanticError::InvalidResponse(format!("{bulk:?}")));
            }
            let semantic = SemanticSearch {
                engine,
                ..Default::default()
            };
            let inputs = [SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))];
            let mut search = Search::new(&props);
            search.no_keyword_search = true;
            search.size = 1;
            let providers = HashMap::new();
            let mut pools = HashMap::new();
            let page = semantic
                .prepare_search(&search, &fields, &inputs, &providers, &mut pools)
                .await?
                .execute(&client, &index)
                .await?;
            search.offset(1);
            let second = semantic
                .prepare_search(&search, &fields, &inputs, &providers, &mut pools)
                .await?
                .execute(&client, &index)
                .await?;
            search.offset(0);
            search.size = 2;
            let mut grouped = search.clone();
            grouped.unique_by("brand", 0);
            let groups = semantic
                .prepare_search(&grouped, &fields, &inputs, &providers, &mut pools)
                .await?
                .execute(&client, &index)
                .await?;
            grouped.facets = "brand".into();
            grouped.selection = "brand:'dell'".into();
            grouped.sort = "brand:asc".into();
            grouped.after(vec![json!("dell")]);
            let prepared_grouped = semantic
                .prepare_search(&grouped, &fields, &inputs, &providers, &mut pools)
                .await?;
            let mut scan = prepared_grouped.lazy(&client, &index, 2).await?;
            let mut scanned_brands = Vec::new();
            while let Some(hit) = scan.next_hit().await? {
                scanned_brands.push(hit["_source"]["brand"].clone());
            }
            search.facets = "brand".into();
            search.selection = "brand:'dell'".into();
            let prepared = semantic
                .prepare_search(&search, &fields, &inputs, &providers, &mut pools)
                .await?;
            let selected = prepared.execute(&client, &index).await?;
            let mut batch = MultiSearch::new();
            let mut hp = Search::new(&props);
            hp.filters = "brand:'hp'".into();
            batch.semantic(&index, "selected", prepared).add(&index, "hp", hp);
            let batched = batch.execute(&client).await?;
            Ok::<_, SemanticError>((page, second, groups, scanned_brands, selected, batched))
        }
        .await;
        client.delete_index(&index).await.unwrap();
        let (page, second, groups, scanned_brands, selected, batched) = run.unwrap();
        assert_eq!(page["hits"][0]["_id"], "both", "{engine:?}");
        assert_eq!(page["total"], 3);
        assert_eq!(second["total"], 3);
        assert_ne!(second["hits"][0]["_id"], "both");
        assert_eq!(groups["hits"].as_array().unwrap().len(), 2);
        assert_ne!(
            groups["hits"][0]["_source"]["brand"],
            groups["hits"][1]["_source"]["brand"]
        );
        assert_eq!(scanned_brands, [json!("dell")], "{engine:?}");
        assert_eq!(selected["facets"]["brand"], json!({"dell":2,"hp":1}));
        assert_eq!(selected["semantic"], true);
        assert_eq!(selected["hits"].as_array().unwrap().len(), 2);
        for hit in selected["hits"].as_array().unwrap() {
            assert_eq!(hit["_source"]["brand"], "dell");
        }
        assert_eq!(batched.entries()[0].value()["facets"], selected["facets"]);
        assert_eq!(batched.entries()[0].value()["semantic"], true);
        assert_eq!(batched.entries()[1].value()["semantic"], false);
        assert_eq!(batched.entries()[1].value()["hits"][0]["_id"], "both");
    }
}

async fn vector_contract(engine: SemanticEngine, endpoint_var: &str) {
    use sigmie::engine::{BulkOperation, Client, Refresh};
    use sigmie::search::{Field, Properties, Search};

    let endpoint = std::env::var(endpoint_var).unwrap();
    let client = Client::new(&endpoint, engine).unwrap();
    let index = format!(
        "sigmie-rust-semantic-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let image = "https://example.com/cover.jpg";
    let mut exact = VectorField::accuracy(7, 4).unwrap();
    exact.similarity = Some(Similarity::DotProduct);
    exact.normalize = false;
    let mut cover = SemanticField::new("cover", [VectorField::accuracy(1, 4).unwrap()]);
    cover.kind = FieldKind::Image;
    let fields = [SemanticField::new("title", [exact]), cover];
    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("cover", "keyword"),
        Field::new("brand", "keyword"),
    ]);

    let mut definition = sigmie::search::analysis::Analysis::default().index_body(&props, 1, 0);
    definition["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine).unwrap();
    if engine == SemanticEngine::OpenSearch {
        definition["settings"]["index.knn"] = json!(true);
    }
    client.put_index(&index, &definition).await.unwrap();
    let result: sigmie::semantic::Result<(Vec<String>, Vec<String>, Vec<Value>)> = async {
        let adapter = embeddings(
            10,
            &[
                ("better", &[-2.0, 0.0, 0.0, 0.0]),
                ("worse", &[-3.0, 0.0, 0.0, 0.0]),
                (image, &[1.0, 0.0, 0.0, 0.0]),
                ("https://example.com/other.jpg", &[0.0, 1.0, 0.0, 0.0]),
            ],
        );
        let providers = HashMap::from([("default".into(), &adapter as &dyn EmbeddingProvider)]);
        let docs = embed_documents(
            &[
                json!({"title": "better", "cover": image, "brand": "books"}),
                json!({"title": "worse", "cover": "https://example.com/other.jpg", "brand": "music"}),
            ],
            &fields,
            &providers,
            None,
        )
        .await?;
        let ops = [
            BulkOperation::upsert("better", docs[0].clone()),
            BulkOperation::upsert("worse", docs[1].clone()),
        ];
        let bulk = client.bulk(&index, &ops, Refresh::WaitFor, false).await?;
        if bulk.failures().next().is_some() {
            return Err(SemanticError::InvalidResponse(format!(
                "Failed to index semantic fixtures: {bulk:?}"
            )));
        }

        let search = SemanticSearch {
            engine,
            ..Default::default()
        };
        let mut keywords = Search::new(&props);
        keywords.engine = engine;
        keywords.no_keyword_search = true;
        let mut exact_query = SemanticQuery::new(SemanticInput::Vector(vec![1.0, 0.0, 0.0, 0.0]));
        exact_query.fields = Some(vec!["title".into()]);
        let body = search
            .make_request(
                &keywords,
                &fields,
                &[exact_query],
                &providers,
                &mut HashMap::new(),
                false,
            )
            .await?;
        let exact = client
            .search(&index, &body)
            .await?
            .hits()?
            .into_iter()
            .filter_map(|hit| hit.document.id)
            .collect();

        keywords.filters = "brand:books".into();
        let mut query_image = SemanticQuery::new(SemanticInput::image(image).unwrap());
        query_image.fields = Some(vec!["cover".into()]);
        let body = search
            .make_request(
                &keywords,
                &fields,
                &[query_image],
                &providers,
                &mut HashMap::new(),
                false,
            )
            .await?;
        let image = client
            .search(&index, &body)
            .await?
            .hits()?
            .into_iter()
            .filter_map(|hit| hit.document.id)
            .collect();
        let recommend = Recommendation {
            fields: vec![("title".into(), 1.0)],
            seed_ids: vec!["better".into()],
            top_k: 2,
            ..Default::default()
        };
        let recommended = recommend.hits(&client, &index, &fields).await?;
        Ok((exact, image, recommended))
    }
    .await;
    client.delete_index(&index).await.unwrap();
    let (exact, images, recommended) = result.unwrap();
    assert_eq!(exact, ["better", "worse"]);
    assert_eq!(images, ["better"]);
    assert_eq!(recommended.len(), 1);
    assert_eq!(recommended[0]["_id"], "worse");
    assert!(recommended[0]["_source"].get("_embeddings").is_none());
}

#[path = "semantic/fakes.rs"]
mod fakes;

#[path = "semantic/classification.rs"]
mod classification;

#[path = "semantic/image.rs"]
mod image;

#[path = "semantic/providers.rs"]
mod providers;

#[path = "semantic/recommendation.rs"]
mod recommendation;

#[path = "semantic/rerank.rs"]
mod rerank;

#[path = "semantic/vector.rs"]
mod vector;

#[tokio::test]
async fn prepared_vectors_respect_scoped_fields_weights_pagination_and_highlighting() {
    use sigmie::search::{Field, Properties, Search};
    let fields =
        ["title", "1", "01", "body"].map(|path| SemanticField::new(path, [VectorField::accuracy(1, 2).unwrap()]));
    let props = Properties::new(fields.iter().map(|field| Field::new(&field.path, "text")));
    let empty = HashMap::new();
    let mut pools = HashMap::new();
    let build = SemanticSearch::default();
    let query = SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]));
    let mut search = Search::new(&props);
    search.no_keyword_search = true;
    search.weights.insert("title".into(), 4.);
    search.highlighting(&["title"], "<em>", "</em>");
    search.size = 1;
    search.after(vec![json!(1)]);
    let body = build
        .make_request(
            &search,
            &fields,
            std::slice::from_ref(&query),
            &empty,
            &mut pools,
            false,
        )
        .await
        .unwrap();
    let clauses = body["knn"].as_array().unwrap();
    assert_eq!(clauses.len(), 4);
    let options = |name: &str| {
        clauses
            .iter()
            .find(|clause| {
                clause["field"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("_embeddings.{name}."))
            })
            .unwrap()
    };
    assert_eq!(options("title")["boost"], 4.);
    assert_eq!(options("body")["boost"], 1.);
    assert!(options("title")["k"].as_u64().unwrap() > 1);
    assert_eq!(body["highlight"]["fields"]["title"]["type"], "unified");
    assert_eq!(body["search_after"], json!([1]));
    assert_eq!(
        body.pointer("/query/bool/must/1/bool/should/0"),
        Some(&dsl::match_none())
    );

    let mut exact_name = query.clone();
    exact_name.fields = Some(vec!["01".into()]);
    search.fields = Some(vec!["title".into()]);
    let body = build
        .make_request(&search, &fields, &[exact_name], &empty, &mut pools, false)
        .await
        .unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(), 1);
    assert!(body["knn"][0]["field"].as_str().unwrap().starts_with("_embeddings.01."));
    let named = props.with_name("product");
    let mut relative = query.clone();
    relative.fields = Some(vec!["title".into()]);
    let body = build
        .make_request(&Search::new(&named), &fields, &[relative], &empty, &mut pools, false)
        .await
        .unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(), 1);
    assert!(
        body["knn"][0]["field"]
            .as_str()
            .unwrap()
            .starts_with("_embeddings.product.title.")
    );

    let mut empty_query = SemanticQuery::new(SemanticInput::image("https://example.com/image.jpg").unwrap());
    empty_query.fields = Some(vec!["unmapped".into()]);
    let body = build
        .make_request(&Search::new(&named), &fields, &[empty_query], &empty, &mut pools, false)
        .await
        .unwrap();
    assert!(body.get("knn").is_none());
    assert_eq!(
        body.pointer("/query/bool/must/1/bool/should/0"),
        Some(&dsl::match_none())
    );
}

#[tokio::test]
async fn explicit_empty_semantic_field_lists_skip_vector_queries() {
    use sigmie::search::{Field, Properties, Search};

    let props = Properties::new([Field::new("title", "text"), Field::new("body", "text")]);
    let fields = ["title", "body"].map(|path| SemanticField::new(path, [VectorField::accuracy(3, 128).unwrap()]));
    for engine in [SemanticEngine::Elasticsearch, SemanticEngine::OpenSearch] {
        let mut keywords = Search::new(&props);
        keywords.engine = engine;
        keywords.no_keyword_search = true;
        keywords.query("q");
        let settings = SemanticSearch {
            engine,
            ..Default::default()
        };
        for (search_fields, query_fields, expected_vectors) in [
            (vec![], None, 0),
            (vec!["title".into()], Some(vec![]), 0),
            (vec!["title".into()], None, 1),
        ] {
            keywords.fields = Some(search_fields);
            let mut query = SemanticQuery::new(SemanticInput::Vector(vec![9.; 128]));
            query.dimensions = Some(128);
            query.fields = query_fields;
            let body = settings
                .make_request(
                    &keywords,
                    &fields,
                    &[query],
                    &HashMap::new(),
                    &mut HashMap::new(),
                    false,
                )
                .await
                .unwrap();
            let vectors = match engine {
                SemanticEngine::Elasticsearch => body["knn"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|clause| clause["field"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                SemanticEngine::OpenSearch => body["query"]["bool"]["must"][1]["bool"]["should"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|clause| clause["knn"].as_object())
                    .flat_map(|clause| clause.keys().map(String::as_str))
                    .collect(),
            };
            assert_eq!(vectors.len(), expected_vectors, "{engine:?}");
            for path in vectors {
                assert!(path.starts_with("_embeddings.title."), "{engine:?}: {path}");
            }
        }
    }
}

#[tokio::test]
async fn providers_send_requested_dimensions_and_normalize_only_the_selected_field() {
    use sigmie::search::{Field, Properties, Search};
    let vector = |dimension, api: &str| {
        let mut field = VectorField::accuracy(1, dimension).unwrap();
        field.api = Some(api.into());
        field
    };
    let mut scaled = vector(2, "0");
    scaled.normalize = false;
    scaled.similarity = Some(Similarity::Euclidean);
    let mut unit = vector(2, "0");
    unit.similarity = Some(Similarity::DotProduct);
    let mut photo = SemanticField::new("photo", [vector(2, "clip")]);
    photo.kind = FieldKind::Image;
    let fields = [
        SemanticField::new("raw", [scaled]),
        SemanticField::new("unit", [unit, vector(3, "other")]),
        photo,
    ];
    let props = Properties::new(fields.iter().map(|f| Field::new(&f.path, "text")));
    let search = Search::new(&props);
    let text = embeddings(8, &[("guide", &[3., 4.])]);
    let other = embeddings(8, &[("guide", &[1., 2., 3.])]);
    let image = embeddings(8, &[("https://example.com/book.jpg", &[0., 2.])]);
    let providers: HashMap<String, &dyn EmbeddingProvider> = HashMap::from([
        ("0".into(), &text as &dyn EmbeddingProvider),
        ("other".into(), &other as &dyn EmbeddingProvider),
        ("clip".into(), &image as &dyn EmbeddingProvider),
    ]);
    let mut query = SemanticQuery::new(SemanticInput::Text("guide".into()));
    query.fields = Some(vec!["raw".into(), "unit".into()]);
    query.dimensions = Some(2);
    let builder = SemanticSearch::default();
    let mut pools = HashMap::new();
    let body = builder
        .make_request(&search, &fields, &[query.clone()], &providers, &mut pools, false)
        .await
        .unwrap();
    let clauses = body["knn"].as_array().unwrap();
    assert_eq!(clauses.len(), 2);
    assert_eq!(clauses[0]["query_vector"], json!([3., 4.]));
    assert_eq!(clauses[1]["query_vector"], json!([0.6, 0.8]));
    assert_eq!(
        text.calls.lock().unwrap().as_slice(),
        [(EmbeddingMode::Query, vec![EmbedInput::new("guide", Some(2))])]
    );
    assert!(other.calls.lock().unwrap().is_empty());
    assert!(image.calls.lock().unwrap().is_empty());

    query.input = SemanticInput::image("https://example.com/book.jpg").unwrap();
    query.fields = Some(vec!["photo".into()]);
    let body = builder
        .make_request(&search, &fields, &[query], &providers, &mut pools, false)
        .await
        .unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(), 1);
    assert!(
        body["knn"][0]["field"]
            .as_str()
            .unwrap()
            .starts_with("_embeddings.photo.")
    );
    assert_eq!(image.calls.lock().unwrap().len(), 1);
    assert_eq!(text.calls.lock().unwrap().len(), 1);
    let mut supplied = SemanticQuery::new(SemanticInput::Vector(vec![3., 4.]));
    supplied.fields = Some(vec!["unit".into()]);
    let body = builder
        .make_request(&search, &fields, &[supplied], &providers, &mut pools, false)
        .await
        .unwrap();
    assert_eq!(body["knn"].as_array().unwrap().len(), 1);
    assert_eq!(body["knn"][0]["query_vector"], json!([0.6, 0.8]));
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
async fn exact_similarity_scores_and_document_boosts_match_both_engines()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use sigmie::engine::{BulkOperation, Client, Refresh};
    use sigmie::search::{Field, Properties, Search, analysis::Analysis};
    for (engine, variable) in [
        (SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(variable)?, engine)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let index = format!("sigmie-exact-scores-{nonce}");
        let mut fields = Vec::new();
        for (field, similarity) in [
            ("dot", Similarity::DotProduct),
            ("max", Similarity::MaxInnerProduct),
            ("euclidean", Similarity::Euclidean),
            ("cosine", Similarity::Cosine),
        ] {
            let mut vector = VectorField::accuracy(7, 2)?;
            vector.similarity = Some(similarity);
            fields.push(SemanticField::new(field, [vector]));
        }
        fields.push(SemanticField::new("nearest", [VectorField::accuracy(1, 2)?]));
        let mut props = Properties::new(fields.iter().map(|field| Field::new(&field.path, "text")));
        props.insert(Field::new("priority", "float"));
        let mut definition = Analysis::default().index_body(&props, 1, 0);
        definition["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine)?;
        if engine == SemanticEngine::OpenSearch {
            definition["settings"]["index.knn"] = json!(true);
        }
        client.put_index(&index, &definition).await?;
        let work = async {
            let mut writes = Vec::new();
            for (id, source, priority) in [
                ("one", [-0.6, 0.8], 1),
                ("same", [1., 0.], 1),
                ("opposite", [-1., 0.], 1),
                ("boosted", [0., 1.], 5),
            ] {
                let mut stored = json!({});
                for field in &fields {
                    let name = field.named_vectors().next().unwrap().1;
                    stored[&field.path][name] = if field.path == "nearest" {
                        json!(source)
                    } else {
                        json!([{"vector":source}])
                    };
                }
                writes.push(BulkOperation::upsert(
                    id,
                    json!({"nearest":id,"priority":priority,"_embeddings":stored}),
                ));
            }
            client.bulk(&index, &writes, Refresh::Immediate, false).await?;
            let execute = |path: &str, filter: &str, multiplier: f64, boost: bool| {
                let mut search = Search::new(&props);
                search.no_keyword_search = true;
                search.filters = filter.to_owned();
                search.size = 1;
                let query = SemanticQuery {
                    fields: Some(vec![path.to_owned()]),
                    ..SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))
                };
                let semantic = SemanticSearch {
                    engine,
                    multiplier,
                    document_boost: boost.then(|| DocumentBoost {
                        field: "priority".into(),
                    }),
                    ..Default::default()
                };
                let fields = &fields;
                let client = &client;
                let index = &index;
                async move {
                    semantic
                        .prepare_search(&search, fields, &[query], &HashMap::new(), &mut HashMap::new())
                        .await?
                        .execute(client, index)
                        .await
                        .map_err(SemanticError::from)
                }
            };
            let mut scores = Vec::new();
            for path in ["dot", "max", "euclidean", "cosine"] {
                let response = execute(path, "_id:one", 1., false).await?;
                scores.push(response["hits"][0]["_score"].as_f64().ok_or("missing exact score")?);
            }
            let scaled = execute("cosine", "_id:same", 3., false).await?;
            let opposite = execute("cosine", "_id:opposite", 1., false).await?;
            let ranked = execute("nearest", "", 1., true).await?;
            Ok::<_, Box<dyn std::error::Error>>((scores, scaled, opposite, ranked))
        }
        .await;
        client.delete_index(&index).await?;
        let (scores, scaled, opposite, ranked) = work?;
        for (actual, expected) in scores.iter().zip([0.4, 1. / 1.6, 1. / (1. + 3.2_f64.sqrt()), 0.4]) {
            assert!((actual - expected).abs() < 0.00001, "{engine:?} {actual} {expected}");
        }
        assert_eq!(scaled["hits"][0]["_score"], 6.);
        assert_eq!(opposite["hits"][0]["_score"], 0.);
        assert_eq!(ranked["hits"][0]["_id"], "boosted");
    }
    Ok(())
}

#[tokio::test]
async fn document_semantics_join_nested_values_keep_zero_and_apply_numeric_boosts() {
    let lookup = embeddings(
        20,
        &[("alpha bio beta bio", &[3., 4.]), ("0", &[3., 4.]), ("book", &[3., 4.])],
    );
    let providers: HashMap<String, &dyn EmbeddingProvider> =
        HashMap::from([("default".into(), &lookup as &dyn EmbeddingProvider)]);
    let vector = VectorField::accuracy(1, 2).unwrap();
    let mut scaled = vector.clone();
    scaled.boosted_by = Some("items.0".into());
    scaled.normalize = false;
    let fields = [
        SemanticField::new("profile.bio", [vector.clone()]),
        SemanticField::new("title", [vector.clone()]),
        SemanticField::new("comments.body", [vector.clone()]),
        SemanticField::new("items.title", [scaled.clone()]),
    ];
    let input = json!({"title":"0","comments":[{"body":"0"}],"profile":[{"bio":"alpha bio"},{"bio":"beta bio"}],
                       "items":[{"0":[2],"title":"book"}]});
    let out = embed_documents(&[input], &fields, &providers, None).await.unwrap();
    let tree = &out[0]["_embeddings"];
    let key = vector.name(&FieldKind::Text);
    assert_eq!(tree["profile"]["bio"][&key], json!([0.6, 0.8]));
    assert_eq!(tree["title"][&key], json!([0.6, 0.8]));
    assert_eq!(tree["comments"]["body"][&key], json!([0.6, 0.8]));
    assert_eq!(tree["items"]["title"][scaled.name(&FieldKind::Text)], json!([6., 8.]));
    let calls = lookup.calls.lock().unwrap().clone();
    assert_eq!(
        calls[0].1.iter().map(|i| i.text().unwrap()).collect::<Vec<_>>(),
        ["alpha bio beta bio", "0", "0", "book"]
    );
    let stored = json!({"title":"book","_embeddings":{"title":{&key:[0.25,0.25]}}});
    let blank = json!({"title":"","comments":[{"body":""}]});
    let out = embed_documents(&[stored.clone(), blank], &fields[1..3], &providers, None)
        .await
        .unwrap();
    assert_eq!(out[0], stored);
    assert_eq!(lookup.calls.lock().unwrap().len(), calls.len());
    for replacement in [
        json!([]),
        Value::Null,
        json!([{"author":"Ada"}]),
        json!({"author":"Ada"}),
    ] {
        let docs = embed_documents(&[json!({"comments":replacement})], &fields[2..3], &providers, None)
            .await
            .unwrap();
        if replacement.is_object() {
            assert!(docs[0].get("_embeddings").is_none());
        } else {
            assert_eq!(docs[0]["_embeddings"], json!({"comments":{"body":null}}));
        }
    }
    assert_eq!(scaled.effective_similarity(&FieldKind::Text), Similarity::DotProduct);
    assert_eq!(vector.effective_similarity(&FieldKind::Image), Similarity::Euclidean);
}

#[tokio::test]
async fn noop_embeddings_return_one_placeholder_per_input() {
    let provider: &dyn EmbeddingProvider = &sigmie::semantic::NoopEmbeddings;
    let input = EmbedInput::new("hello", Some(1));
    assert_eq!(provider.embed(&input, EmbeddingMode::Document).await.unwrap(), [-1.0]);
    assert_eq!(
        provider
            .embed_batch(&[input.clone(), input], EmbeddingMode::Query)
            .await
            .unwrap(),
        [vec![-1.0], vec![-1.0]]
    );
    assert!(
        provider
            .embed_batch(&[], EmbeddingMode::Query)
            .await
            .unwrap()
            .is_empty()
    );
    let fields = [SemanticField::new("title", [VectorField::accuracy(1, 1).unwrap()])];
    let providers = HashMap::from([("default".into(), provider)]);
    let docs = embed_documents(&[json!({"title":"hello"})], &fields, &providers, None)
        .await
        .unwrap();
    let name = fields[0].named_vectors().next().unwrap().1;
    assert_eq!(docs[0]["_embeddings"]["title"][name], json!([-1.]));
    let plan = Rerank {
        query: Some("hello".into()),
        fields: vec!["title".into()],
        top_k: Some(1),
    };
    let ranked = plan
        .run(&[hit("first", json!({"title":"hello"}))], &NoopReranker)
        .await
        .unwrap();
    assert_eq!(ranked[0]["_id"], "first");
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn hybrid_search_preserves_scores_across_pages_and_excludes_documents_without_vectors()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use sigmie::engine::{BulkOperation, Client, Refresh};
    use sigmie::search::{Field, Properties, Search, analysis::Analysis};
    for (engine, variable) in [
        (SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(variable)?, engine)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let index = format!("sigmie-hybrid-contract-{nonce}");
        let props = Properties::new([
            Field::new("title", "text"),
            Field::new("sort_key", "keyword"),
            Field::new("group", "keyword"),
            Field::new("position", "integer"),
            Field::new("priority", "float"),
            Field::new("photo", "keyword"),
        ]);
        let vector = VectorField::accuracy(1, 2)?;
        let key = vector.name(&FieldKind::Text);
        let mut photo = SemanticField::new("photo", [vector.clone()]);
        photo.kind = FieldKind::Image;
        let photo_key = vector.name(&photo.kind);
        let fields = [SemanticField::new("title", [vector]), photo];
        let mut definition = Analysis::default().index_body(&props, 1, 0);
        definition["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, engine)?;
        if engine == SemanticEngine::OpenSearch {
            definition["settings"]["index.knn"] = json!(true);
        }
        client.put_index(&index, &definition).await?;
        let cleanup_client = client.clone();
        let cleanup_index = index.clone();
        let checks = tokio::spawn(async move {
            let rows = [("north", [1., 0.]), ("east", [-0.1, 0.995]), ("central", [0.8, 0.6])];
            let mut writes: Vec<_> = rows
                .into_iter()
                .map(|(id, coords)| {
                    BulkOperation::upsert(
                        id,
                        json!({
                            "title":id,"group":"compass","sort_key":id,"_embeddings":{"title":{&key:coords}}
                        }),
                    )
                })
                .collect();
            for (id, position, priority, coords) in [
                ("first", 1, 1, [1., 0.]),
                ("below", 2, 1, [-1., 0.]),
                ("last", 3, 5, [1., 0.]),
            ] {
                writes.push(BulkOperation::upsert(
                    id,
                    json!({"title":"guide","group":"books","position":position,"priority":priority,
                    "_embeddings":{"title":{&key:coords}}}),
                ));
            }
            writes.push(BulkOperation::upsert("empty", json!({"sort_key":"empty"})));
            writes.push(BulkOperation::upsert(
                "photo",
                json!({"photo":"image","_embeddings":{"photo":{&photo_key:[1.,0.]}}}),
            ));
            let bulk = client.bulk(&index, &writes, Refresh::Immediate, false).await?;
            if bulk.failures().next().is_some() {
                return Err(format!("invalid hybrid fixture {bulk:?}").into());
            }
            let semantic = SemanticSearch {
                engine,
                ..Default::default()
            };
            let execute = async |search: &Search<'_>, inputs: &[SemanticQuery], config: &SemanticSearch| {
                config
                    .prepare_search(search, &fields, inputs, &HashMap::new(), &mut HashMap::new())
                    .await?
                    .execute(&client, &index)
                    .await
                    .map_err(SemanticError::from)
            };
            let query = |path: &str, coords: [f64; 2]| SemanticQuery {
                fields: Some(vec![path.into()]),
                ..SemanticQuery::new(SemanticInput::Vector(coords.to_vec()))
            };
            let vectors = [query("title", [1., 0.]), query("title", [0., 1.])];
            let mut page = Search::new(&props);
            page.no_keyword_search = true;
            page.filters = "group:compass".into();
            let all = execute(&page, &vectors, &semantic).await?;
            let ordered = all["hits"].as_array().unwrap();
            assert_eq!(
                ordered.iter().map(|h| h["_id"].as_str().unwrap()).collect::<Vec<_>>(),
                ["central", "north", "east"]
            );
            page.size = 1;
            for (offset, hit) in ordered.iter().enumerate() {
                page.offset(offset);
                let one = execute(&page, &vectors, &semantic).await?;
                assert_eq!(one["hits"][0]["_id"], hit["_id"]);
                assert_eq!(one["hits"][0]["_score"], hit["_score"]);
            }
            page.offset(3);
            assert_eq!(execute(&page, &vectors, &semantic).await?["hits"], json!([]));
            page.offset(0);
            page.size = 0;
            let none = execute(&page, &vectors, &semantic).await?;
            assert_eq!(none["hits"], json!([]));
            assert_eq!(none["total"], 3);
            let image = execute(&Search::new(&props), &[query("photo", [1., 0.])], &semantic).await?;
            assert_eq!(image["total"], 1);
            assert_eq!(image["hits"][0]["_id"], "photo");
            let mut keyword = Search::new(&props);
            keyword.query("north");
            let fallback = execute(
                &keyword,
                &[SemanticQuery::new(SemanticInput::Text("north".into()))],
                &semantic,
            )
            .await?;
            assert_eq!(fallback["total"], 1);
            assert_eq!(fallback["hits"][0]["_id"], "north");
            let mut scoped = Search::new(&props);
            scoped.scoped_query("north", 1., Some(vec!["sort_key".into()]));
            scoped.sort = "sort_key:asc".into();
            let ignored = SemanticQuery {
                fields: Some(vec!["sort_key".into()]),
                ..SemanticQuery::new(SemanticInput::Text("north".into()))
            };
            let sorted = execute(&scoped, &[ignored], &semantic).await?;
            assert_eq!(sorted["total"], 1);
            assert_eq!(sorted["hits"][0]["_id"], "north");
            let mut pool = VectorPool::new(false);
            let requested = EmbedInput::new("cached north", Some(2));
            pool.seed(requested.clone(), vec![1., 0.]);
            let mut pools = HashMap::from([("default".into(), pool)]);
            let mut nearest = Search::new(&props);
            nearest.no_keyword_search = true;
            nearest.filters = "group:compass".into();
            nearest.size = 1;
            nearest.scoped_query("ignored text", 1., Some(vec!["title".into()]));
            let cached = SemanticQuery {
                fields: Some(vec!["title".into()]),
                dimensions: Some(2),
                ..SemanticQuery::new(SemanticInput::Text("cached north".into()))
            };
            let direct = SemanticQuery {
                input: SemanticInput::Vector(vec![1., 0.]),
                ..cached.clone()
            };
            for input in [cached, direct] {
                let plan = semantic
                    .prepare_search(&nearest, &fields, &[input], &HashMap::new(), &mut pools)
                    .await?;
                let hit = plan.execute(&client, &index).await?;
                assert_eq!(hit["hits"][0]["_id"], "north");
            }
            assert_eq!(pools["default"].get(&requested), Some([1., 0.].as_slice()));
            let mut hybrid = Search::new(&props);
            hybrid.query("guide").query(" ");
            hybrid.filters = "group:books OR _id:empty".into();
            let boosted = SemanticSearch {
                engine,
                document_boost: Some(DocumentBoost {
                    field: "priority".into(),
                }),
                ..Default::default()
            };
            let hits = execute(&hybrid, &vectors[..1], &boosted).await?;
            assert_eq!(hits["total"], 3);
            assert_eq!(hits["hits"][0]["_id"], "last");
            assert_eq!(hits["hits"][1]["_id"], "first");
            let scores = hits["hits"].as_array().unwrap();
            assert!(
                (scores[0]["_score"].as_f64().unwrap() - 5. * scores[1]["_score"].as_f64().unwrap()).abs() < 0.00001
            );
            hybrid.sort = "position:asc".into();
            hybrid.unique_by("group", 2);
            hybrid.min_score = (scores[1]["_score"].as_f64().unwrap() + scores[2]["_score"].as_f64().unwrap()) / 2.;
            let collapsed = execute(&hybrid, &vectors[..1], &semantic).await?;
            assert_eq!(collapsed["hits"][0]["_id"], "first");
            let inner = collapsed["hits"][0]["inner_hits"]["top"]["hits"]["hits"]
                .as_array()
                .unwrap();
            assert_eq!(
                inner.iter().map(|hit| hit["_id"].as_str().unwrap()).collect::<Vec<_>>(),
                ["last"]
            );
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await;
        cleanup_client.delete_index(&cleanup_index).await?;
        checks?.map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn mapped_collections_rank_deep_fields_and_recompute_only_changed_embeddings()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        SigmieIndex,
        engine::{Client, Document, Refresh},
        search::{Field, MultiSearch, Properties},
    };
    for (engine, variable) in [
        (SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(variable)?, engine)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let path = "cast.details.meta.extra.deep.note";
        let nearest = VectorField::accuracy(1, 2)?;
        let exact = VectorField::accuracy(7, 2)?;
        let name_key = nearest.name(&FieldKind::Text);
        let mut branch = Field::new("note", "text");
        for name in ["deep", "extra", "meta", "details", "cast"] {
            branch = Field::container(name, "nested", Properties::new([branch]));
        }
        let props = Properties::new([
            branch,
            Field::new("title", "text"),
            Field::new("active", "bool"),
            Field::new("status", "keyword"),
            Field::raw("ages", json!({"type":"integer_range"})),
            Field::container("profile", "object", Properties::new([Field::new("bio", "text")])),
        ]);
        let provider = std::sync::Arc::new(embeddings(
            8,
            &[
                ("King", &[0., 1.]),
                ("Queen", &[1., 0.]),
                ("Princess", &[1., 0.]),
                ("Lady", &[1., 0.]),
                ("woman", &[1., 0.]),
                ("writer", &[1., 0.]),
                ("singer", &[0., 1.]),
            ],
        ));
        let mut index = SigmieIndex::new(client.clone(), format!("sigmie-deep-vectors-{nonce}"), props)?
            .with_semantic_fields([
                SemanticField::new(path, [nearest.clone(), exact.clone()]),
                SemanticField::new("title", [nearest.clone()]),
                SemanticField::new("profile.bio", [nearest]),
            ])
            .with_embedding_provider("default", provider.clone());
        index.replicas = 0;
        index.create().await?;
        let handle = index.clone();
        let checks = tokio::spawn(async move {
            let client = handle.client();
            let collection = handle.collect().with_refresh(Refresh::Immediate);
            let mut docs = Vec::new();
            for (id, active, bio) in [
                ("Queen", true, "writer"),
                ("King", true, "singer"),
                ("Lady", false, "writer"),
                ("Princess", false, "singer"),
            ] {
                docs.push(
                    Document::new(json!({"active":active,"title":id,"profile":{"bio":bio},
                    "cast":[{"details":[{"meta":[{"extra":[{"deep":[{"note":[id]}]}]}]}]}]}))
                    .with_id(id),
                );
            }
            docs.push(Document::new(json!({"status":"no-parent"})).with_id("missing"));
            collection.merge(&docs).await?;
            let saved = collection.get("Queen").await?.unwrap().source;
            let fields = handle.properties();
            assert!(fields.resolve(path).is_some());
            for vector in [name_key.clone(), exact.name(&FieldKind::Text)] {
                let input = SemanticQuery {
                    fields: Some(vec![path.into()]),
                    vector_field: Some(vector.clone()),
                    ..SemanticQuery::new(SemanticInput::Text("woman".into()))
                };
                let prepared = handle
                    .prepare_semantic_search(&[input], |search, _| {
                        search.no_keyword_search = true;
                        search.filters = "active:true".into();
                    })
                    .await?;
                let is_exact = vector != name_key;
                if engine == SemanticEngine::Elasticsearch {
                    assert_eq!(prepared.body().get("knn").is_none(), is_exact);
                }
                if is_exact {
                    assert!(prepared.body()["query"].to_string().contains("cosineSimilarity"));
                }
                let mut multi = MultiSearch::new();
                multi.semantic(handle.name(), "characters", prepared);
                let batch = multi.execute(client).await?;
                let result = batch.entries()[0].value();
                assert_eq!(result["total"], 2);
                assert_eq!(
                    result["hits"][0]["_source"]["cast"][0]["details"][0]["meta"][0]["extra"][0]["deep"][0]["note"][0],
                    "Queen"
                );
                assert_eq!(result["hits"][1]["_id"], "King");
                assert!(
                    result["hits"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|h| h["_source"]["active"] == true)
                );
            }
            let bio = SemanticQuery {
                fields: Some(vec!["profile.bio".into()]),
                ..SemanticQuery::new(SemanticInput::Text("writer".into()))
            };
            let prepared = handle
                .prepare_semantic_search(&[bio], |search, _| {
                    search.no_keyword_search = true;
                    search.filters = "active:true".into();
                })
                .await?;
            assert_eq!(
                prepared.execute(client, handle.name()).await?["hits"][0]["_id"],
                "Queen"
            );
            let missing = handle.filter("status:no-parent").await?;
            assert_eq!(missing.hits()?[0].document.id.as_deref(), Some("missing"));
            let mut source = handle.filter("_id:Queen").await?.hits()?.remove(0).document.source;
            source["_embeddings"] = json!({"title":{&name_key:[]}});
            assert!(
                handle
                    .properties()
                    .resolve("ages")
                    .unwrap()
                    .0
                    .validate(&json!("invalid"))
                    .is_err()
            );
            let apis = HashMap::from([("default".into(), provider.as_ref() as &dyn EmbeddingProvider)]);
            let regenerate = [
                SemanticField::new("title", [VectorField::accuracy(1, 2)?]),
                SemanticField::new(path, [VectorField::accuracy(1, 2)?]),
            ];
            let replaced = embed_documents(&[source], &regenerate, &apis, None).await?;
            assert_eq!(replaced[0]["_embeddings"]["title"][&name_key], json!([1., 0.]));
            assert_eq!(
                replaced[0]["_embeddings"]["cast"]["details"]["meta"]["extra"]["deep"]["note"][&name_key],
                json!([1., 0.])
            );
            let count = provider.calls.lock().unwrap().len();
            collection
                .merge(&[Document::new(json!({"status":"published"})).with_id("Queen")])
                .await?;
            let patch = collection.get("Queen").await?.unwrap().source;
            assert_eq!(patch["status"], "published");
            assert_eq!(patch["_embeddings"], saved["_embeddings"]);
            collection
                .merge(&[Document::new(json!({"title":null,"cast":[]})).with_id("Queen")])
                .await?;
            let removed = collection.get("Queen").await?.unwrap().source;
            assert!(removed["_embeddings"]["title"].is_null());
            assert!(removed["_embeddings"]["cast"]["details"]["meta"]["extra"]["deep"]["note"].is_null());
            assert_eq!(removed["_embeddings"]["profile"], saved["_embeddings"]["profile"]);
            assert_eq!(provider.calls.lock().unwrap().len(), count);
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await;
        index.delete().await?;
        checks?.map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn boosted_embeddings_keep_their_magnitude_and_rank_by_mapped_similarity()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        SigmieIndex,
        engine::{Client, Document, Refresh},
        search::{Field, Properties},
    };
    for (engine, variable) in [
        (SemanticEngine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (SemanticEngine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(variable)?, engine)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let mut fields = Vec::new();
        for (path, accuracy, normalize, similarity) in [
            ("scaled", 1, true, None),
            ("exact", 7, true, None),
            ("raw", 1, false, Some(Similarity::Euclidean)),
            ("distance", 7, false, Some(Similarity::Euclidean)),
        ] {
            let mut field = VectorField::accuracy(accuracy, 2)?;
            field.boosted_by = Some("weight".into());
            field.normalize = normalize;
            field.similarity = similarity;
            fields.push(SemanticField::new(path, [field]));
        }
        let mut props = Properties::new(fields.iter().map(|f| Field::new(&f.path, "text")));
        props.insert(Field::new("weight", "float"));
        let mut index = SigmieIndex::new(client, format!("sigmie-boost-contract-{nonce}"), props)?
            .with_semantic_fields(fields.clone())
            .with_embedding_provider("default", std::sync::Arc::new(embeddings(8, &[("guide", &[3., 4.])])));
        index.replicas = 0;
        index.create().await?;
        let handle = index.clone();
        let checks = tokio::spawn(async move {
            let col = handle.collect().with_refresh(Refresh::Immediate);
            let docs = [("regular", 1), ("boosted", 2)].map(|(id, weight)| {
                Document::new(json!({
                    "weight":weight,"scaled":"guide","exact":"guide","raw":"guide","distance":"guide"
                }))
                .with_id(id)
            });
            col.merge(&docs).await?;
            let first = col.get("regular").await?.unwrap();
            let second = col.get("boosted").await?.unwrap();
            for field in &fields {
                let (vector, name) = field.named_vectors().next().unwrap();
                let coordinates = |doc: &Document| {
                    let stored = &doc.source["_embeddings"][&field.path][&name];
                    let raw = if vector.strategy() == Strategy::ScriptScore {
                        &stored[0]["vector"]
                    } else {
                        stored
                    };
                    raw.as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_f64().unwrap())
                        .collect::<Vec<_>>()
                };
                let original = coordinates(&first);
                let double = coordinates(&second);
                assert_eq!(original.len(), 2);
                for (a, b) in original.iter().zip(&double) {
                    assert!((b / a - 2.).abs() < 1e-5);
                }
                let magnitude = double.iter().map(|n| n * n).sum::<f64>().sqrt();
                assert!((magnitude - if vector.normalize { 2. } else { 10. }).abs() < 1e-5);
                let rank = async |coords: Vec<f64>| {
                    let query = SemanticQuery {
                        fields: Some(vec![field.path.clone()]),
                        ..SemanticQuery::new(SemanticInput::Vector(coords))
                    };
                    let prepared = handle
                        .prepare_semantic_search(&[query], |search, _| {
                            search.no_keyword_search = true;
                        })
                        .await?;
                    prepared.execute(handle.client(), handle.name()).await
                };
                let response = rank(original.clone()).await?;
                let expected = if vector.normalize {
                    ["boosted", "regular"]
                } else {
                    ["regular", "boosted"]
                };
                assert_eq!(response["hits"][0]["_id"], expected[0], "{engine:?} {}", field.path);
                assert_eq!(response["hits"][1]["_id"], expected[1]);
                if field.path == "exact" {
                    let negative = rank(original.iter().map(|v| -v).collect()).await?;
                    assert_eq!(negative["hits"][0]["_id"], "regular");
                    assert!(negative["hits"][1]["_score"].as_f64().unwrap() > 0.);
                }
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await;
        index.delete().await?;
        checks?.map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "quantized vector indexes require Elasticsearch"]
async fn quantized_fields_search_stored_vectors_by_index_type() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        SigmieIndex,
        engine::{Client, Document, Refresh},
        search::{Field, Properties},
    };
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_ELASTICSEARCH")?,
        SemanticEngine::Elasticsearch,
    )?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let mut vectors = vec![];
    for kind in ["int8_hnsw", "bbq_hnsw"] {
        let mut vector = VectorField::accuracy(1, 128)?;
        vector.index_type(kind)?;
        vectors.push(vector);
    }
    let field = SemanticField::new("title", vectors);
    let mut index = SigmieIndex::new(
        client,
        format!("sigmie-quantized-{nonce}"),
        Properties::new([Field::new("title", "text")]),
    )?
    .with_semantic_fields([field.clone()]);
    index.replicas = 0;
    let managed = index.create().await?;
    let mapping = managed.metadata().raw["mappings"].clone();
    let handle = index.clone();
    let checks=tokio::spawn(async move {
        let alpha:Vec<f64>=(0..128).map(|i|if i%2==0{1.}else{-1.}).collect();
        let beta:Vec<f64>=(0..128).map(|i|if i%3==0{1.}else{-1.}).collect();
        let gamma:Vec<f64>=alpha.iter().map(|n|-n).collect();
        let docs=[("alpha",&alpha),("beta",&beta),("gamma",&gamma)].map(|(title,vector)|{
            let mut stored=json!({});
            for (_,key) in field.named_vectors() {stored[&key]=json!(vector);}
            Document::new(json!({"title":title,"_embeddings":{"title":stored}})).with_id(title)
        });
        handle.merge(&docs,Refresh::Immediate).await?;
        for ((_,key), expected_type) in field.named_vectors().zip(["int8_hnsw","bbq_hnsw"]) {
            assert_eq!(mapping["properties"]["_embeddings"]["properties"]["title"]["properties"][&key]["index_options"]["type"],expected_type);
            let query=SemanticQuery {vector_field:Some(key),..SemanticQuery::new(SemanticInput::Vector(alpha.clone()))};
            let prepared=handle.prepare_semantic_search(&[query],|search,_|{search.no_keyword_search=true;}).await?;
            let result=prepared.execute(handle.client(),handle.name()).await?;
            assert_eq!(result["hits"][0]["_id"],"alpha");
            assert!(result["hits"].as_array().unwrap()[1..].iter().any(|d| d["_id"]=="beta"));
        }
        Ok::<_,Box<dyn std::error::Error+Send+Sync>>(())
    }).await;
    index.delete().await?;
    checks?.map_err(|error| error.to_string())?;
    Ok(())
}

#[tokio::test]
async fn semantic_plans_keep_filters_and_neighbor_windows_when_rebound_or_paged() {
    use sigmie::search::{Field, Properties, Search};
    let empty = Properties::default();
    let props = Properties::new([
        Field::new("author's note", "text"),
        Field::new("title", "text"),
        Field::new("brand", "keyword"),
        Field::new("rating", "integer"),
    ]);
    let fields = [
        SemanticField::new("title", [VectorField::accuracy(1, 2).unwrap()]),
        SemanticField::new("author's note", [VectorField::accuracy(7, 2).unwrap()]),
    ];
    let mut search = Search::new(&empty);
    search.query("guide");
    search.filters = "brand:'books'".into();
    search.facets = "brand".into();
    search.sort = "rating:desc".into();
    search.properties = &props;
    let input = [SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))];
    let config = SemanticSearch {
        multiplier: 2.,
        ..Default::default()
    };
    let compile = async |search: &Search<'_>, config: &SemanticSearch| {
        config
            .make_request(search, &fields, &input, &HashMap::new(), &mut HashMap::new(), false)
            .await
            .unwrap()
    };
    search.size = 10;
    let first = compile(&search, &config).await;
    assert!(first["knn"][0]["filter"].to_string().contains("books"));
    assert!(first["query"].to_string().contains("books"));
    assert_eq!(first["sort"], json!([{"rating":"desc"}]));
    assert_eq!(first["aggs"]["brand"]["aggs"]["brand"]["terms"]["field"], "brand");
    assert_eq!(first["knn"][0]["boost"], 2.);
    let script = &first["query"]["bool"]["must"][1]["bool"]["should"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|clause| clause.get("nested"))
        .unwrap();
    assert_eq!(script["boost"], 2.);
    let source = script["query"]["function_score"]["script_score"]["script"]["source"]
        .as_str()
        .unwrap();
    assert!(source.contains(r"_embeddings.author\'s note."));
    search.offset(10);
    let next = compile(&search, &config).await;
    assert_eq!(next["from"], 10);
    assert_eq!(next["size"], 10);
    assert!(next["knn"][0]["k"].as_u64().unwrap() >= 20);
    assert_eq!(next["knn"], first["knn"]);
    let disabled = compile(
        &search,
        &SemanticSearch {
            enabled: false,
            ..config
        },
    )
    .await;
    assert!(disabled.get("knn").is_none());
    assert!(!disabled["query"].to_string().contains("cosineSimilarity"));
    let fallback = SemanticSearch::default()
        .make_request(
            &search,
            &fields,
            &[SemanticQuery::new(SemanticInput::Text("book".into()))],
            &HashMap::new(),
            &mut HashMap::new(),
            false,
        )
        .await
        .unwrap();
    assert!(fallback.get("knn").is_none());
}

#[tokio::test]
async fn named_pool_seeds_keep_their_model_and_registry_replacements_start_fresh() {
    use sigmie::{
        Provider, Sigmie,
        search::{Field, Properties},
    };
    use std::sync::Arc;
    let first = Arc::new(embeddings(2, &[("book", &[1., 0.])]));
    let second = Arc::new(embeddings(2, &[("book", &[0., 1.])]));
    let input = EmbedInput::new("book", Some(2));
    let mut pool = VectorPool::new(false);
    pool.seed(input.clone(), vec![5., 0.]);
    let other = VectorPool::new(false);
    assert_eq!(pool.get(&input), Some(&[5., 0.][..]));
    assert_eq!(other.get(&input), None);
    let mut vector = VectorField::accuracy(3, 2).unwrap();
    vector.api = Some("model".into());
    vector.normalize = false;
    let fields = [SemanticField::new("title", [vector])];
    let inputs = [SemanticQuery::new(SemanticInput::Text("book".into()))];
    let providers: HashMap<String, &dyn EmbeddingProvider> =
        HashMap::from([("model".into(), first.as_ref() as &dyn EmbeddingProvider)]);
    let direct = SemanticSearch::default()
        .prepare(
            &fields,
            &inputs,
            &providers,
            &mut HashMap::from([("model".into(), pool), ("other".into(), other)]),
        )
        .await
        .unwrap();
    assert_eq!(direct.knn[0]["query_vector"], json!([5., 0.]));
    assert!(first.calls.lock().unwrap().is_empty());

    let client = sigmie::engine::Client::new("http://127.0.0.1:1", sigmie::engine::Engine::Elasticsearch).unwrap();
    let mut sigmie = Sigmie::new(client);
    let props = Properties::new([Field::new("title", "text")]);
    for (provider, expected) in [(first, json!([1., 0.])), (second, json!([0., 1.]))] {
        sigmie.register_api("model", Provider::Embeddings(provider.clone()));
        let index = sigmie
            .index("books", props.clone())
            .unwrap()
            .with_semantic_fields(fields.clone());
        let search = index.prepare_semantic_search(&inputs, |_, _| {}).await.unwrap();
        assert_eq!(search.body()["knn"][0]["query_vector"], expected);
        assert_eq!(provider.calls.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn semantic_search_unwraps_double_function_score_and_clamps_opensearch_cosine() {
    use sigmie::search::{Field, Properties, Search};
    use sigmie::semantic::{Recommendation, SemanticEngine};

    // #22: Boost field + unique_by(_, top > 0) + min_score > 0 produces double function_score.
    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("group", "keyword"),
        Field::new("rank", "boost"),
    ]);
    let mut search = Search::new(&props);
    search.query("return policy").unique_by("group", 2);
    search.min_score = 0.5;
    let fields = [SemanticField::new("title", [VectorField::accuracy(3, 2).unwrap()])];
    let inputs = [SemanticQuery::new(SemanticInput::Vector(vec![1., 0.]))];
    let prepared = SemanticSearch::default()
        .prepare_search(&search, &fields, &inputs, &HashMap::new(), &mut HashMap::new())
        .await
        .unwrap();
    let body = prepared.body();
    assert_eq!(body["query"]["function_score"]["min_score"], 0.5, "{body}");
    assert_eq!(
        body["query"]["function_score"]["query"]["function_score"]["script_score"]["script"]["params"]["field"], "rank",
        "{body}"
    );

    // #23: OpenSearch exact script_score cosine clamps negative floating-point drift with Math.max(0.0, ...).
    let exact_fields = [SemanticField::new("title", [VectorField::accuracy(7, 2).unwrap()])];
    let os = SemanticSearch {
        engine: SemanticEngine::OpenSearch,
        ..Default::default()
    };
    let clauses = os.clauses(&exact_fields, &inputs, &HashMap::new()).unwrap();
    let script = clauses.query[0]["nested"]["query"]["function_score"]["script_score"]["script"]["source"]
        .as_str()
        .unwrap();
    assert_eq!(
        script,
        "Math.max(0.0, cosineSimilarity(params.query_vector, doc[params.field]) + 1.0)"
    );

    // #33: Recommendation::rank with mmr_lambda falls back to RRF pool when seeds have no stored vectors.
    let rec = Recommendation {
        fields: vec![("title".into(), 1.0)],
        top_k: 2,
        mmr_lambda: Some(0.5),
        ..Default::default()
    };
    let seed_results = vec![vec![
        json!({"_id": "a", "_index": "idx", "_source": {"title": "A"}}),
        json!({"_id": "b", "_index": "idx", "_source": {"title": "B"}}),
        json!({"_id": "c", "_index": "idx", "_source": {"title": "C"}}),
    ]];
    let seeds_without_vectors = vec![json!({"_id": "seed", "_index": "idx", "_source": {"title": "Seed"}})];
    let ranked = rec.rank(&seed_results, &seeds_without_vectors).unwrap();
    let ids: Vec<_> = ranked.iter().map(|h| h["_id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["a", "b"]);
}
