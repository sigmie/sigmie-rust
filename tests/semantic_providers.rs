#[path = "support/loopback.rs"]
#[allow(dead_code)]
mod loopback;

use std::sync::{Arc, Mutex};

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use serde_json::{Value, json};
use sigmie::semantic::*;

use loopback::{serve, serve_requests};

type Recorded = Arc<Mutex<Vec<(String, Value)>>>;

#[derive(Clone)]
struct MockTransport {
    requests: Recorded,
    respond: fn(&str, &Value) -> Value,
}

impl MockTransport {
    fn new(respond: fn(&str, &Value) -> Value) -> Self {
        Self {
            requests: Arc::default(),
            respond,
        }
    }

    fn requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }
}

impl JsonTransport for MockTransport {
    fn post<'a>(&'a self, path: &'a str, body: Value) -> ProviderFuture<'a, Value> {
        Box::pin(async move {
            let response = (self.respond)(path, &body);
            self.requests.lock().unwrap().push((path.into(), body));
            Ok(response)
        })
    }
}

fn indexed_reversed(_: &str, body: &Value) -> Value {
    let count = body["input"]
        .as_array()
        .or_else(|| body["data"].as_array())
        .map_or(1, Vec::len);
    json!({"data": (0..count).rev().map(|index| json!({"index": index, "embedding": [index + 1]})).collect::<Vec<_>>()})
}

const GIF: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

#[tokio::test]
async fn public_semantic_search_caches_text_and_image_separately() {
    use sigmie::search::{Field, Properties, Search};
    use std::collections::HashMap;

    let wire = MockTransport::new(|_, body| {
        let vector = if body["modality"] == "image" { [0, 1] } else { [1, 0] };
        json!({"data":[{"embedding":vector}]})
    });
    let provider = HttpEmbeddings::with_transport(EmbeddingService::InfinityClip, "clip", wire.clone());
    let providers = HashMap::from([("default".into(), &provider as &dyn EmbeddingProvider)]);
    let properties = Properties::new([Field::new("cover", "image")]);
    let search = Search::new(&properties);
    let mut field = SemanticField::new("cover", [VectorField::accuracy(1, 2).unwrap()]);
    field.kind = FieldKind::Image;
    let url = "https://example.com/cover.gif";
    let inputs = [
        SemanticQuery::new(SemanticInput::Text(url.into())),
        SemanticQuery::new(SemanticInput::image(url).unwrap()),
    ];
    let mut pools = HashMap::new();
    let semantic = SemanticSearch::default();
    for _ in 0..2 {
        let request = semantic
            .make_request(&search, &[field.clone()], &inputs, &providers, &mut pools, false)
            .await
            .unwrap();
        assert_eq!(request["knn"][0]["query_vector"], json!([1.0, 0.0]));
        assert_eq!(request["knn"][1]["query_vector"], json!([0.0, 1.0]));
    }
    let requests = wire.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].1["modality"], "image");
    assert_eq!(requests[1].1["modality"], "text");
}

#[tokio::test]
async fn collection_writes_route_identical_text_and_image_and_reject_local_references() {
    use sigmie::engine::{Client, Document, Engine, Error};
    use sigmie::search::{Field, Properties};
    use std::time::{SystemTime, UNIX_EPOCH};

    let (endpoint, engine) = serve_requests(3, |request| {
        let header: Value = serde_json::from_str(request.body.lines().next().unwrap()).unwrap();
        let action = header.as_object().unwrap().keys().next().unwrap();
        let response = json!({"items":[{(action):{"status":201,"_id":"product","_index":"products"}}]});
        (200, "", response.to_string().into_bytes())
    });
    let wire = MockTransport::new(|_, body| {
        let vector = if body["modality"] == "image" { [0, 1] } else { [1, 0] };
        json!({"data":[{"embedding":vector}]})
    });
    let provider = Arc::new(HttpEmbeddings::with_transport(
        EmbeddingService::InfinityClip,
        "clip",
        wire.clone(),
    ));
    let vector = VectorField::accuracy(1, 2).unwrap();
    let text_name = vector.name(&FieldKind::Text);
    let image_name = vector.name(&FieldKind::Image);
    let title = SemanticField::new("title", [vector.clone()]);
    let mut cover = SemanticField::new("cover", [vector]);
    cover.kind = FieldKind::Image;
    let collection = Client::new(&endpoint, Engine::Elasticsearch)
        .unwrap()
        .collection("products")
        .with_properties(Properties::new([
            Field::new("title", "text"),
            Field::new("cover", "image"),
        ]))
        .with_semantic_fields([title, cover.clone()])
        .with_embedding_provider("default", provider.clone());

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("sigmie-image-write-{}-{stamp}.gif", std::process::id()));
    std::fs::write(&path, fetch_image(GIF).await.unwrap()).unwrap();
    let path_string = path.to_str().unwrap();
    let url = format!("file://{path_string}");
    let trusted = ImageInput::from_trusted_path(&path).await.unwrap();
    let rejected = [
        collection
            .add(Document::new(json!({"cover":path_string})))
            .await
            .unwrap_err(),
        collection
            .replace(Document::new(json!({"cover":[&url]})).with_id("product"))
            .await
            .unwrap_err(),
        collection
            .merge(&[Document::new(json!({"cover":format!("file://localhost{path_string}")})).with_id("product")])
            .await
            .unwrap_err(),
    ];
    let providers = std::collections::HashMap::from([("default".into(), provider.as_ref() as &dyn EmbeddingProvider)]);
    let direct = embed_documents(&[json!({"cover":path_string})], &[cover], &providers, None).await;
    std::fs::remove_file(path).unwrap();
    assert!(rejected.iter().all(|error| matches!(error, Error::Validation(_))));
    assert!(matches!(direct, Err(SemanticError::Image(_))));
    assert!(wire.requests().is_empty());

    let uri = trusted.uri();
    let document = Document::new(json!({"title":uri,"cover":uri})).with_id("product");
    let stored = collection.add(document.clone()).await.unwrap();
    assert_eq!(stored.source["_embeddings"]["title"][&text_name], json!([1.0, 0.0]));
    assert_eq!(stored.source["_embeddings"]["cover"][&image_name], json!([0.0, 1.0]));
    collection.replace(document.clone()).await.unwrap();
    collection.merge(&[document]).await.unwrap();
    assert_eq!(engine.join().unwrap().len(), 3);
    let requests = wire.requests();
    assert_eq!(requests.len(), 6);
    for pair in requests.chunks_exact(2) {
        assert_eq!(pair[0].1["input"], json!([uri]));
        assert_eq!(pair[1].1["input"], json!([uri]));
        assert_eq!(pair[0].1["modality"], "text");
        assert_eq!(pair[1].1["modality"], "image");
    }
}

#[tokio::test]
async fn provider_vectors_follow_input_indexes_across_dimensions() {
    for service in [
        EmbeddingService::OpenAi,
        EmbeddingService::Voyage,
        EmbeddingService::VoyageLegacy,
        EmbeddingService::Infinity,
        EmbeddingService::InfinityClip,
    ] {
        let wire = MockTransport::new(indexed_reversed);
        let adapter = HttpEmbeddings::with_transport(service, "generic", wire.clone());
        let inputs = [
            EmbedInput::new("one", Some(1)),
            EmbedInput::new("two", Some(2)),
            EmbedInput::new("three", Some(1)),
        ];
        let result = adapter.embed_batch(&inputs, EmbeddingMode::Document).await.unwrap();
        assert_eq!(result[0], vec![1.0]);
        assert_eq!(result[2], vec![2.0]);
        let requests = wire.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1["input"], json!(["one", "three"]));
        assert_eq!(requests[1].1["input"], json!(["two"]));
        let expected = if matches!(service, EmbeddingService::Voyage | EmbeddingService::VoyageLegacy) {
            vec![1.0, 0.0]
        } else {
            vec![1.0]
        };
        assert_eq!(result[1], expected);
    }
}

#[tokio::test]
// PHP AiApisTest::a_null_dimension_is_not_sent_as_zero
async fn openai_batch_distinguishes_default_and_omitted_dimensions() {
    let wire = MockTransport::new(|_, body| {
        let width = body["dimensions"].as_u64().unwrap_or(1536) as usize;
        let rows = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .rev()
            .map(|(index, text)| {
                let marker = match (text.as_str().unwrap(), body.get("dimensions")) {
                    ("shared", Some(_)) => 1.,
                    ("shared", None) => 2.,
                    ("custom", _) => 3.,
                    ("explicit-default", _) => 4.,
                    ("omitted", _) => 5.,
                    _ => unreachable!(),
                };
                json!({"index": index, "embedding": vec![marker; width]})
            })
            .collect::<Vec<_>>();
        json!({"data": rows})
    });
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "text-embedding-3-small", wire.clone());
    let inputs = [
        EmbedInput::new("shared", None),
        EmbedInput::without_dimensions("shared"),
        EmbedInput::new("custom", Some(256)),
        EmbedInput::new("explicit-default", Some(1536)),
        EmbedInput::without_dimensions("omitted"),
    ];
    let mut pool = VectorPool::new(false);
    pool.fetch_many(&adapter, &inputs).await.unwrap();

    let expected = [
        json!({"model":"text-embedding-3-small","input":["shared","explicit-default"],"dimensions":1536}),
        json!({"model":"text-embedding-3-small","input":["shared","omitted"]}),
        json!({"model":"text-embedding-3-small","input":["custom"],"dimensions":256}),
    ];
    assert_eq!(wire.requests(), expected.map(|body| ("/v1/embeddings".into(), body)));
    let decoded: Vec<_> = inputs
        .iter()
        .map(|input| {
            let vector = pool.get(input).unwrap();
            (vector.len(), vector[0])
        })
        .collect();
    assert_eq!(decoded, [(1536, 1.), (1536, 2.), (256, 3.), (1536, 4.), (1536, 5.)]);
}

#[tokio::test]
async fn provider_limits_and_native_default_dimensions() {
    let wire = MockTransport::new(indexed_reversed);
    let params = [
        (EmbeddingService::OpenAi, "text-embedding-3-large", 2048),
        (EmbeddingService::Infinity, "mount/model", 2048),
        (EmbeddingService::Voyage, "unknown", 1000),
        (EmbeddingService::VoyageLegacy, "voyage-3", 1000),
        (EmbeddingService::JinaClip, "ViT", 2048),
    ];
    for (service, model, limit) in params {
        let wire = wire.clone();
        let adapter = HttpEmbeddings::with_transport(service, model, wire.clone());
        assert!(
            adapter
                .embed_batch(&[], EmbeddingMode::Document)
                .await
                .unwrap()
                .is_empty()
        );
        let items: Vec<_> = (0..limit + 1).map(|_| EmbedInput::new("a book", None)).collect();
        let all = adapter.embed_batch(&items, EmbeddingMode::Document).await.unwrap();
        assert_eq!(all.len(), items.len());
        assert_eq!(adapter.max_batch_size(), limit);
        assert_eq!(all[limit - 1], [limit as f64]);
        assert_eq!(all[limit], [1.]);
        let mut requests = wire.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let input = if service == EmbeddingService::JinaClip {
            "data"
        } else {
            "input"
        };
        assert_eq!(requests[0].1[input].as_array().unwrap().len(), limit);
        assert_eq!(requests[1].1[input].as_array().unwrap().len(), 1);
        if service == EmbeddingService::OpenAi {
            assert_eq!(requests[0].1["dimensions"], 3072);
        }
        requests.clear();
    }
}

#[tokio::test]
async fn legacy_voyage_omits_task_conditioning_and_budgets_the_unmodified_text() {
    let service = EmbeddingService::VoyageLegacy;
    assert_eq!(
        HttpEmbeddings::new(service, None, None, None).unwrap().model(),
        "voyage-3"
    );
    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(service, "voyage-3-large", wire.clone());
    for mode in [EmbeddingMode::Query, EmbeddingMode::Document] {
        let vector = adapter.embed(&EmbedInput::new("book", Some(256)), mode).await.unwrap();
        assert_eq!(vector.len(), 256);
        assert_eq!(&vector[..2], &[1., 0.]);
    }

    let texts = vec![EmbedInput::new("a".repeat(7995), Some(256)); 16];
    let vectors = adapter.embed_batch(&texts, EmbeddingMode::Query).await.unwrap();
    assert_eq!(vectors[14][0], 15.);
    assert_eq!(vectors[15][0], 1.);
    let requests = wire.requests();
    assert_eq!(requests[0].1["input"], json!(["book"]));
    assert_eq!(requests[1].1["input"], json!(["book"]));
    assert_eq!(requests[2].1["input"].as_array().unwrap().len(), 15);
    assert_eq!(requests[3].1["input"].as_array().unwrap().len(), 1);
    for (path, body) in requests {
        assert_eq!(path, "/v1/embeddings");
        assert_eq!(body["output_dimension"], 256);
        assert!(body.get("input_type").is_none());
    }
}

#[tokio::test]
async fn legacy_voyage_resizes_fixed_width_models_without_sending_output_dimension() {
    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::VoyageLegacy, "voyage-3", wire.clone());
    let input = EmbedInput::new("book", Some(3));
    assert_eq!(
        adapter.embed(&input, EmbeddingMode::Document).await.unwrap(),
        [1., 0., 0.]
    );
    assert_eq!(
        adapter.embed_batch(&[input], EmbeddingMode::Document).await.unwrap(),
        [vec![1., 0., 0.]]
    );
    assert!(
        wire.requests()
            .iter()
            .all(|(_, body)| body.get("output_dimension").is_none())
    );
}

#[tokio::test]
async fn openai_and_voyage_embedding_token_budgets_split_before_item_limits() {
    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "text-embedding-3-small", wire.clone());
    let inputs = vec![EmbedInput::new("a".repeat(8192), Some(1)); 40];
    let vectors = adapter.embed_batch(&inputs, EmbeddingMode::Document).await.unwrap();
    assert_eq!(vectors[36], [1.0]);
    assert_eq!(
        wire.requests()
            .iter()
            .map(|(_, body)| body["input"].as_array().unwrap().len())
            .collect::<Vec<_>>(),
        [36, 4]
    );

    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3-large", wire.clone());
    let inputs = vec![EmbedInput::new("a".repeat(8000), Some(1)); 18];
    let vectors = adapter.embed_batch(&inputs, EmbeddingMode::Query).await.unwrap();
    assert_eq!(vectors[14], [1.0]);
    let requests = wire.requests();
    assert_eq!(
        requests
            .iter()
            .map(|(_, body)| body["input"].as_array().unwrap().len())
            .collect::<Vec<_>>(),
        [14, 4]
    );
    assert_eq!(requests[0].1["input_type"], "query");
}

#[tokio::test]
async fn embedding_token_budgets_restart_at_php_count_page_boundaries_on_the_wire() {
    use EmbeddingMode::{Document, Query};
    use EmbeddingService::{OpenAi, Voyage, VoyageLegacy};

    let cases = [
        (VoyageLegacy, "voyage-3-large", Document, None, [585, 415, 1].as_slice()),
        (Voyage, "voyage-3-large", Document, Some("document"), &[493, 493, 14, 1]),
        (Voyage, "voyage-3-large", Query, Some("query"), &[458, 458, 84, 1]),
        (OpenAi, "text-embedding-3-small", Document, None, &[1500, 548, 1]),
    ];
    for (service, model, mode, input_type, sizes) in cases {
        let (record, captured) = std::sync::mpsc::channel();
        let (endpoint, server) = serve_requests(sizes.len(), move |request| {
            assert_eq!(request.line, "POST /v1/embeddings HTTP/1.1");
            let body = request.json();
            let response = indexed_reversed("", &body);
            record.send(body).unwrap();
            (200, "", response.to_string().into_bytes())
        });
        let adapter = HttpEmbeddings::new(service, Some(&endpoint), Some(model), None).unwrap();
        let inputs: Vec<_> = (0..sizes.iter().sum::<usize>())
            .map(|index| EmbedInput::new(format!("{index:04}{}", "a".repeat(196)), Some(256)))
            .collect();
        let vectors = adapter.embed_batch(&inputs, mode).await.unwrap();

        let bodies: Vec<_> = captured.try_iter().collect();
        let actual: Vec<_> = bodies
            .iter()
            .map(|body| body["input"].as_array().unwrap().len())
            .collect();
        assert_eq!(actual, sizes, "{service:?} {mode:?}");
        let mut start = 0;
        for (body, &size) in bodies.iter().zip(sizes) {
            let end = start + size;
            let texts: Vec<_> = inputs[start..end].iter().map(|input| input.text().unwrap()).collect();
            let dimension_key = if service == OpenAi {
                "dimensions"
            } else {
                "output_dimension"
            };
            let mut expected = json!({"model":model, "input":texts, dimension_key:256});
            if let Some(input_type) = input_type {
                expected["input_type"] = json!(input_type);
            }
            assert_eq!(*body, expected);
            for (index, vector) in vectors[start..end].iter().enumerate() {
                assert_eq!(vector[0], (index + 1) as f64);
            }
            start = end;
        }
        server.join().unwrap();
    }
}

#[tokio::test]
async fn openai_validates_model_width_and_voyage_sends_only_supported_dimensions() {
    let wire = MockTransport::new(indexed_reversed);
    let api = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "text-embedding-ada-002", wire.clone());
    let input = EmbedInput::new("book", Some(1536));
    api.embed(&input, EmbeddingMode::Document).await.unwrap();
    api.embed_batch(&[input], EmbeddingMode::Document).await.unwrap();
    assert!(wire.requests().iter().all(|(_, body)| body.get("dimensions").is_none()));
    for model in ["text-embedding-3-small", "text-embedding-ada-002"] {
        let openai = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, model, wire.clone());
        for width in [0, 2048] {
            let input = EmbedInput::new("book", Some(width));
            assert!(matches!(
                openai.embed(&input, EmbeddingMode::Document).await,
                Err(SemanticError::Configuration(_))
            ));
            assert!(matches!(
                openai.embed_batch(&[input], EmbeddingMode::Document).await,
                Err(SemanticError::Configuration(_))
            ));
        }
    }
    assert_eq!(wire.requests().len(), 2);
    let voyage = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3-large", wire.clone());
    assert_eq!(
        voyage
            .embed(&EmbedInput::new("q", Some(256)), EmbeddingMode::Query)
            .await
            .unwrap()
            .len(),
        256
    );
    voyage
        .embed(&EmbedInput::new("d", Some(4)), EmbeddingMode::Document)
        .await
        .unwrap();
    let fixed = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-2", wire.clone());
    fixed
        .embed(&EmbedInput::new("d", Some(256)), EmbeddingMode::Document)
        .await
        .unwrap();
    let sent = wire.requests();
    assert_eq!(sent[2].1["output_dimension"], 256);
    assert_eq!(sent[2].1["input_type"], "query");
    assert_eq!(sent[3].1["input_type"], "document");
    assert!(sent[3].1.get("output_dimension").is_none());
    assert!(sent[4].1.get("output_dimension").is_none());
}

#[tokio::test]
async fn cohere_uses_query_mode_and_only_supported_output_sizes() {
    let wire = MockTransport::new(|_, body| {
        let count = body["texts"].as_array().unwrap().len();
        json!({"embeddings": {"float": vec![vec![3,4]; count]}})
    });
    let service = EmbeddingService::Cohere(CohereInput::SearchDocument);
    let source = HttpEmbeddings::with_transport(service, "embed-english-v3.0", wire.clone());
    assert_eq!(
        source
            .embed(&EmbedInput::new("text", Some(4)), EmbeddingMode::Document)
            .await
            .unwrap(),
        [3.0, 4.0, 0.0, 0.0]
    );
    let model = HttpEmbeddings::with_transport(service, "embed-v4.0", wire.clone());
    let mut pool = VectorPool::new(false);
    pool.fetch_many(&model, &[EmbedInput::new("q", Some(512)), EmbedInput::new("q", None)])
        .await
        .unwrap();
    let v5 = HttpEmbeddings::with_transport(service, "embed-v5.0-fast", wire.clone());
    v5.embed(&EmbedInput::new("query", Some(768)), EmbeddingMode::Query)
        .await
        .unwrap();
    let sent = wire.requests();
    assert_eq!(sent[0].0, "/v1/embed");
    assert_eq!(sent[0].1["input_type"], "search_document");
    assert_eq!(sent[1].0, "/v2/embed");
    assert_eq!(sent[1].1["input_type"], "search_query");
    assert_eq!(sent[1].1["output_dimension"], 512);
    assert!(sent[2].1.get("output_dimension").is_none());
    assert_eq!(sent[3].1["output_dimension"], 768);
}

#[tokio::test]
async fn providers_fail_on_incomplete_duplicate_or_invalid_embedding_vectors() {
    let requests = [
        ("short", json!({"data": [{"embedding": [1]}]})),
        (
            "duplicate",
            json!({"data": [{"index": 1, "embedding": [1]}, {"index": 1, "embedding": [2]}]}),
        ),
        ("empty", json!({"data": [{"embedding": []}, {"embedding": [1]}]})),
        (
            "string_component",
            json!({"data": [{"embedding": ["1"]}, {"embedding": [1]}]}),
        ),
        (
            "invalid_base64",
            json!({"data": [{"embedding": "%%%?"}, {"embedding": [1]}]}),
        ),
    ];
    struct Fixed(Value);
    impl JsonTransport for Fixed {
        fn post<'a>(&'a self, _: &'a str, _: Value) -> ProviderFuture<'a, Value> {
            Box::pin(async move { Ok(self.0.clone()) })
        }
    }
    for (name, response) in requests {
        let api = HttpEmbeddings::with_transport(EmbeddingService::Infinity, "model", Fixed(response));
        let batch = [EmbedInput::new("a", Some(1)), EmbedInput::new("b", Some(1))];
        let result = api.embed_batch(&batch, EmbeddingMode::Document).await;
        assert!(
            matches!(result, Err(SemanticError::InvalidResponse(_))),
            "{name}: {result:?}"
        );
    }
    let wire = MockTransport::new(|_, _| json!({"data": [{"embedding": "AACAPwAAAMA="}]}));
    let api = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "model", wire);
    assert_eq!(
        api.embed(&EmbedInput::new("a", Some(2)), EmbeddingMode::Document)
            .await
            .unwrap(),
        vec![1.0, -2.0]
    );
}

#[tokio::test]
async fn text_only_adapters_reject_explicit_images_before_transport() {
    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::Infinity, "text-only", wire.clone());
    let image = EmbedInput::image(ImageInput::parse(GIF).unwrap(), None);
    assert!(matches!(
        adapter.embed(&image, EmbeddingMode::Query).await,
        Err(SemanticError::Configuration(_))
    ));
    assert!(matches!(
        adapter
            .embed_batch(&[EmbedInput::new("caption", None), image], EmbeddingMode::Document)
            .await,
        Err(SemanticError::Configuration(_))
    ));
    assert!(wire.requests().is_empty());
}

#[tokio::test]
async fn infinity_separates_modalities_and_caps_image_batches() {
    let wire = MockTransport::new(indexed_reversed);
    let api = HttpEmbeddings::with_transport(EmbeddingService::InfinityClip, "TinyCLIP", wire.clone());
    let mut inputs = vec![EmbedInput::new("portable computer", Some(512))];
    for _ in 0..33 {
        inputs.push(EmbedInput::image(ImageInput::parse(GIF).unwrap(), Some(512)));
    }
    let result = api.embed_batch(&inputs, EmbeddingMode::Document).await.unwrap();
    assert_eq!(result.len(), 34);
    assert_eq!(result[32], [32.0]);
    assert_eq!(result[33], [1.0]);
    let sent = wire.requests();
    assert_eq!(sent[0].1["modality"], "text");
    assert_eq!(sent[0].1["input"], json!(["portable computer"]));
    assert_eq!(sent[1].1["modality"], "image");
    assert_eq!(sent[1].1["dimensions"], 512);
    assert_eq!(sent[1].1["input"][0], format!("data:image/gif;base64,{GIF}"));
    assert_eq!(sent[1].1["input"].as_array().unwrap().len(), 32);
    assert_eq!(sent[2].1["input"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn jina_sends_uri_payloads_pads_vectors_and_reports_executor_errors() {
    let wire = MockTransport::new(indexed_reversed);
    let api = HttpEmbeddings::with_transport(EmbeddingService::JinaClip, "model", wire.clone());
    let vector = api
        .embed(
            &EmbedInput::image(ImageInput::parse(GIF).unwrap(), Some(3)),
            EmbeddingMode::Document,
        )
        .await
        .unwrap();
    assert_eq!(vector, [1.0, 0.0, 0.0]);
    let sent = wire.requests();
    assert_eq!(sent[0].0, "post");
    assert_eq!(
        sent[0].1,
        json!({"execEndpoint": "/", "data": [{"uri": format!("data:image/gif;base64,{GIF}")}]})
    );
    let wire =
        MockTransport::new(|_, _| json!({"header": {"status": {"code": 1, "description": "executor unavailable"}}}));
    let api = HttpEmbeddings::with_transport(EmbeddingService::JinaClip, "model", wire);
    let error = api
        .embed(&EmbedInput::new("text", None), EmbeddingMode::Query)
        .await
        .unwrap_err();
    assert!(matches!(error, SemanticError::InvalidResponse(message) if message == "executor unavailable"));
}

#[tokio::test]
async fn image_inputs_decode_valid_wrapped_escaped_and_svg_data() {
    assert!(image_url("https://example.com/bilder/größe.jpg"));
    assert!(image_url("https://bücher.de/cover.jpg"));
    assert!(!image_url("größe.jpg"));
    assert!(!image_url("ein Bild von Bäumen"));
    assert_eq!(image_data_uri("aGVsbG8="), None);
    assert_eq!(image_data_uri("ZmFyYmZlbGQAAAABAAAAAQAAAAAAAP//"), None);

    let wrapped = GIF
        .as_bytes()
        .chunks(20)
        .map(|part| std::str::from_utf8(part).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n");
    let escaped = format!("data:image/gif;base64,%52{}", &GIF[1..]);
    for source in [GIF.to_owned(), wrapped, escaped] {
        assert_eq!(image_data_uri(&source).unwrap(), format!("data:image/gif;base64,{GIF}"));
        assert_eq!(&fetch_image(&source).await.unwrap()[..6], b"GIF89a");
    }
    let svg =
        "data:image/svg+xml;charset=utf-8;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjwvc3ZnPg==";
    assert_eq!(
        fetch_image(svg).await.unwrap(),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"
    );
}

#[tokio::test]
async fn clip_adapters_forward_svg_with_an_xml_prolog() {
    use base64::{Engine as _, engine::general_purpose};

    for (service, field) in [
        (EmbeddingService::InfinityClip, "input"),
        (EmbeddingService::JinaClip, "data"),
    ] {
        let transport = MockTransport::new(|_, _| json!({"data":[{"embedding":[1,0]}]}));
        let adapter = HttpEmbeddings::with_transport(service, "clip", transport.clone());
        for svg in [
            "<?xml version=\"1.0\"?><!DOCTYPE svg [<!ELEMENT svg ANY>]><svg/>",
            "<?xml version=\"1.0\"?><!-- logo --><svg/>",
        ] {
            let uri = format!("data:image/svg+xml;base64,{}", general_purpose::STANDARD.encode(svg));
            assert_eq!(fetch_image(&uri).await.unwrap(), svg.as_bytes());
            adapter
                .embed(
                    &EmbedInput::image(ImageInput::parse(&uri).unwrap(), Some(2)),
                    EmbeddingMode::Document,
                )
                .await
                .unwrap();
            let requests = transport.requests();
            let payload = &requests.last().unwrap().1[field];
            match service {
                EmbeddingService::InfinityClip => assert_eq!(*payload, json!(uri)),
                _ => assert_eq!(*payload, json!([{"uri":uri}])),
            }
        }
    }
}

#[tokio::test]
async fn clip_adapters_preserve_explicit_text_and_image_payloads() {
    let cases = [
        (
            "DATA:IMAGE/PNG;name=pixel;BASE64,%520lG%0BODlhYR==",
            Some("DATA:IMAGE/PNG;name=pixel;BASE64,R0lGODlhYR=="),
        ),
        ("R0lGODlhYR", Some("data:image/gif;base64,R0lGODlhYR")),
        (
            "UDYKMiAxCjI1NQpBQkNERUY=",
            Some("data:image/x-portable-pixmap;base64,UDYKMiAxCjI1NQpBQkNERUY="),
        ),
        ("file:///tmp/cover.bmp", None),
        ("/tmp/cover.bmp", None),
        ("ftp://example.com/cover.bmp", None),
        ("https://example.com/cover.bmp", Some("https://example.com/cover.bmp")),
        ("https://foo_bar.test/cover.bmp", None),
        ("data:image/png;base64,UE5H", None),
        ("data:image/png;base64,iVBORw0KGgo=", None),
        ("R0lGODlhYQ=", None),
    ];
    for service in [EmbeddingService::InfinityClip, EmbeddingService::JinaClip] {
        let transport = MockTransport::new(|_, _| json!({"data":[{"embedding":[1,0]}]}));
        let adapter = HttpEmbeddings::with_transport(service, "clip", transport.clone());
        for (source, uri) in cases {
            adapter
                .embed(&EmbedInput::new(source, Some(2)), EmbeddingMode::Document)
                .await
                .unwrap();
            let requests = transport.requests();
            let body = &requests.last().unwrap().1;
            if service == EmbeddingService::InfinityClip {
                assert_eq!(body["input"], source);
                assert_eq!(body["modality"], "text");
            } else {
                assert_eq!(body["data"], json!([{"text":source}]));
            }

            let image = ImageInput::parse(source);
            match uri {
                Some(uri) => {
                    adapter
                        .embed(&EmbedInput::image(image.unwrap(), Some(2)), EmbeddingMode::Document)
                        .await
                        .unwrap();
                    let requests = transport.requests();
                    let body = &requests.last().unwrap().1;
                    if service == EmbeddingService::InfinityClip {
                        assert_eq!(body["input"], uri);
                        assert_eq!(body["modality"], "image");
                    } else {
                        assert_eq!(body["data"], json!([{"uri":uri}]));
                    }
                }
                None => assert!(image.is_err(), "{source}"),
            }
        }
    }
}

#[test]
fn jpeg_conversion_keeps_a_thin_side_and_blends_transparent_pixels_on_white() {
    let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(400, 1, Rgba([0, 0, 0, 0])));
    let mut source = std::io::Cursor::new(Vec::new());
    image.write_to(&mut source, ImageFormat::Png).unwrap();
    let jpeg = resize_image(source.get_ref(), 224).unwrap();
    assert_eq!(image::guess_format(&jpeg).unwrap(), ImageFormat::Jpeg);
    let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
    assert_eq!(decoded.dimensions(), (224, 1));
    assert_eq!(decoded.get_pixel(0, 0).0, [255, 255, 255]);
}

#[tokio::test]
async fn rerank_wire_keys_results_and_offsets_follow_the_service() {
    for (service, path, limit, chunk_size) in [
        (RerankService::Cohere, "/v2/rerank", "top_n", 4),
        (RerankService::Voyage, "/v1/rerank", "top_k", 1000),
        (RerankService::Infinity, "rerank", "top_n", 2048),
    ] {
        let wire = MockTransport::new(|path, body| {
            let docs = body["documents"].as_array().unwrap();
            let last = docs.len() - 1;
            let score = if docs[last] == "best" { 0.9 } else { 0.1 };
            json!({ (if path == "/v1/rerank" { "data" } else { "results" }): [{"index": last, "relevance_score": score}] })
        });
        let api = HttpReranker::with_transport(service, "model", wire.clone());
        assert!(api.rerank(&["none".into()], "q", Some(0)).await.unwrap().is_empty());
        assert!(api.rerank(&[], "q", Some(5)).await.unwrap().is_empty());
        assert!(wire.requests().is_empty());

        let mut docs = vec!["other".into(); chunk_size];
        docs.push("best".into());
        let rankings = api.rerank(&docs, "q", Some(1)).await.unwrap();
        assert_eq!(
            rankings,
            vec![Ranking {
                index: chunk_size,
                score: 0.9
            }]
        );
        let sent = wire.requests();
        assert_eq!(sent.len(), if service == RerankService::Cohere { 1 } else { 2 });
        assert_eq!(sent[0].0, path);
        assert_eq!(sent[0].1[limit], 1);
        assert_eq!(sent[0].1["documents"][0], "other");
    }
}

#[tokio::test]
async fn voyage_rerank_budget_counts_the_query_for_each_document() {
    let wire = MockTransport::new(|_, _| json!({"data": []}));
    let api = HttpReranker::with_transport(RerankService::Voyage, "rerank-1", wire.clone());
    let docs = vec!["book".into(); 21];
    api.rerank(&docs, &"a".repeat(5000), None).await.unwrap();
    assert_eq!(
        wire.requests()
            .iter()
            .map(|(_, body)| body["documents"].as_array().unwrap().len())
            .collect::<Vec<_>>(),
        [19, 2]
    );
}

#[tokio::test]
async fn provider_http_error_keeps_status_retry_header_and_original_body() {
    let (endpoint, server) = serve(vec![(
        429,
        "Retry-After: 2\r\n",
        br#"{"message":"rate limit exceeded"}"#.to_vec(),
    )]);
    let endpoint = format!("{endpoint}/gateway/");
    let api = HttpEmbeddings::new(EmbeddingService::Infinity, Some(&endpoint), None, None).unwrap();
    let result = api
        .embed(&EmbedInput::new("book", Some(1)), EmbeddingMode::Document)
        .await;
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /gateway/embeddings HTTP/1.1");
    assert_eq!(requests[0].json()["input"], "book");
    let Err(SemanticError::ProviderHttp(error)) = result else {
        panic!("unexpected response: {result:?}")
    };
    assert_eq!(error.status, 429);
    assert_eq!(error.headers["retry-after"], "2");
    assert_eq!(error.body, b"{\"message\":\"rate limit exceeded\"}");
}

#[tokio::test]
async fn recommendation_hits_fetches_seeds_runs_multisearch_and_hides_embeddings() {
    let mut step = 0;
    let (endpoint, server) = serve_requests(2, move |request| {
        let response = if step == 0 {
            assert_eq!(request.line, "POST /products/_mget HTTP/1.1");
            assert_eq!(request.json()["docs"][0]["_id"], "seed");
            json!({"docs": [{"_id": "seed", "_index": "products", "found": true,
                "_source": {"_embeddings": {"title": {"v": [1, 0]}}}}]})
        } else {
            assert_eq!(request.line, "POST /_msearch HTTP/1.1");
            let lines = request.ndjson();
            assert_eq!(lines[0]["index"], "products");
            let body = &lines[1];
            assert_eq!(body["size"], 10);
            assert_eq!(body["knn"][0]["query_vector"], json!([1.0, 0.0]));
            assert_eq!(
                body["knn"][0]["filter"]["bool"]["filter"][1]["bool"]["must_not"][0]["ids"]["values"],
                json!(["seed"])
            );
            json!({"responses": [{"status": 200, "hits": {"hits": [{"_id": "same topic", "_index": "products",
                "_source": {"title": "Good book", "_embeddings": {"title": {"v": [1, 0]}}}}]}}]})
        };
        step += 1;
        (200, "", response.to_string().into_bytes())
    });
    let client = sigmie::engine::Client::new(&endpoint, SemanticEngine::Elasticsearch).unwrap();
    let recommendation = Recommendation {
        fields: vec![("title".into(), 1.0)],
        seed_ids: vec!["seed".into()],
        top_k: 1,
        mmr_lambda: Some(0.5),
        ..Default::default()
    };
    let fields = [SemanticField::new("title", [VectorField::accuracy(1, 2).unwrap()])];
    let hits = recommendation.hits(&client, "products", &fields).await.unwrap();
    server.join().unwrap();
    assert_eq!(hits[0]["_id"], "same topic");
    assert_eq!(hits[0]["_source"], json!({"title": "Good book"}));
    assert_eq!(hits[0]["_score"], json!(1.0 / 61.0));
}

#[tokio::test]
// PHP AiApisTest::test_clip_providers_send_canonical_base64_image_data
// PHP AiApisTest::infinity_sends_local_image_bytes_for_all_embedding_methods
// PHP AiApisTest::infinity_sends_dimensions_for_text_and_image
// PHP AiApisTest::test_provider_jina_uploads_local_image_bytes
async fn image_adapters_preserve_payload_width_and_local_bytes() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("sigmie-provider-image-{}-{stamp}.gif", std::process::id()));
    let bytes = fetch_image(GIF).await.unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let trusted = ImageInput::from_trusted_path(&path).await.unwrap();
    std::fs::remove_file(path).unwrap();
    let supplied = ImageInput::from_bytes(bytes).unwrap();
    let uri = format!("data:image/gif;base64,{GIF}");
    let wrapped = format!("{}\n{}", &GIF[..24], &GIF[24..]);
    for service in [EmbeddingService::InfinityClip, EmbeddingService::JinaClip] {
        let wire = MockTransport::new(indexed_reversed);
        let adapter = HttpEmbeddings::with_transport(service, "clip", wire.clone());
        adapter
            .embed(&EmbedInput::image(trusted.clone(), Some(256)), EmbeddingMode::Document)
            .await
            .unwrap();
        adapter
            .embed(
                &EmbedInput::image(ImageInput::parse(&wrapped).unwrap(), Some(256)),
                EmbeddingMode::Document,
            )
            .await
            .unwrap();
        adapter
            .embed_batch(
                &[
                    EmbedInput::image(supplied.clone(), Some(128)),
                    EmbedInput::image(ImageInput::parse(&wrapped).unwrap(), None),
                ],
                EmbeddingMode::Query,
            )
            .await
            .unwrap();
        let requests = wire.requests();
        assert_eq!(requests.len(), 4);
        if service == EmbeddingService::InfinityClip {
            assert_eq!(requests[0].1["input"], uri);
            assert_eq!(requests[1].1["input"], uri);
            assert_eq!(requests[2].1["input"], json!([uri]));
            assert_eq!(requests[3].1["input"], json!([uri]));
            assert_eq!(requests[0].1["dimensions"], 256);
            assert_eq!(requests[2].1["dimensions"], 128);
            assert!(requests[3].1.get("dimensions").is_none());
        } else {
            assert_eq!(requests[0].1["data"], json!([{"blob":GIF}]));
            assert_eq!(requests[1].1["data"], json!([{"uri":uri}]));
            assert_eq!(requests[2].1["data"], json!([{"blob":GIF}]));
        }
    }

    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::Infinity, "model", wire.clone());
    adapter
        .embed(&EmbedInput::new("text", Some(256)), EmbeddingMode::Document)
        .await
        .unwrap();
    adapter
        .embed_batch(&[EmbedInput::new("text", None)], EmbeddingMode::Query)
        .await
        .unwrap();
    assert_eq!(wire.requests()[0].1["dimensions"], 256);
    assert!(wire.requests()[1].1.get("dimensions").is_none());
}

#[tokio::test]
// PHP AiApisTest::self_hosted_adapters_preserve_the_base_url_path
// PHP AiApisTest::test_provider_malformed_json_raises_decode_error
// PHP AiApisTest::test_provider_rate_limit_errors_preserve_the_provider_response
async fn native_http_adapters_preserve_mount_path_and_failure_details() {
    let (endpoint, server) = serve(vec![
        (200, "", br#"{"data":[{"index":0,"embedding":[1,0]}]}"#.to_vec()),
        (200, "", br#"{"results":"#.to_vec()),
        (429, "Retry-After: 2\r\n", b"service is busy".to_vec()),
    ]);
    let base = format!("{endpoint}/gateway/models/");
    let embeddings = HttpEmbeddings::new(EmbeddingService::Infinity, Some(&base), Some("local"), None).unwrap();
    assert_eq!(
        embeddings
            .embed(&EmbedInput::new("first", None), EmbeddingMode::Query)
            .await
            .unwrap(),
        vec![1., 0.]
    );
    let reranker = HttpReranker::new(RerankService::Infinity, Some(&base), Some("local"), None).unwrap();
    let docs = ["book".to_owned()];
    let malformed = reranker.rerank(&docs, "book", Some(1)).await.unwrap_err();
    assert!(matches!(malformed,SemanticError::Transport(error) if error.is_decode()));
    let limited = reranker.rerank(&docs, "book", Some(1)).await.unwrap_err();
    let SemanticError::ProviderHttp(limited) = limited else {
        panic!("{limited:?}")
    };
    assert_eq!(limited.status.as_u16(), 429);
    assert_eq!(limited.headers["retry-after"], "2");
    assert_eq!(limited.body, b"service is busy");
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "POST /gateway/models/embeddings HTTP/1.1");
    assert_eq!(requests[1].line, "POST /gateway/models/rerank HTTP/1.1");
    assert_eq!(requests[1].json()["documents"], json!(["book"]));
}

#[tokio::test]
// PHP AiApisTest::test_provider_missing_rerank_results_are_rejected
// PHP AiApisTest::test_provider_rerank_rejects_indices_outside_the_input
// PHP AiApisTest::test_api_response_rejects_a_non_numeric_rerank_score
// PHP AiApisTest::test_api_response_requires_a_json_object
async fn malformed_provider_shapes_fail_at_the_adapter_boundary() {
    let good = MockTransport::new(|_, _| json!({"results":[]}));
    let reranker = HttpReranker::with_transport(RerankService::Infinity, "model", good);
    assert!(
        reranker
            .rerank(&["book".into()], "book", None)
            .await
            .unwrap()
            .is_empty()
    );
    let cases: [fn(&str, &Value) -> Value; 4] = [
        |_, _| json!({"detail":"Reranker unavailable"}),
        |_, _| json!({"results":[{"index":2,"relevance_score":0.9}]}),
        |_, _| json!({"results":[{"index":0,"relevance_score":"invalid"}]}),
        |_, _| json!([]),
    ];
    for respond in cases {
        let reranker = HttpReranker::with_transport(RerankService::Infinity, "model", MockTransport::new(respond));
        assert!(matches!(
            reranker.rerank(&["book".into()], "book", None).await,
            Err(SemanticError::InvalidResponse(_))
        ));
    }
}

#[tokio::test]
// PHP AiApisTest::test_batch_dimensions_match_the_fake_request
// PHP AiApisTest::a_null_dimension_is_not_sent_as_zero
// PHP AiApisTest::test_provider_batch_requests_respect_adapter_limits"Cohere"
// PHP AiApisTest::test_provider_cohere_omits_dimensions_outside_model_options
// PHP AiApisTest::cohere_embed_reads_the_embeddings_float_vector
// PHP AiApisTest::cohere_v4_requests_output_dimension_on_single_and_promise
// PHP AiApisTest::test_classification_accepts_fixed_width_embeddings
async fn provider_widths_and_cohere_limits_survive_native_batching() {
    let wire = MockTransport::new(|_, body| {
        let count = body["texts"].as_array().unwrap().len();
        let width = body["output_dimension"].as_u64().unwrap_or(2) as usize;
        json!({"embeddings":{"float":vec![vec![1.;width];count]}})
    });
    let cohere = HttpEmbeddings::with_transport(
        EmbeddingService::Cohere(CohereInput::SearchDocument),
        "embed-v4.0",
        wire.clone(),
    );
    let mut inputs = vec![EmbedInput::new("guide", Some(256)); 97];
    inputs.push(EmbedInput::without_dimensions("guide"));
    let result = cohere.embed_batch(&inputs, EmbeddingMode::Document).await.unwrap();
    assert_eq!(result.len(), 98);
    assert_eq!(result[96].len(), 256);
    assert_eq!(result[97], [1., 1.]);
    let response = cohere
        .embed(&EmbedInput::new("guide", Some(5)), EmbeddingMode::Document)
        .await
        .unwrap();
    assert_eq!(response, [1., 1., 0., 0., 0.]);
    let response = cohere
        .embed(&EmbedInput::new("guide", Some(256)), EmbeddingMode::Query)
        .await
        .unwrap();
    assert_eq!(response.len(), 256);
    let reqs = wire.requests();
    assert_eq!(
        reqs.iter()
            .map(|(_, body)| body["texts"].as_array().unwrap().len())
            .collect::<Vec<_>>(),
        [96, 1, 1, 1, 1]
    );
    assert_eq!(reqs[0].1["output_dimension"], 256);
    assert!(reqs[2].1.get("output_dimension").is_none());
    assert!(reqs[3].1.get("output_dimension").is_none());
    assert_eq!(reqs[4].1["output_dimension"], 256);
    assert_eq!(reqs[4].1["input_type"], "search_query");

    let wire = MockTransport::new(|_, _| json!({"data":[{"index":0,"embedding":vec![1.;1536]}]}));
    let ada = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "text-embedding-ada-002", wire.clone());
    let mut classification = Classification::default();
    let result = classification
        .examples([Example::new("pet", "cat")])
        .input("kitten")
        .classify(&ada)
        .await
        .unwrap();
    assert_eq!(result.score("pet"), Some(1.));
    assert!(wire.requests().iter().all(|(_, body)| body.get("dimensions").is_none()));
}

#[tokio::test]
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"OpenAI"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Legacy OpenAI"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Voyage"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Legacy Voyage"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Infinity"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Infinity CLIP"
async fn packed_float_embeddings_are_decoded_in_native_adapter_outputs() {
    for service in [
        EmbeddingService::OpenAi,
        EmbeddingService::Voyage,
        EmbeddingService::VoyageLegacy,
        EmbeddingService::Infinity,
        EmbeddingService::InfinityClip,
    ] {
        let wire = MockTransport::new(|_, body| {
            let mut rows = vec![json!({"index":0,"embedding":"AACAPwAAAMA="})];
            if body["input"].as_array().is_some_and(|inputs| inputs.len() == 2) {
                rows.insert(0, json!({"index":1,"embedding":"AAAAwAAAgD8="}));
            }
            json!({"data":rows})
        });
        let adapter = HttpEmbeddings::with_transport(service, "model", wire);
        let input = EmbedInput::new("book", Some(2));
        assert_eq!(adapter.embed(&input, EmbeddingMode::Document).await.unwrap(), [1., -2.]);
        let vectors = adapter
            .embed_batch(&[input, EmbedInput::new("guide", Some(2))], EmbeddingMode::Document)
            .await
            .unwrap();
        assert_eq!(vectors, [vec![1., -2.], vec![-2., 1.]]);
    }
}

#[tokio::test]
// PHP AiApisTest::test_provider_errors_keep_the_original_response"OpenAI embeddings"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Voyage embeddings"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Cohere embeddings"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Infinity embeddings"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Infinity CLIP"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Jina CLIP"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Voyage rerank"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Cohere rerank"
// PHP AiApisTest::test_provider_errors_keep_the_original_response"Infinity rerank"
async fn every_native_provider_preserves_the_original_failure_response() {
    let (endpoint, server) = serve(vec![(503, "", b"Service unavailable".to_vec()); 9]);
    let assert_response = |error| {
        let SemanticError::ProviderHttp(error) = error else {
            panic!("{error:?}")
        };
        assert_eq!(error.status.as_u16(), 503);
        assert_eq!(error.body, b"Service unavailable");
    };
    for service in [
        EmbeddingService::OpenAi,
        EmbeddingService::Voyage,
        EmbeddingService::Cohere(CohereInput::SearchDocument),
        EmbeddingService::Infinity,
        EmbeddingService::InfinityClip,
        EmbeddingService::JinaClip,
    ] {
        let adapter = HttpEmbeddings::new(service, Some(&endpoint), None, None).unwrap();
        assert_response(
            adapter
                .embed(&EmbedInput::new("book", None), EmbeddingMode::Document)
                .await
                .unwrap_err(),
        );
    }
    for service in [RerankService::Voyage, RerankService::Cohere, RerankService::Infinity] {
        let adapter = HttpReranker::new(service, Some(&endpoint), None, None).unwrap();
        assert_response(adapter.rerank(&["book".into()], "book", None).await.unwrap_err());
    }
    server.join().unwrap();
}

#[tokio::test]
// PHP AiApisTest::test_rerank_adapters_send_structured_document_text"Cohere"
// PHP AiApisTest::test_rerank_adapters_send_structured_document_text"Voyage"
// PHP AiApisTest::test_rerank_adapters_send_structured_document_text"Infinity"
// PHP AiApisTest::test_provider_rerank_serializes_sparse_documents_as_a_list"Cohere"
// PHP AiApisTest::test_provider_rerank_serializes_sparse_documents_as_a_list"Voyage"
// PHP AiApisTest::test_provider_rerank_serializes_sparse_documents_as_a_list"Infinity"
// PHP RerankerTest::test_rerank_adapters_send_sparse_document_arrays_as_lists
async fn rerank_adapters_send_ordered_structured_document_strings() {
    let documents = vec![
        None,
        Some(json!({"_id":"a","_source":{"title":"First book","authors":["Alice","Bob"]}})),
        None,
        Some(json!({"_id":"b","_source":{"title":"Second book","authors":["Arthur"]}})),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let plan = Rerank {
        query: Some("book".into()),
        top_k: Some(2),
        ..Default::default()
    };
    for service in [RerankService::Cohere, RerankService::Voyage, RerankService::Infinity] {
        let wire = MockTransport::new(
            |path, _| json!({ (if path=="/v1/rerank" {"data"} else {"results"}):[{"index":1,"relevance_score":0.9}] }),
        );
        let adapter = HttpReranker::with_transport(service, "model", wire.clone());
        let rank = plan.run(&documents, &adapter).await.unwrap();
        assert_eq!(rank[0]["_id"], "b");
        let reqs = wire.requests();
        let docs = reqs[0].1["documents"].as_array().unwrap();
        assert_eq!(docs.len(), 2);
        let first = docs[0].as_str().unwrap();
        assert!(first.contains("First book") && first.contains("Alice") && first.contains("Bob"));
        let second = docs[1].as_str().unwrap();
        assert!(second.contains("Second book") && second.contains("Arthur"));
    }
}

#[tokio::test]
// PHP ApiAssertionsExampleTest::test_fake_rejects_invalid_openai_widths#0
// PHP ApiAssertionsExampleTest::test_fake_rejects_invalid_openai_widths#1
// PHP ApiAssertionsExampleTest::test_fake_rejects_invalid_openai_widths#2
// PHP ApiAssertionsExampleTest::test_hosted_embedding_fakes_return_the_native_width
// PHP ApiAssertionsExampleTest::test_fake_openai_batches_use_the_model_dimensions
async fn provider_fixtures_observe_actual_model_dimension_guards() {
    let bad = MockTransport::new(indexed_reversed);
    for (model, dims, batch) in [
        ("text-embedding-3-small", 1537, false),
        ("text-embedding-ada-002", 32, true),
        ("text-embedding-3-large", 0, false),
    ] {
        let adapter = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, model, bad.clone());
        let input = EmbedInput::new("book", Some(dims));
        let result = if batch {
            adapter.embed_batch(&[input], EmbeddingMode::Document).await
        } else {
            adapter
                .embed(&input, EmbeddingMode::Document)
                .await
                .map(|vector| vec![vector])
        };
        assert!(matches!(result, Err(SemanticError::Configuration(_))));
    }
    assert!(bad.requests().is_empty());

    let wire = MockTransport::new(|_, body| {
        let inputs = body["input"].as_array().unwrap().len();
        let width = body["dimensions"].as_u64().unwrap() as usize;
        json!({"data":vec![json!({"embedding":vec![1.0;width]}); inputs]})
    });
    let large = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "text-embedding-3-large", wire);
    let vectors = large
        .embed_batch(
            &[EmbedInput::new("pear", None), EmbedInput::new("apple", Some(8))],
            EmbeddingMode::Document,
        )
        .await
        .unwrap();
    assert_eq!(vectors.iter().map(Vec::len).collect::<Vec<_>>(), [3072, 8]);

    let cohere = MockTransport::new(|_, _| json!({"embeddings":{"float":[vec![0.01;1024]]}}));
    let voyage = MockTransport::new(|_, _| json!({"data":[{"embedding":vec![0.01;512]}]}));
    for (adapter, width) in [
        (
            HttpEmbeddings::with_transport(
                EmbeddingService::Cohere(CohereInput::SearchQuery),
                "embed-english-v3.0",
                cohere,
            ),
            1024,
        ),
        (
            HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3-lite", voyage),
            512,
        ),
    ] {
        let vectors = adapter
            .embed_batch(&[EmbedInput::new("東京", None)], EmbeddingMode::Document)
            .await
            .unwrap();
        assert_eq!(vectors[0].len(), width);
        let vector = adapter
            .embed(&EmbedInput::new("東京", Some(0)), EmbeddingMode::Query)
            .await
            .unwrap();
        assert_eq!(vector.len(), width);
    }
}

#[tokio::test]
async fn voyage_vector_pool_requests_query_mode_for_single_and_batch_fetches() {
    let transport = MockTransport::new(indexed_reversed);
    let provider = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3", transport.clone());
    let mut pool = VectorPool::default();
    pool.fetch_many(&provider, &[EmbedInput::new("book", Some(1))])
        .await
        .unwrap();
    pool.fetch(&provider, EmbedInput::new("another", Some(1)))
        .await
        .unwrap();
    provider
        .embed(&EmbedInput::new("document", None), EmbeddingMode::Document)
        .await
        .unwrap();
    assert_eq!(
        transport
            .requests()
            .iter()
            .map(|(_, body)| body["input_type"].clone())
            .collect::<Vec<_>>(),
        [json!("query"), json!("query"), json!("document")]
    );
}

#[tokio::test]
async fn vector_pool_rejects_a_provider_result_without_the_requested_index() {
    let transport = MockTransport::new(|_, _| json!({"data":[{"index":1,"embedding":[1]}]}));
    let provider = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3", transport);
    let mut pool = VectorPool::default();
    let input = EmbedInput::new("book", Some(1));
    let error = pool
        .fetch_many(&provider, std::slice::from_ref(&input))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("invalid or duplicate input index"));
    assert_eq!(pool.get(&input), None);
}

fn adapter_vectors(path: &str, body: &Value) -> Value {
    let inputs = body
        .get("texts")
        .or_else(|| body.get("input"))
        .or_else(|| body.get("data"))
        .unwrap();
    let inputs = inputs.as_array().cloned().unwrap_or_else(|| vec![inputs.clone()]);
    let dimensions = body["dimensions"]
        .as_u64()
        .or_else(|| body["output_dimension"].as_u64())
        .unwrap_or(if path == "post" { 512 } else { 384 }) as usize;
    let vectors = inputs
        .iter()
        .map(|input| {
            let input = input
                .as_str()
                .or_else(|| input["text"].as_str())
                .or_else(|| input["uri"].as_str())
                .unwrap()
                .to_lowercase();
            let slot = usize::from(input.contains("basketball") || input.contains("pirate") || input.contains("react"));
            let mut vector = vec![0.001; dimensions];
            vector[slot] = 1.0;
            vector
        })
        .collect::<Vec<_>>();
    if body.get("texts").is_some() {
        json!({"embeddings":{"float":vectors}})
    } else {
        json!({"data":vectors.into_iter().enumerate()
            .map(|(index, embedding)| json!({"index":index,"embedding":embedding})).collect::<Vec<_>>()})
    }
}

fn adapter_engines() -> impl Iterator<Item = sigmie::engine::Client> {
    use sigmie::engine::{Client, Engine};
    [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ]
    .into_iter()
    .map(|(variable, engine)| Client::new(&std::env::var(variable).expect(variable), engine).unwrap())
}

fn adapter_index_name(provider: &str) -> String {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("sigmie-adapter-{}-{time}-{provider}", std::process::id())
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn configured_embedding_adapters_index_and_search_documents() {
    // AiApisTest::real_embedding_apis_index_and_search_documents_through_elasticsearch
    use sigmie::{
        Provider, Sigmie,
        engine::{Document, Refresh},
        search::{Field, Properties},
    };
    for client in adapter_engines() {
        for (name, service, model) in [
            ("openai", EmbeddingService::OpenAi, "text-embedding-3-small"),
            (
                "cohere",
                EmbeddingService::Cohere(CohereInput::SearchDocument),
                "embed-english-v3.0",
            ),
            ("infinity", EmbeddingService::Infinity, "BAAI/bge-small-en-v1.5"),
            ("voyage", EmbeddingService::Voyage, "voyage-2"),
            ("voyage-legacy", EmbeddingService::VoyageLegacy, "voyage-3"),
        ] {
            let wire = MockTransport::new(adapter_vectors);
            let adapter = Arc::new(HttpEmbeddings::with_transport(service, model, wire.clone()));
            assert!(!adapter.model().is_empty());
            assert!(adapter.max_batch_size() > 0);
            for mode in [EmbeddingMode::Document, EmbeddingMode::Query] {
                for width in [3, 256] {
                    assert_eq!(
                        adapter
                            .embed(&EmbedInput::new("accounting audit", Some(width)), mode)
                            .await
                            .unwrap()
                            .len(),
                        width
                    );
                }
            }
            assert!(
                adapter
                    .embed_batch(&[], EmbeddingMode::Document)
                    .await
                    .unwrap()
                    .is_empty()
            );
            for width in [256, 128] {
                assert_eq!(
                    adapter
                        .embed_batch(
                            &[EmbedInput::new("accounting audit", Some(width))],
                            EmbeddingMode::Document
                        )
                        .await
                        .unwrap()[0]
                        .len(),
                    width
                );
            }
            let api_name = format!("real-{name}");
            let mut app = Sigmie::new(client.clone());
            app.register_api(&api_name, Provider::Embeddings(adapter));
            let alias = adapter_index_name(name);
            let mut vector = VectorField::accuracy(1, 384).unwrap();
            vector.api = Some(api_name);
            let vector_name = vector.name(&FieldKind::Text);
            let mut index = app
                .index(&alias, Properties::new([Field::new("title", "text")]))
                .unwrap()
                .with_semantic_fields([SemanticField::new("title", [vector])]);
            index.replicas = 0;
            let created = index.create().await.unwrap();
            let check = tokio::spawn(async move {
                let docs = index.collect().with_refresh(Refresh::Immediate);
                let good = format!("{name}-accounting");
                docs.merge(&[
                    Document::new(json!({"title":"Accounting ledger reconciliation"})).with_id(&good),
                    Document::new(json!({"title":"Basketball training schedule"}))
                        .with_id(format!("{name}-basketball")),
                ])
                .await
                .unwrap();
                let stored = index.client().get_document(index.name(), &good).await.unwrap().unwrap();
                assert_eq!(
                    stored.source["_embeddings"]["title"][vector_name]
                        .as_array()
                        .unwrap()
                        .len(),
                    384
                );
                let query = SemanticQuery::new(SemanticInput::Text("accounting audit".into()));
                let response = index.search("").semantic(&[query]).get().await.unwrap();
                assert_eq!(response.hits()[0].document.id.as_deref(), Some(good.as_str()));
                assert_eq!(
                    response.hits()[0].document.source["title"],
                    "Accounting ledger reconciliation"
                );
                let requests = wire.requests();
                assert!(
                    requests
                        .iter()
                        .any(|(_, body)| body.to_string().contains("Accounting ledger reconciliation"))
                );
                if service == EmbeddingService::Voyage {
                    assert_eq!(requests.last().unwrap().1["input_type"], "query");
                }
                if service == EmbeddingService::VoyageLegacy {
                    assert!(requests.iter().all(|(_, body)| body.get("input_type").is_none()));
                }
            })
            .await;
            created.delete().await.unwrap();
            check.unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn configured_clip_adapters_index_images_and_match_text() {
    // ImageSearchTest::real_clip_apis_index_and_search_images_through_elasticsearch
    use sigmie::{
        Provider, Sigmie,
        engine::{Document, Refresh},
        search::{Field, Properties},
    };
    let red = "https://example.com/red-car.jpeg";
    let pirate = "https://example.com/pirate-ship.jpeg";
    for client in adapter_engines() {
        for (name, service, model) in [
            (
                "infinity",
                EmbeddingService::InfinityClip,
                "wkcn/TinyCLIP-ViT-8M-16-Text-3M-YFCC15M",
            ),
            ("jina", EmbeddingService::JinaClip, "ViT-B/32"),
        ] {
            let wire = MockTransport::new(adapter_vectors);
            let adapter = Arc::new(HttpEmbeddings::with_transport(service, model, wire.clone()));
            assert!(!adapter.model().is_empty());
            assert!(adapter.max_batch_size() > 0);
            let inputs = [
                EmbedInput::new("red car", Some(512)),
                EmbedInput::image(ImageInput::parse(red).unwrap(), Some(512)),
                EmbedInput::image(ImageInput::parse(GIF).unwrap(), Some(512)),
            ];
            for input in inputs {
                assert_eq!(adapter.embed(&input, EmbeddingMode::Document).await.unwrap().len(), 512);
            }
            assert!(
                adapter
                    .embed_batch(&[], EmbeddingMode::Document)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let mut app = Sigmie::new(client.clone());
            let api_name = format!("real-{name}");
            app.register_api(&api_name, Provider::Embeddings(adapter));
            let alias = adapter_index_name(name);
            let mut vector = VectorField::accuracy(1, 512).unwrap();
            vector.api = Some(api_name);
            let vector_name = vector.name(&FieldKind::Image);
            let mut field = SemanticField::new("image", [vector]);
            field.kind = FieldKind::Image;
            let mut index = app
                .index(&alias, Properties::new([Field::new("image", "image")]))
                .unwrap()
                .with_semantic_fields([field]);
            index.replicas = 0;
            let created = index.create().await.unwrap();
            let check = tokio::spawn(async move {
                let docs = index.collect().with_refresh(Refresh::Immediate);
                let good = format!("{name}-red-car");
                docs.merge(&[
                    Document::new(json!({"image":red})).with_id(&good),
                    Document::new(json!({"image":pirate})).with_id(format!("{name}-pirate-ship")),
                ])
                .await
                .unwrap();
                let stored = index.client().get_document(index.name(), &good).await.unwrap().unwrap();
                assert_eq!(
                    stored.source["_embeddings"]["image"][vector_name]
                        .as_array()
                        .unwrap()
                        .len(),
                    512
                );
                let mut query = SemanticQuery::new(SemanticInput::Text("red car".into()));
                query.fields = Some(vec!["image".into()]);
                let hits = index.search("").semantic(&[query]).size(1).get().await.unwrap();
                assert_eq!(hits.hits().len(), 1);
                assert_eq!(hits.hits()[0].document.id.as_deref(), Some(good.as_str()));
                assert_eq!(hits.hits()[0].document.source["image"], red);
                let requests = wire.requests();
                assert!(requests.iter().any(|(_, body)| body.to_string().contains(pirate)));
                assert!(requests.last().unwrap().1.to_string().contains("red car"));
            })
            .await;
            created.delete().await.unwrap();
            check.unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn configured_rerank_adapters_reorder_semantic_engine_hits() {
    // RerankerTest::real_rerank_apis_reorder_elasticsearch_hits
    use sigmie::{
        SigmieIndex,
        engine::{Document, Refresh},
        search::{Field, Properties},
    };
    for client in adapter_engines() {
        for (name, service) in [
            ("cohere", RerankService::Cohere),
            ("infinity", RerankService::Infinity),
            ("voyage", RerankService::Voyage),
        ] {
            let wire = MockTransport::new(|path, body| {
                let mut results = body["documents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(index, doc)| {
                        let doc = doc.as_str().unwrap();
                        let score = if doc.contains("Django") {
                            96
                        } else if doc.contains("Laravel") {
                            82
                        } else {
                            11
                        };
                        (score, index)
                    })
                    .collect::<Vec<_>>();
                results.sort_unstable_by(|a, b| b.cmp(a));
                let limit = body["top_k"]
                    .as_u64()
                    .or_else(|| body["top_n"].as_u64())
                    .unwrap_or(u64::MAX);
                let key = if path == "/v1/rerank" { "data" } else { "results" };
                json!({key:results.into_iter().take(limit as usize).map(|(score, index)| {
                    json!({"index":index,"relevance_score":f64::from(score)/100.0})
                }).collect::<Vec<_>>()})
            });
            let adapter = HttpReranker::with_transport(service, "fixture", wire.clone());
            let direct = adapter
                .rerank(
                    &["title: Laravel".into(), "title: Django".into()],
                    "best framework",
                    None,
                )
                .await
                .unwrap();
            assert_eq!(direct[0], Ranking { index: 1, score: 0.96 });
            let alias = adapter_index_name(name);
            let vector = VectorField::accuracy(1, 384).unwrap();
            let embeddings = HttpEmbeddings::with_transport(
                EmbeddingService::OpenAi,
                "text-embedding-3-small",
                MockTransport::new(adapter_vectors),
            );
            let mut index = SigmieIndex::new(
                client.clone(),
                &alias,
                Properties::new([Field::new("title", "text"), Field::new("description", "text")]),
            )
            .unwrap()
            .with_semantic_fields([
                SemanticField::new("title", [vector.clone()]),
                SemanticField::new("description", [vector]),
            ])
            .with_embedding_provider("default", Arc::new(embeddings));
            index.replicas = 0;
            let created = index.create().await.unwrap();
            let check = tokio::spawn(async move {
                index
                    .collect()
                    .with_refresh(Refresh::Immediate)
                    .merge(&[
                        Document::new(json!({"title":"Laravel","description":"PHP web framework"}))
                            .with_id(format!("{name}-laravel")),
                        Document::new(json!({"title":"Django","description":"Python web framework"}))
                            .with_id(format!("{name}-django")),
                        Document::new(json!({"title":"React","description":"JavaScript interface library"}))
                            .with_id(format!("{name}-react")),
                    ])
                    .await
                    .unwrap();
                let fields = vec!["title".into(), "description".into()];
                let mut query = SemanticQuery::new(SemanticInput::Text("framework".into()));
                query.fields = Some(fields.clone());
                let response = index
                    .search("")
                    .semantic(&[query])
                    .size(3)
                    .sort("_id:desc")
                    .get()
                    .await
                    .unwrap();
                assert!(response.total().unwrap().value >= 2);
                assert_ne!(
                    response.hits()[0].document.id.as_deref(),
                    Some(format!("{name}-django").as_str())
                );
                let ranked = Rerank {
                    query: Some("best framework".into()),
                    fields,
                    top_k: Some(2),
                }
                .run_formatted(response.php(), &adapter)
                .await
                .unwrap();
                assert_eq!(ranked.len(), 2);
                assert_eq!(ranked[0]["_id"], format!("{name}-django"));
                assert_eq!(ranked[0]["_source"]["title"], "Django");
                assert_eq!(ranked[0]["_rerank_score"], 0.96);
                assert_eq!(ranked[1]["_id"], format!("{name}-laravel"));
            })
            .await;
            created.delete().await.unwrap();
            check.unwrap();
        }
    }
}
