use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use serde_json::{Value, json};
use sigmie::semantic::*;

type Recorded = Arc<Mutex<Vec<(String, Value)>>>;

#[derive(Clone)]
struct MockTransport {
    requests: Recorded,
    respond: fn(&str, &Value) -> Value,
}

impl MockTransport {
    fn new(respond: fn(&str, &Value) -> Value) -> Self {
        Self { requests: Arc::default(), respond }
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
    let count = body["input"].as_array().or_else(|| body["data"].as_array()).map_or(1, Vec::len);
    json!({"data": (0..count).rev().map(|index| json!({"index": index, "embedding": [index + 1]})).collect::<Vec<_>>()})
}

const GIF: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

#[tokio::test]
async fn provider_vectors_follow_input_indexes_across_dimensions() {
    for service in [EmbeddingService::OpenAi, EmbeddingService::Voyage, EmbeddingService::Infinity] {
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
        let expected = if service == EmbeddingService::Voyage { vec![1.0, 0.0] } else { vec![1.0] };
        assert_eq!(result[1], expected);
    }
}

#[tokio::test]
async fn provider_limits_and_native_default_dimensions() {
    let wire = MockTransport::new(indexed_reversed);
    let params = [
        (EmbeddingService::OpenAi, "text-embedding-3-large", 2048),
        (EmbeddingService::Infinity, "mount/model", 2048),
        (EmbeddingService::Voyage, "unknown", 1000),
        (EmbeddingService::JinaClip, "ViT", 2048),
    ];
    for (service, model, limit) in params {
        let wire = wire.clone();
        let adapter = HttpEmbeddings::with_transport(service, model, wire.clone());
        let items: Vec<_> = (0..limit + 1).map(|_| EmbedInput::new("a book", None)).collect();
        let all = adapter.embed_batch(&items, EmbeddingMode::Document).await.unwrap();
        assert_eq!(all.len(), items.len());
        let mut requests = wire.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let input = if service == EmbeddingService::JinaClip { "data" } else { "input" };
        assert_eq!(requests[0].1[input].as_array().unwrap().len(), limit);
        assert_eq!(requests[1].1[input].as_array().unwrap().len(), 1);
        if service == EmbeddingService::OpenAi {
            assert_eq!(requests[0].1["dimensions"], 3072);
        }
        requests.clear();
    }
}

#[tokio::test]
async fn openai_and_voyage_embedding_token_budgets_split_before_item_limits() {
    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "text-embedding-3-small", wire.clone());
    let inputs = vec![EmbedInput::new("a".repeat(8192), Some(1)); 40];
    let vectors = adapter.embed_batch(&inputs, EmbeddingMode::Document).await.unwrap();
    assert_eq!(vectors[36], [1.0]);
    assert_eq!(wire.requests().iter().map(|(_, body)| body["input"].as_array().unwrap().len()).collect::<Vec<_>>(), [36, 4]);

    let wire = MockTransport::new(indexed_reversed);
    let adapter = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3-large", wire.clone());
    let inputs = vec![EmbedInput::new("a".repeat(8000), Some(1)); 18];
    let vectors = adapter.embed_batch(&inputs, EmbeddingMode::Query).await.unwrap();
    assert_eq!(vectors[14], [1.0]);
    let requests = wire.requests();
    assert_eq!(requests.iter().map(|(_, body)| body["input"].as_array().unwrap().len()).collect::<Vec<_>>(), [14, 4]);
    assert_eq!(requests[0].1["input_type"], "query");
}

#[tokio::test]
async fn openai_validates_model_width_and_voyage_sends_only_supported_dimensions() {
    let wire = MockTransport::new(indexed_reversed);
    let api = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "text-embedding-ada-002", wire.clone());
    let input = EmbedInput::new("book", Some(1536));
    api.embed(&input, EmbeddingMode::Document).await.unwrap();
    assert!(wire.requests()[0].1.get("dimensions").is_none());
    for model in ["text-embedding-3-small", "text-embedding-ada-002"] {
        let openai = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, model, wire.clone());
        for width in [0, 2048] {
            assert!(matches!(openai.embed(&EmbedInput::new("book", Some(width)), EmbeddingMode::Document).await, Err(SemanticError::Configuration(_))));
        }
    }
    assert_eq!(wire.requests().len(), 1);
    let voyage = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3-large", wire.clone());
    assert_eq!(voyage.embed(&EmbedInput::new("q", Some(256)), EmbeddingMode::Query).await.unwrap().len(), 256);
    voyage.embed(&EmbedInput::new("d", Some(4)), EmbeddingMode::Document).await.unwrap();
    let fixed = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-2", wire.clone());
    fixed.embed(&EmbedInput::new("d", Some(256)), EmbeddingMode::Document).await.unwrap();
    let sent = wire.requests();
    assert_eq!(sent[1].1["output_dimension"], 256);
    assert_eq!(sent[1].1["input_type"], "query");
    assert_eq!(sent[2].1["input_type"], "document");
    assert!(sent[2].1.get("output_dimension").is_none());
    assert!(sent[3].1.get("output_dimension").is_none());
}

#[tokio::test]
async fn cohere_uses_query_mode_and_only_supported_output_sizes() {
    let wire = MockTransport::new(|_, body| {
        let count = body["texts"].as_array().unwrap().len();
        json!({"embeddings": {"float": vec![vec![3,4]; count]}})
    });
    let service = EmbeddingService::Cohere(CohereInput::SearchDocument);
    let source = HttpEmbeddings::with_transport(service, "embed-english-v3.0", wire.clone());
    assert_eq!(source.embed(&EmbedInput::new("text", Some(4)), EmbeddingMode::Document).await.unwrap(), [3.0, 4.0, 0.0, 0.0]);
    let model = HttpEmbeddings::with_transport(service, "embed-v4.0", wire.clone());
    let mut pool = VectorPool::new(false);
    pool.fetch_many(&model, &[EmbedInput::new("q", Some(512)), EmbedInput::new("q", None)]).await.unwrap();
    let v5 = HttpEmbeddings::with_transport(service, "embed-v5.0-fast", wire.clone());
    v5.embed(&EmbedInput::new("query", Some(768)), EmbeddingMode::Query).await.unwrap();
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
        ("duplicate", json!({"data": [{"index": 1, "embedding": [1]}, {"index": 1, "embedding": [2]}]})),
        ("empty", json!({"data": [{"embedding": []}, {"embedding": [1]}]})),
        ("string_component", json!({"data": [{"embedding": ["1"]}, {"embedding": [1]}]})),
        ("invalid_base64", json!({"data": [{"embedding": "%%%?"}, {"embedding": [1]}]})),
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
        assert!(matches!(result, Err(SemanticError::InvalidResponse(_))), "{name}: {result:?}");
    }
    let wire = MockTransport::new(|_, _| json!({"data": [{"embedding": "AACAPwAAAMA="}]}));
    let api = HttpEmbeddings::with_transport(EmbeddingService::OpenAi, "model", wire);
    assert_eq!(api.embed(&EmbedInput::new("a", Some(2)), EmbeddingMode::Document).await.unwrap(), vec![1.0, -2.0]);
}

#[tokio::test]
async fn infinity_separates_modalities_and_caps_image_batches() {
    let wire = MockTransport::new(indexed_reversed);
    let api = HttpEmbeddings::with_transport(EmbeddingService::InfinityClip, "TinyCLIP", wire.clone());
    let mut inputs = vec![EmbedInput::new("portable computer", Some(512))];
    for _ in 0..33 {
        inputs.push(EmbedInput::new(GIF, Some(512)));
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
    let vector = api.embed(&EmbedInput::new(GIF, Some(3)), EmbeddingMode::Document).await.unwrap();
    assert_eq!(vector, [1.0, 0.0, 0.0]);
    let sent = wire.requests();
    assert_eq!(sent[0].0, "post");
    assert_eq!(sent[0].1, json!({"execEndpoint": "/", "data": [{"uri": format!("data:image/gif;base64,{GIF}")}]}));
    let wire = MockTransport::new(|_, _| json!({"header": {"status": {"code": 1, "description": "executor unavailable"}}}));
    let api = HttpEmbeddings::with_transport(EmbeddingService::JinaClip, "model", wire);
    let error = api.embed(&EmbedInput::new("text", None), EmbeddingMode::Query).await.unwrap_err();
    assert!(matches!(error, SemanticError::InvalidResponse(message) if message == "executor unavailable"));
}

#[tokio::test]
async fn image_inputs_decode_valid_wrapped_escaped_and_svg_data() {
    assert!(image_url("https://example.com/bilder/größe.jpg"));
    assert!(image_url("https://bücher.de/cover.jpg"));
    assert!(!image_url("größe.jpg"));
    assert!(!image_url("ein Bild von Bäumen"));
    assert_eq!(image_data_uri("aGVsbG8="), None);

    let wrapped = GIF.as_bytes().chunks(20).map(|part| std::str::from_utf8(part).unwrap()).collect::<Vec<_>>().join("\r\n");
    let escaped = format!("data:image/gif;base64,%52{}", &GIF[1..]);
    for source in [GIF.to_owned(), wrapped, escaped] {
        assert_eq!(image_data_uri(&source).unwrap(), format!("data:image/gif;base64,{GIF}"));
        assert_eq!(&fetch_image(&source).await.unwrap()[..6], b"GIF89a");
    }
    let svg = "data:image/svg+xml;charset=utf-8;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjwvc3ZnPg==";
    assert_eq!(fetch_image(svg).await.unwrap(), b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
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
        assert_eq!(rankings, vec![Ranking { index: chunk_size, score: 0.9 }]);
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
    assert_eq!(wire.requests().iter().map(|(_, body)| body["documents"].as_array().unwrap().len()).collect::<Vec<_>>(), [19, 2]);
}

#[tokio::test]
async fn provider_http_error_keeps_status_retry_header_and_original_body() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/gateway/", server.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let (first, request) = read_request(&stream);
        assert_eq!(first, "POST /gateway/embeddings HTTP/1.1\r\n");
        assert_eq!(serde_json::from_slice::<Value>(&request).unwrap()["input"], "book");
        let body = "{\"message\":\"rate limit exceeded\"}";
        write!(&mut stream, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 2\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    });
    let api = HttpEmbeddings::new(EmbeddingService::Infinity, Some(&endpoint), None, None).unwrap();
    let result = api.embed(&EmbedInput::new("book", Some(1)), EmbeddingMode::Document).await;
    thread.join().unwrap();
    let Err(SemanticError::ProviderHttp(error)) = result else { panic!("unexpected response: {result:?}") };
    assert_eq!(error.status, 429);
    assert_eq!(error.headers["retry-after"], "2");
    assert_eq!(error.body, b"{\"message\":\"rate limit exceeded\"}");
}

fn read_request(stream: &std::net::TcpStream) -> (String, Vec<u8>) {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (first, body)
}

#[tokio::test]
async fn recommendation_hits_fetches_seeds_runs_multisearch_and_hides_embeddings() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        for step in 0..2 {
            let (mut stream, _) = server.accept().unwrap();
            let (first, request) = read_request(&stream);
            let response = if step == 0 {
                assert_eq!(first, "POST /products/_mget HTTP/1.1\r\n");
                let request = serde_json::from_slice::<Value>(&request).unwrap();
                assert_eq!(request["docs"][0]["_id"], "seed");
                json!({"docs": [{"_id": "seed", "_index": "products", "found": true,
                    "_source": {"_embeddings": {"title": {"v": [1, 0]}}}}]})
            } else {
                assert_eq!(first, "POST /_msearch HTTP/1.1\r\n");
                let request = std::str::from_utf8(&request).unwrap();
                let mut lines = request.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
                assert_eq!(lines.next().unwrap()["index"], "products");
                let body = lines.next().unwrap();
                assert_eq!(body["size"], 10);
                assert_eq!(body["knn"][0]["query_vector"], json!([1.0, 0.0]));
                assert_eq!(body["knn"][0]["filter"]["bool"]["filter"][1]["bool"]["must_not"][0]["ids"]["values"], json!(["seed"]));
                json!({"responses": [{"status": 200, "hits": {"hits": [{"_id": "same topic", "_index": "products",
                    "_source": {"title": "Good book", "_embeddings": {"title": {"v": [1, 0]}}}}]}}]})
            }.to_string();
            write!(&mut stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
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
    thread.join().unwrap();
    assert_eq!(hits[0]["_id"], "same topic");
    assert_eq!(hits[0]["_source"], json!({"title": "Good book"}));
    assert_eq!(hits[0]["_score"], json!(1.0 / 61.0));
}
