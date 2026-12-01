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
    for service in [EmbeddingService::OpenAi, EmbeddingService::Voyage, EmbeddingService::Infinity, EmbeddingService::InfinityClip] {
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

#[tokio::test]
// PHP AiApisTest::test_clip_providers_send_canonical_base64_image_data
// PHP AiApisTest::infinity_sends_local_image_bytes_for_all_embedding_methods
// PHP AiApisTest::infinity_sends_dimensions_for_text_and_image
// PHP AiApisTest::a_null_dimension_is_not_sent_as_zero
// PHP AiApisTest::test_provider_jina_uploads_local_image_bytes
async fn image_adapters_preserve_payload_width_and_local_bytes() {
    use std::time::{SystemTime,UNIX_EPOCH};
    let stamp=SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let path=std::env::temp_dir().join(format!("sigmie-provider-image-{}-{stamp}.gif",std::process::id()));
    std::fs::write(&path,fetch_image(GIF).await.unwrap()).unwrap();
    let path_string=path.to_str().unwrap();
    let uri=format!("data:image/gif;base64,{GIF}");
    let wrapped=format!("{}\n{}",&GIF[..24],&GIF[24..]);
    for service in [EmbeddingService::InfinityClip,EmbeddingService::JinaClip] {
        let wire=MockTransport::new(indexed_reversed);
        let adapter=HttpEmbeddings::with_transport(service,"clip",wire.clone());
        adapter.embed(&EmbedInput::new(path_string,Some(256)),EmbeddingMode::Document).await.unwrap();
        adapter.embed(&EmbedInput::new(wrapped.clone(),Some(256)),EmbeddingMode::Document).await.unwrap();
        adapter.embed_batch(&[
            EmbedInput::new(path_string,Some(128)),
            EmbedInput::new(wrapped.clone(),None),
        ],EmbeddingMode::Query).await.unwrap();
        let requests=wire.requests();
        assert_eq!(requests.len(),4);
        if service==EmbeddingService::InfinityClip {
            assert_eq!(requests[0].1["input"],uri);
            assert_eq!(requests[1].1["input"],uri);
            assert_eq!(requests[2].1["input"],json!([uri]));
            assert_eq!(requests[3].1["input"],json!([uri]));
            assert_eq!(requests[0].1["dimensions"],256);
            assert_eq!(requests[2].1["dimensions"],128);
            assert!(requests[3].1.get("dimensions").is_none());
        } else {
            assert_eq!(requests[0].1["data"],json!([{"blob":GIF}]));
            assert_eq!(requests[1].1["data"],json!([{"uri":uri}]));
            assert_eq!(requests[2].1["data"],json!([{"blob":GIF}]));
        }
    }
    std::fs::remove_file(path).unwrap();

    let wire=MockTransport::new(indexed_reversed);
    let adapter=HttpEmbeddings::with_transport(EmbeddingService::Infinity,"model",wire.clone());
    adapter.embed(&EmbedInput::new("text",Some(256)),EmbeddingMode::Document).await.unwrap();
    adapter.embed_batch(&[EmbedInput::new("text",None)],EmbeddingMode::Query).await.unwrap();
    assert_eq!(wire.requests()[0].1["dimensions"],256);
    assert!(wire.requests()[1].1.get("dimensions").is_none());
}

#[tokio::test]
// PHP AiApisTest::self_hosted_adapters_preserve_the_base_url_path
// PHP AiApisTest::test_provider_malformed_json_raises_decode_error
// PHP AiApisTest::test_provider_rate_limit_errors_preserve_the_provider_response
async fn native_http_adapters_preserve_mount_path_and_failure_details() {
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let base=format!("http://{}/gateway/models/",listener.local_addr().unwrap());
    let thread=std::thread::spawn(move || {
        let mut requests=vec![];
        for (status,headers,body) in [
            ("200 OK","",r#"{"data":[{"index":0,"embedding":[1,0]}]}"#),
            ("200 OK","",r#"{"results":"#),
            ("429 Too Many Requests","Retry-After: 2\r\n","service is busy"),
        ] {
            let (mut socket,_)=listener.accept().unwrap();
            let (line,body_written)=read_request(&socket);
            requests.push((line,serde_json::from_slice::<Value>(&body_written).unwrap()));
            write!(socket,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        requests
    });
    let embeddings=HttpEmbeddings::new(EmbeddingService::Infinity,Some(&base),Some("local"),None).unwrap();
    assert_eq!(embeddings.embed(&EmbedInput::new("first",None),EmbeddingMode::Query).await.unwrap(),vec![1.,0.]);
    let reranker=HttpReranker::new(RerankService::Infinity,Some(&base),Some("local"),None).unwrap();
    let docs=["book".to_owned()];
    let malformed=reranker.rerank(&docs,"book",Some(1)).await.unwrap_err();
    assert!(matches!(malformed,SemanticError::Transport(error) if error.is_decode()));
    let limited=reranker.rerank(&docs,"book",Some(1)).await.unwrap_err();
    let SemanticError::ProviderHttp(limited)=limited else { panic!("{limited:?}") };
    assert_eq!(limited.status.as_u16(),429);
    assert_eq!(limited.headers["retry-after"],"2");
    assert_eq!(limited.body,b"service is busy");
    let requests=thread.join().unwrap();
    assert_eq!(requests[0].0,"POST /gateway/models/embeddings HTTP/1.1\r\n");
    assert_eq!(requests[1].0,"POST /gateway/models/rerank HTTP/1.1\r\n");
    assert_eq!(requests[1].1["documents"],json!(["book"]));
}

#[tokio::test]
// PHP AiApisTest::test_provider_missing_rerank_results_are_rejected
// PHP AiApisTest::test_provider_rerank_rejects_indices_outside_the_input
// PHP AiApisTest::test_api_response_rejects_a_non_numeric_rerank_score
// PHP AiApisTest::test_api_response_requires_a_json_object
async fn malformed_provider_shapes_fail_at_the_adapter_boundary() {
    let good=MockTransport::new(|_,_|json!({"results":[]}));
    let reranker=HttpReranker::with_transport(RerankService::Infinity,"model",good);
    assert!(reranker.rerank(&["book".into()],"book",None).await.unwrap().is_empty());
    let cases: [fn(&str,&Value)->Value;4]=[
        |_,_|json!({"detail":"Reranker unavailable"}),
        |_,_|json!({"results":[{"index":2,"relevance_score":0.9}]}),
        |_,_|json!({"results":[{"index":0,"relevance_score":"invalid"}]}),
        |_,_|json!([]),
    ];
    for respond in cases {
        let reranker=HttpReranker::with_transport(RerankService::Infinity,"model",MockTransport::new(respond));
        assert!(matches!(reranker.rerank(&["book".into()],"book",None).await,
            Err(SemanticError::InvalidResponse(_))));
    }
}

#[tokio::test]
// PHP AiApisTest::test_batch_dimensions_match_the_fake_request
// PHP AiApisTest::test_provider_batch_requests_respect_adapter_limits"Cohere"
// PHP AiApisTest::test_provider_cohere_omits_dimensions_outside_model_options
// PHP AiApisTest::cohere_embed_reads_the_embeddings_float_vector
// PHP AiApisTest::cohere_v4_requests_output_dimension_on_single_and_promise
// PHP AiApisTest::test_classification_accepts_fixed_width_embeddings
async fn provider_widths_and_cohere_limits_survive_native_batching() {
    let wire=MockTransport::new(|_,body|{
        let count=body["texts"].as_array().unwrap().len();
        let width=body["output_dimension"].as_u64().unwrap_or(2) as usize;
        json!({"embeddings":{"float":vec![vec![1.;width];count]}})
    });
    let cohere=HttpEmbeddings::with_transport(EmbeddingService::Cohere(CohereInput::SearchDocument),"embed-v4.0",wire.clone());
    let result=cohere.embed_batch(&vec![EmbedInput::new("guide",Some(256));97],EmbeddingMode::Document).await.unwrap();
    assert_eq!(result.len(),97);
    assert_eq!(result[96].len(),256);
    let response=cohere.embed(&EmbedInput::new("guide",Some(5)),EmbeddingMode::Document).await.unwrap();
    assert_eq!(response,[1.,1.,0.,0.,0.]);
    let response=cohere.embed(&EmbedInput::new("guide",Some(256)),EmbeddingMode::Query).await.unwrap();
    assert_eq!(response.len(),256);
    let reqs=wire.requests();
    assert_eq!(reqs.iter().map(|(_,body)|body["texts"].as_array().unwrap().len()).collect::<Vec<_>>(),[96,1,1,1]);
    assert_eq!(reqs[0].1["output_dimension"],256);
    assert!(reqs[2].1.get("output_dimension").is_none());
    assert_eq!(reqs[3].1["output_dimension"],256);
    assert_eq!(reqs[3].1["input_type"],"search_query");

    let wire=MockTransport::new(|_,_|json!({"data":[{"index":0,"embedding":vec![1.;1536]}]}));
    let ada=HttpEmbeddings::with_transport(EmbeddingService::OpenAi,"text-embedding-ada-002",wire.clone());
    let mut classification=Classification::default();
    let result=classification.examples([Example::new("pet","cat")]).input("kitten").classify(&ada).await.unwrap();
    assert_eq!(result.score("pet"),Some(1.));
    assert!(wire.requests().iter().all(|(_,body)|body.get("dimensions").is_none()));
}

#[tokio::test]
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"OpenAI"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Voyage"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Infinity"
// PHP AiApisTest::test_provider_decodes_packed_float_embeddings"Infinity CLIP"
async fn packed_float_embeddings_are_decoded_in_native_adapter_outputs() {
    for service in [EmbeddingService::OpenAi,EmbeddingService::Voyage,EmbeddingService::Infinity,EmbeddingService::InfinityClip] {
        let wire=MockTransport::new(|_,_|json!({"data":[{"index":0,"embedding":"AACAPwAAAMA="}]}));
        let adapter=HttpEmbeddings::with_transport(service,"model",wire);
        let vectors=adapter.embed_batch(&[EmbedInput::new("book",Some(2))],EmbeddingMode::Document).await.unwrap();
        assert_eq!(vectors,[vec![1.,-2.]]);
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
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint=format!("http://{}",listener.local_addr().unwrap());
    let thread=std::thread::spawn(move || {
        for _ in 0..9 {
            let (mut socket,_)=listener.accept().unwrap();
            let _=read_request(&socket);
            write!(socket,"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 19\r\nConnection: close\r\n\r\nService unavailable").unwrap();
        }
    });
    let assert_response=|error| {
        let SemanticError::ProviderHttp(error)=error else{panic!("{error:?}")};
        assert_eq!(error.status.as_u16(),503);
        assert_eq!(error.body,b"Service unavailable");
    };
    for service in [EmbeddingService::OpenAi,EmbeddingService::Voyage,
        EmbeddingService::Cohere(CohereInput::SearchDocument),EmbeddingService::Infinity,
        EmbeddingService::InfinityClip,EmbeddingService::JinaClip] {
        let adapter=HttpEmbeddings::new(service,Some(&endpoint),None,None).unwrap();
        assert_response(adapter.embed(&EmbedInput::new("book",None),EmbeddingMode::Document).await.unwrap_err());
    }
    for service in [RerankService::Voyage,RerankService::Cohere,RerankService::Infinity] {
        let adapter=HttpReranker::new(service,Some(&endpoint),None,None).unwrap();
        assert_response(adapter.rerank(&["book".into()],"book",None).await.unwrap_err());
    }
    thread.join().unwrap();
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
    let documents=vec![
        None,Some(json!({"_id":"a","_source":{"title":"First book","authors":["Alice","Bob"]}})),None,
        Some(json!({"_id":"b","_source":{"title":"Second book","authors":["Arthur"]}})),
    ].into_iter().flatten().collect::<Vec<_>>();
    let plan=Rerank{query:Some("book".into()),top_k:2,..Default::default()};
    for service in [RerankService::Cohere,RerankService::Voyage,RerankService::Infinity] {
        let wire=MockTransport::new(|path,_|{
            json!({ (if path=="/v1/rerank" {"data"} else {"results"}):[{"index":1,"relevance_score":0.9}] })
        });
        let adapter=HttpReranker::with_transport(service,"model",wire.clone());
        let rank=plan.run(&documents,&adapter).await.unwrap();
        assert_eq!(rank[0]["_id"],"b");
        let reqs=wire.requests();
        let docs=reqs[0].1["documents"].as_array().unwrap();
        assert_eq!(docs.len(),2);
        let first=docs[0].as_str().unwrap();
        assert!(first.contains("First book") && first.contains("Alice") && first.contains("Bob"));
        let second=docs[1].as_str().unwrap();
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
    let bad=MockTransport::new(indexed_reversed);
    for (model,dims,batch) in [("text-embedding-3-small",1537,false),("text-embedding-ada-002",32,true),("text-embedding-3-large",0,false)] {
        let adapter=HttpEmbeddings::with_transport(EmbeddingService::OpenAi,model,bad.clone());
        let input=EmbedInput::new("book",Some(dims));
        let result=if batch {adapter.embed_batch(&[input],EmbeddingMode::Document).await}
            else {adapter.embed(&input,EmbeddingMode::Document).await.map(|vector|vec![vector])};
        assert!(matches!(result,Err(SemanticError::Configuration(_))));
    }
    assert!(bad.requests().is_empty());

    let wire=MockTransport::new(|_,body|{
        let inputs=body["input"].as_array().unwrap().len();
        let width=body["dimensions"].as_u64().unwrap() as usize;
        json!({"data":vec![json!({"embedding":vec![1.0;width]}); inputs]})
    });
    let large=HttpEmbeddings::with_transport(EmbeddingService::OpenAi,"text-embedding-3-large",wire);
    let vectors=large.embed_batch(&[EmbedInput::new("pear",None),EmbedInput::new("apple",Some(8))],
        EmbeddingMode::Document).await.unwrap();
    assert_eq!(vectors.iter().map(Vec::len).collect::<Vec<_>>(),[3072,8]);

    let cohere=MockTransport::new(|_,_|json!({"embeddings":{"float":[vec![0.01;1024]]}}));
    let voyage=MockTransport::new(|_,_|json!({"data":[{"embedding":vec![0.01;512]}]}));
    for (adapter,width) in [
        (HttpEmbeddings::with_transport(EmbeddingService::Cohere(CohereInput::SearchQuery),
            "embed-english-v3.0",cohere),1024),
        (HttpEmbeddings::with_transport(EmbeddingService::Voyage,"voyage-3-lite",voyage),512),
    ] {
        let vectors=adapter.embed_batch(&[EmbedInput::new("東京",None)],EmbeddingMode::Document).await.unwrap();
        assert_eq!(vectors[0].len(),width);
        let vector=adapter.embed(&EmbedInput::new("東京",Some(0)),EmbeddingMode::Query).await.unwrap();
        assert_eq!(vector.len(),width);
    }
}

#[tokio::test]
async fn voyage_vector_pool_requests_query_mode_for_single_and_batch_fetches() {
    let transport = MockTransport::new(indexed_reversed);
    let provider = HttpEmbeddings::with_transport(EmbeddingService::Voyage, "voyage-3", transport.clone());
    let mut pool = VectorPool::default();
    pool.fetch_many(&provider, &[EmbedInput::new("book",Some(1))]).await.unwrap();
    pool.fetch(&provider, EmbedInput::new("another",Some(1))).await.unwrap();
    provider.embed(&EmbedInput::new("document",None),EmbeddingMode::Document).await.unwrap();
    assert_eq!(transport.requests().iter().map(|(_,body)|body["input_type"].clone()).collect::<Vec<_>>(),
        [json!("query"),json!("query"),json!("document")]);
}
