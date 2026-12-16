use std::collections::HashMap;

use serde_json::json;
use sigmie::{
    engine::Engine,
    semantic::{
        EmbedInput, EmbeddingMode, EmbeddingProvider, EmbeddingValue, FieldKind, ImageInput, SemanticField,
        VectorField, fetch_image,
    },
};

use super::fakes::{FakeEmbeddings, vector};

// A 7x5 image with alpha, encoded by PHP GD's imageavif().
const AVIF_WITH_ALPHA: &str = concat!(
    "AAAAIGZ0eXBhdmlmAAAAAGF2aWZtaWYxbWlhZk1BMUIAAAGGbWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAcGljdAAAAAAAAAAA",
    "AAAAAAAAAAAOcGl0bQAAAAAAAQAAACxpbG9jAAAAAEQAAAIAAQAAAAEAAAHUAAAAOgACAAAAAQAAAa4AAAAmAAAAQmlpbmYA",
    "AAAAAAIAAAAaaW5mZQIAAAAAAQAAYXYwMUNvbG9yAAAAABppbmZlAgAAAAACAABhdjAxQWxwaGEAAAAAGmlyZWYAAAAAAAAA",
    "DmF1eGwAAgABAAEAAADDaXBycAAAAJ1pcGNvAAAAFGlzcGUAAAAAAAAABwAAAAUAAAAQcGl4aQAAAAADCAgIAAAADGF2MUOB",
    "AAwAAAAAE2NvbHJuY2x4AAEADQABgAAAAA5waXhpAAAAAAEIAAAADGF2MUOBABwAAAAAOGF1eEMAAAAAdXJuOm1wZWc6bXBl",
    "Z0I6Y2ljcDpzeXN0ZW1zOmF1eGlsaWFyeTphbHBoYQAAAAAeaXBtYQAAAAAAAAACAAEEAQKDBAACBAEFhgcAAABobWRhdBIA",
    "CgUYCLRhUDIbFYAUUQDtnLcOEGZTlws6c3mG45HTFnP20oJcEgAKCBgItGiAhoDCMiwVh4eGZUKKKL5QAAAASFcTQZ20I8e8",
    "IAf///fdT0rKRV5hmHqKuu/u/yZTYA==",
);
const GD2: &[u8] = b"gd2\0\0\x02\0\x01\0\x01\0\x40\0\x03\0\x01\0\x01\x01\xff\xff\xff\xff\0\xff\xff\xff";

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
        Field::container("items", "nested", Properties::new([Field::new("thumbnail", "image")])),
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
        let stamps = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let index = format!("sigmie-provider-images-{}-{stamps}", std::process::id());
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
                Document::new(
                    json!({"title":"Royal crown queen","photo":queen,"description":"chess royal monarch",
                    "in_stock":false,"price":199.99}),
                )
                .with_id("queen"),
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
        assert!(name.starts_with("m") && name.contains("_efc") && name.contains("_dims32_cosine_concat"));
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
            (SemanticInput::image(pirate).unwrap(), "photo", Some("pirate")),
            (
                SemanticInput::Text("pirates adventure sailing".into()),
                "photo",
                Some("pirate"),
            ),
            (SemanticInput::Text("fast car racing".into()), "title", Some("car")),
            (SemanticInput::image(pirate).unwrap(), "items.thumbnail", Some("pirate")),
            (SemanticInput::image(pirate).unwrap(), "raw_photo", None),
            (SemanticInput::image(pirate).unwrap(), "gallery", Some("pirate")),
            (SemanticInput::Text("royal chess".into()), "photo", Some("queen")),
        ];
        let direct = search_clips
            .embed(
                &EmbedInput::image(ImageInput::parse(pirate).unwrap(), Some(32)),
                EmbeddingMode::Query,
            )
            .await
            .unwrap();
        queries.push((SemanticInput::Vector(direct), "photo", Some("pirate")));
        let mut results = vec![];
        for (input, field, expected) in queries {
            let mut query = SemanticQuery::new(input);
            query.fields = Some(vec![field.into()]);
            let plan = vectors
                .make_request(&request, &fields, &[query], &apis, &mut HashMap::new(), false)
                .await
                .unwrap();
            let response = client.search(&index, &plan).await.unwrap();
            results.push((
                field,
                response.raw()["hits"]["hits"][0]["_id"].as_str().map(str::to_owned),
                expected,
            ));
        }
        let mut multimodal = SemanticQuery::new(SemanticInput::Text("sailing pirates treasure".into()));
        multimodal.fields = Some(vec![
            "photo".into(),
            "title".into(),
            "description".into(),
            "searchable".into(),
        ]);
        let body = vectors
            .make_request(&request, &fields, &[multimodal], &apis, &mut HashMap::new(), false)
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
            .make_request(&request, &fields, &[product], &apis, &mut HashMap::new(), false)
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
            .all(|item| item.text().is_some())
    );
    let docs = clips.calls.lock().unwrap();
    assert!(docs.iter().all(|call| call.mode == EmbeddingMode::Document));
    assert!(
        docs.iter()
            .flat_map(|call| &call.inputs)
            .any(|item| matches!(&item.value, EmbeddingValue::Image(image) if image.url() == Some(sports)))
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
    assert_eq!(image::load_from_memory(&thumb).unwrap().dimensions(), (224, 112));
    let payload = general_purpose::STANDARD.encode(&data);
    let model = FakeEmbeddings::new(32, 8, true);
    for header in [
        "",
        "data:image/png;base64,",
        "data:image/PNG;base64,",
        "data:image/png;charset=utf-8;base64,",
    ] {
        let image = ImageInput::parse(&format!("{header}{payload}")).unwrap();
        assert_eq!(image.fetch().await.unwrap(), data);
        let input = EmbedInput::image(image, Some(32));
        assert_eq!(
            model.embed(&input, EmbeddingMode::Document).await.unwrap(),
            vector("data image", 32)
        );
    }
}

#[tokio::test]
async fn image_source_classification_matches_php_fileinfo() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sigmie::semantic::{image_data_uri, image_url};

    // PHP 8.5.10 ImageHelper::isUrl and base64ImageUri.
    for (url, expected) in [
        ("https://example.com/a\u{a0}b.jpg", true),
        ("https://foo_bar.test/a", false),
        ("https://-foo.test/a", false),
        ("https:///example.com", false),
        ("file:///tmp/photo.bmp", false),
        ("mailto:user@example.com", false),
        ("ftp://example.com/photo.bmp", false),
    ] {
        assert_eq!(image_url(url), expected, "{url}");
    }

    for (bytes, mime) in [
        (&b"GIF8"[..], Some("image/gif")),
        (b"BM", None),
        (b"\x89PNG\r\n\x1a\n", None),
        (b"\xff\xd8\xff", None),
        (b"<svg:svg/>", Some("image/svg+xml")),
        (b"  <svg/>", None),
        (b"<!-- logo --><svg/>", None),
        (b"<?xml version=\"1.0\"?><root><svg/></root>", Some("image/svg+xml")),
        (b"P6\n2 1\n255\nABCDEF", Some("image/x-portable-pixmap")),
        (b"P7\nWIDTH 2", Some("image/x-portable-arbitrarymap")),
        (b"\xff\x0aABCDEF", Some("image/jxl")),
        (b"DDS \0\0\0\0", None),
        (b"\0\0\x04\x08\0\0\0\0\0\0\0\0", None),
    ] {
        let payload = STANDARD.encode(bytes);
        let expected = mime.map(|mime| format!("data:{mime};base64,{payload}"));
        assert_eq!(image_data_uri(&payload), expected, "{bytes:?}");
        assert_eq!(fetch_image(&payload).await.ok().as_deref(), mime.map(|_| bytes));
    }

    let noncanonical = "DATA:IMAGE/PNG;name=pixel;BASE64,%520lG%0BODlhYR==";
    assert_eq!(
        image_data_uri(noncanonical).as_deref(),
        Some("DATA:IMAGE/PNG;name=pixel;BASE64,R0lGODlhYR==")
    );
    assert_eq!(fetch_image(noncanonical).await.unwrap(), b"GIF89aa");
    assert_eq!(fetch_image("R0lGODlhYR").await.unwrap(), b"GIF89aa");
    assert_eq!(image_data_uri("R0lGODlhYQ="), None);
}

#[test]
fn image_resize_matches_php_dimensions_area_filter_and_decoder_set() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage, load_from_memory};
    use sigmie::semantic::{SemanticError, resize_image};
    use std::io::Cursor;

    // PHP 8.5.10 GD 2.3.3: 22 * (30 / 44) truncates to 14.
    let source = DynamicImage::ImageRgb8(RgbImage::from_pixel(44, 22, Rgb([120, 60, 30])));
    for format in [
        ImageFormat::Bmp,
        ImageFormat::Gif,
        ImageFormat::Png,
        ImageFormat::WebP,
        ImageFormat::Jpeg,
    ] {
        let mut bytes = Cursor::new(Vec::new());
        source.write_to(&mut bytes, format).unwrap();
        let jpeg = resize_image(bytes.get_ref(), 30).unwrap();
        assert_eq!(
            load_from_memory(&jpeg).unwrap().to_rgb8().dimensions(),
            (30, 14),
            "{format:?}"
        );
        let jpeg = resize_image(bytes.get_ref(), 100).unwrap();
        assert_eq!(
            load_from_memory(&jpeg).unwrap().to_rgb8().dimensions(),
            (44, 22),
            "{format:?}"
        );
    }
    for format in [ImageFormat::Ico, ImageFormat::Tiff] {
        let mut bytes = Cursor::new(Vec::new());
        source.write_to(&mut bytes, format).unwrap();
        assert!(
            matches!(resize_image(bytes.get_ref(), 30), Err(SemanticError::Image(_))),
            "{format:?}"
        );
    }
    // GD accepts this with imagecreatefromstring, while fileinfo reports application/octet-stream.
    let wbmp = STANDARD.decode("AAAECAAAAAAAAAAA").unwrap();
    let jpeg = resize_image(&wbmp, 224).unwrap();
    let decoded = load_from_memory(&jpeg).unwrap().to_rgb8();
    assert_eq!(decoded.dimensions(), (4, 8));
    assert_eq!(decoded.get_pixel(0, 0).0, [0; 3]);
    assert!(matches!(resize_image(&wbmp[..11], 224), Err(SemanticError::Image(_))));

    // GD averages 2.5 source pixels per output pixel. Two transparent end pixels become white.
    let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAUAAAABCAYAAAAW/mTzAAAACXBIWXMAAA7EAAAOxAGVKw4bAAAAF0lEQVQImWP4//8/AwMDw38Y/v//PwMAXLgI+FzQv8AAAAAASUVORK5CYII=").unwrap();
    let jpeg = resize_image(&png, 2).unwrap();
    let decoded = load_from_memory(&jpeg).unwrap().to_rgb8();
    assert_eq!(decoded.dimensions(), (2, 1));
    assert!(
        decoded
            .pixels()
            .all(|pixel| pixel.0.into_iter().all(|value| value.abs_diff(102) <= 2))
    );
    let luma_table = [0xff, 0xdb, 0x00, 0x43, 0x00, 13, 9, 10, 11];
    assert!(jpeg.windows(luma_table.len()).any(|window| window == luma_table));
}

#[test]
fn animated_image_resize_matches_php_frame_and_format_handling() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sigmie::semantic::{SemanticError, image_data_uri, resize_image};

    // GD uses the 40x40 GIF frame at (10, 15) and ignores the 100x80 logical screen.
    let gif =
        "R0lGODlhZABQAPAAAP8AAAAAACH5BAAAAAAALAoADwAoACgAAAInhI+py+0Po5y02ouz3rz7D4biSJbmiabqyrbuC8fyTNf2jef6ziMFADs=";
    let jpeg = resize_image(&STANDARD.decode(gif).unwrap(), 224).unwrap();
    let pixels = image::load_from_memory(&jpeg).unwrap().to_rgb8();
    assert_eq!(pixels.dimensions(), (40, 40));
    assert!(
        pixels
            .pixels()
            .all(|pixel| pixel[0] > 240 && pixel[1] < 15 && pixel[2] < 15)
    );

    // fileinfo detects animated WebP, but GD refuses to decode it.
    let webp = concat!(
        "UklGRsAAAABXRUJQVlA4WAoAAAACAAAABwAABwAAQU5JTQYAAAD/////AABBTk1GSAAAAAAAAAAAAAcAAAcAAPQBAAJWUDggMAAA",
        "ANABAJ0BKggACAACADQloAJ0ugH4AAOwAP7wxAv/ILlhdcjX/yA/5Af8gP/48gAAAEFOTUZEAAAAAAAAAAAABwAABwAA9AEAAFZQ",
        "OCAsAAAAlAEAnQEqCAAIAAAANCWgAnS6AAOYAP75k2//kB//kB//kB//ID/iF3sgMAA="
    );
    assert_eq!(image_data_uri(webp), Some(format!("data:image/webp;base64,{webp}")));
    assert!(matches!(
        resize_image(&STANDARD.decode(webp).unwrap(), 224),
        Err(SemanticError::Image(_))
    ));
}

#[tokio::test]
async fn avif_forwarding_and_resize_follow_the_selected_backend() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use image::GenericImageView;
    use sigmie::semantic::{SemanticError, image_data_uri, process_image, resize_image};

    let avif = STANDARD.decode(AVIF_WITH_ALPHA).unwrap();
    assert_eq!(
        image_data_uri(AVIF_WITH_ALPHA).unwrap(),
        format!("data:image/avif;base64,{AVIF_WITH_ALPHA}")
    );
    assert_eq!(fetch_image(AVIF_WITH_ALPHA).await.unwrap(), avif);
    let processed = process_image(AVIF_WITH_ALPHA, 4).await;
    if cfg!(feature = "php-gd") {
        let processed = processed.unwrap();
        let jpeg = STANDARD.decode(&processed).unwrap();
        assert_eq!(image::load_from_memory(&jpeg).unwrap().dimensions(), (4, 2));
        let mut compatible = avif.clone();
        compatible[8..12].copy_from_slice(b"mif1");
        let encoded = STANDARD.encode(&compatible);
        assert_eq!(process_image(&encoded, 4).await.unwrap(), processed);
    } else {
        assert!(matches!(processed, Err(SemanticError::Image(_))));
    }

    for rejected in [GD2, &avif[..32]] {
        assert!(matches!(resize_image(rejected, 4), Err(SemanticError::Image(_))));
    }
}

#[cfg(feature = "php-gd")]
#[test]
fn gd_resize_checks_the_pixel_limit_before_decoding() {
    use sigmie::semantic::{SemanticError, resize_image};

    // A BMP header with 8192 x 4097 pixels and no pixel data.
    let mut bmp = [0; 54];
    bmp[..2].copy_from_slice(b"BM");
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&8192u32.to_le_bytes());
    bmp[22..26].copy_from_slice(&4097u32.to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    assert!(matches!(
        resize_image(&bmp, 224),
        Err(SemanticError::Image(message)) if message == "Image exceeds the GD pixel limit."
    ));
}

#[cfg(feature = "php-gd")]
#[tokio::test]
#[ignore = "requires PHP CLI with the reference ImageHelper and matching system GD codecs"]
async fn gd_jpeg_and_retry_boundary_match_php_byte_for_byte() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use image::{DynamicImage, GrayImage, ImageFormat, Luma, Rgba, RgbaImage};
    use sigmie::semantic::{SemanticError, process_image, resize_image};
    use std::io::Cursor;

    let avif = STANDARD.decode(AVIF_WITH_ALPHA).unwrap();
    for limit in [4, 7] {
        assert_eq!(
            resize_image(&avif, limit).unwrap(),
            php_image(&avif, limit, false).unwrap()
        );
        assert_eq!(
            process_image(AVIF_WITH_ALPHA, limit).await.unwrap().as_bytes(),
            php_image(&avif, limit, true).unwrap()
        );
    }

    let image = DynamicImage::ImageRgba8(RgbaImage::from_fn(44, 22, |x, y| {
        Rgba([(x * 5) as u8, (y * 11) as u8, (x * 3 + y * 5) as u8, (x * y) as u8])
    }));
    let rgb = image.to_rgb8();
    for format in [
        ImageFormat::Bmp,
        ImageFormat::Gif,
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::WebP,
    ] {
        let mut input = Cursor::new(Vec::new());
        if matches!(format, ImageFormat::Bmp | ImageFormat::Jpeg) {
            rgb.write_to(&mut input, format).unwrap();
        } else {
            image.write_to(&mut input, format).unwrap();
        }
        let input = input.get_ref();
        let expected = php_image(input, 30, false).unwrap_or_else(|| panic!("PHP rejected {format:?}"));
        let actual = resize_image(input, 30).unwrap_or_else(|error| panic!("Rust rejected {format:?}: {error}"));
        assert_eq!(actual, expected, "{format:?}");
    }
    let wbmp = STANDARD.decode("AAAECAAAAAAAAAAA").unwrap();
    assert_eq!(resize_image(&wbmp, 224).unwrap(), php_image(&wbmp, 224, false).unwrap());

    for rejected in [GD2, &avif[..32], &wbmp[..11], b"\x89PNG\r\n\x1a\nIHDR"] {
        assert!(php_image(rejected, 224, false).is_none());
        assert!(matches!(resize_image(rejected, 224), Err(SemanticError::Image(_))));
    }

    for (mut seed, full_length, output_width) in [(119u32, 100_000, 400), (9, 100_004, 128)] {
        let pixels = GrayImage::from_fn(400, 393, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            Luma([(seed >> 24) as u8])
        });
        let mut input = Cursor::new(Vec::new());
        pixels.write_to(&mut input, ImageFormat::Png).unwrap();
        let input = input.get_ref();
        let php_full = php_image(input, 400, false).unwrap();
        assert_eq!(STANDARD.encode(&php_full).len(), full_length);
        assert!(
            resize_image(input, 400).unwrap() == php_full,
            "full JPEG differs at {full_length}"
        );
        let php_processed = php_image(input, 400, true).unwrap();
        let rust_processed = process_image(&STANDARD.encode(input), 400).await.unwrap();
        assert!(
            rust_processed.as_bytes() == php_processed,
            "processed JPEG differs at {full_length}"
        );
        let jpeg = STANDARD.decode(rust_processed).unwrap();
        assert_eq!(image::load_from_memory(&jpeg).unwrap().width(), output_width);
    }
}

#[cfg(feature = "php-gd")]
fn php_image(bytes: &[u8], limit: u32, process: bool) -> Option<Vec<u8>> {
    use std::{
        io::Write as _,
        path::PathBuf,
        process::{Command, Stdio},
    };

    let reference = std::env::var_os("SIGMIE_PHP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../sigmie"));
    let mut child = Command::new("php")
        .args([
            "-r",
            r#"
                require $argv[1];
                $bytes = stream_get_contents(STDIN);
                $limit = (int) $argv[2];
                try {
                    echo $argv[3] === 'process'
                        ? Sigmie\Helpers\ImageHelper::processImageForEmbedding(base64_encode($bytes), $limit)
                        : Sigmie\Helpers\ImageHelper::resizeImage($bytes, $limit);
                } catch (Exception $error) {
                    fwrite(STDERR, $error->getMessage());
                    exit(2);
                }
            "#,
            "--",
        ])
        .arg(reference.join("src/Helpers/ImageHelper.php"))
        .arg(limit.to_string())
        .arg(if process { "process" } else { "resize" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    match output.status.code() {
        Some(0) => Some(output.stdout),
        Some(2) if output.stderr == b"Failed to create image from content" => None,
        _ => panic!("PHP ImageHelper failed: {}", String::from_utf8_lossy(&output.stderr)),
    }
}

#[tokio::test]
async fn image_processing_retries_at_128_when_base64_exceeds_php_limit() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use image::{DynamicImage, GrayImage, ImageFormat, Luma, load_from_memory};
    use sigmie::semantic::{process_image, resize_image};
    use std::io::Cursor;

    let mut random = 1u32;
    let pixels = GrayImage::from_fn(512, 512, |_, _| {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        Luma([(random >> 24) as u8])
    });
    let mut png = Cursor::new(Vec::new());
    DynamicImage::ImageLuma8(pixels)
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    let original = resize_image(png.get_ref(), 512).unwrap();
    assert!(STANDARD.encode(original).len() > 100_000);
    let processed = process_image(&STANDARD.encode(png.get_ref()), 512).await.unwrap();
    let jpeg = STANDARD.decode(&processed).unwrap();
    assert_eq!(load_from_memory(&jpeg).unwrap().to_rgb8().dimensions(), (128, 128));
    assert!(processed.len() <= 100_000);
}

#[tokio::test]
async fn string_image_helpers_reject_local_paths_and_file_urls() {
    use sigmie::semantic::process_image;
    use std::time::{SystemTime, UNIX_EPOCH};

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("sigmie-untrusted-image-{}-{stamp}.gif", std::process::id()));
    let gif = fetch_image("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
        .await
        .unwrap();
    std::fs::write(&path, gif).unwrap();
    let path_string = path.to_str().unwrap();
    let file_url = format!("file://{path_string}");
    let file_localhost = format!("file://localhost{path_string}");
    let mut results = Vec::new();
    for input in [path_string, &file_url, &file_localhost] {
        results.push((
            fetch_image(input).await.is_err(),
            process_image(input, 16).await.is_err(),
        ));
    }
    std::fs::remove_file(path).unwrap();
    assert_eq!(results, [(true, true); 3]);
}

#[tokio::test]
// PHP ImageSearchTest::local_image_path
// PHP ImageSearchTest::error_handling_for_invalid_image_sources
// PHP ImageSearchCorrectnessTest::a_file_finfo_cannot_read_is_not_an_image
async fn supported_image_sources_reject_invalid_local_content() {
    use base64::{Engine as _, engine::general_purpose};
    use sigmie::semantic::SemanticError;
    use std::time::{SystemTime, UNIX_EPOCH};

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("sigmie-native-image-{}-{stamp}.gif", std::process::id()));
    let gif = general_purpose::STANDARD
        .decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
        .unwrap();
    std::fs::write(&path, &gif).unwrap();
    let trusted = ImageInput::from_trusted_path(&path).await.unwrap();
    let supplied = ImageInput::from_bytes(gif.clone()).unwrap();
    assert_eq!(trusted, supplied);
    let provider = FakeEmbeddings::new(32, 8, true);
    let stored = provider
        .embed(&EmbedInput::image(trusted.clone(), Some(32)), EmbeddingMode::Document)
        .await
        .unwrap();
    assert_eq!(stored, vector("data image", 32));
    std::fs::write(&path, "not an image").unwrap();
    assert!(matches!(
        ImageInput::from_trusted_path(&path).await,
        Err(SemanticError::Image(_))
    ));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(trusted.fetch().await.unwrap(), gif);
    assert!(!trusted.process(16).await.unwrap().is_empty());
    assert!(matches!(
        ImageInput::from_trusted_path(path).await,
        Err(SemanticError::Image(_))
    ));
    assert!(matches!(
        ImageInput::from_bytes(b"not an image".to_vec()),
        Err(SemanticError::Image(_))
    ));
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

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("sigmie-provider-tls-{}-{stamp}", std::process::id()));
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
        Some(
            ImageInput::parse(&format!("https://{addr}/photo.jpg"))
                .unwrap()
                .fetch_trusted()
                .await,
        )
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
    assert!(ImageInput::parse(&"not-base64!".repeat(20)).is_err());
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let gif = b"GIF89a";
        for (request, status, content_type, bytes) in [
            ("/missing", "404 Not Found", "text/html", &b"html"[..]),
            ("/html", "200 OK", "image/png", &b"html"[..]),
            ("/pixel.jpg", "200 OK", "text/plain", &gif[..]),
        ] {
            let (mut client, _) = socket.accept().unwrap();
            let received = crate::loopback::read_request(&mut client);
            assert_eq!(received.line, format!("GET {request} HTTP/1.1"));
            assert!(
                received
                    .headers
                    .iter()
                    .any(|header| header.eq_ignore_ascii_case("user-agent: Sigmie/1.0\r\n"))
            );
            write!(
                client,
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )
            .unwrap();
            client.write_all(bytes).unwrap();
        }
    });
    // Untrusted fetch_image blocks loopback / private SSRF targets.
    let blocked = fetch_image(&format!("http://{address}/pixel.jpg")).await.unwrap_err();
    assert!(matches!(blocked, SemanticError::Image(_)), "{blocked:?}");

    let missing = ImageInput::parse(&format!("http://{address}/missing"))
        .unwrap()
        .fetch_trusted()
        .await
        .unwrap_err();
    assert!(matches!(missing,SemanticError::Transport(error) if error.status().is_some_and(|code|code==404)));
    let invalid = ImageInput::parse(&format!("http://{address}/html"))
        .unwrap()
        .fetch_trusted()
        .await
        .unwrap_err();
    assert!(matches!(invalid, SemanticError::Image(_)));
    assert_eq!(
        ImageInput::parse(&format!("http://{address}/pixel.jpg"))
            .unwrap()
            .fetch_trusted()
            .await
            .unwrap(),
        b"GIF89a"
    );
    worker.join().unwrap();
}
