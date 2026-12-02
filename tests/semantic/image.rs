use std::collections::HashMap;

use serde_json::json;
use sigmie::{
    engine::Engine,
    semantic::{EmbedInput, EmbeddingMode, EmbeddingProvider, FieldKind, ImageSource, SemanticField, VectorField, fetch_image},
};

use super::fakes::{FakeEmbeddings, vector};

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
    use std::io::Write;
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
            let received = crate::loopback::read_request(&mut client);
            assert_eq!(received.line, format!("GET {request} HTTP/1.1"));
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
