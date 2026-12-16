use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
};

use serde_json::{Value, json};
use sigmie::{
    engine::{Client, Collection, Document, Engine, Error},
    search::{Field, Properties},
    semantic::{FieldKind, SemanticField},
};

#[path = "support/loopback.rs"]
#[allow(dead_code)]
mod loopback;

struct Request {
    line: String,
    body: String,
}

impl Request {
    fn lines(&self) -> Vec<Value> {
        self.body
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

// Exercise the real transport; only the engine's reply is scripted.
fn fixture(replies: Vec<Value>) -> (Collection, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        replies.into_iter().map(|reply| {
            let (mut stream,_) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" {break;}
                if let Some(size) = header.strip_prefix("content-length: ") { length = size.trim().parse().unwrap(); }
            }
            let mut body = vec![0;length];
            reader.read_exact(&mut body).unwrap();
            let reply = reply.to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).unwrap();
            Request {line, body: String::from_utf8(body).unwrap()}
        }).collect()
    });
    let props = Properties::new([Field::new("title", "keyword")]);
    let mut field = SemanticField::new("label", []);
    field.kind = FieldKind::Combo(vec!["title".into()]);
    let col = Client::new(&endpoint, Engine::Elasticsearch)
        .unwrap()
        .collection("movies")
        .with_properties(props)
        .with_semantic_fields([field]);
    (col, server)
}

fn patch() -> Document {
    Document::new(json!({"title":"Matrix"})).with_id("1")
}

fn ok(action: &str, id: &str) -> Value {
    json!({"items":[{(action):{"status":201,"_id":id,"_index":"movies"}}]})
}

#[tokio::test]
async fn missing_index_uses_upsert_but_missing_document_uses_create() {
    let missing_index = json!({"docs":[{"_id":"1","error":{"type":"index_not_found_exception"}}]});
    let (col, server) = fixture(vec![
        missing_index.clone(),
        ok("update", "1"),
        json!({"docs":[{"_id":"1","found":false}]}),
        ok("create", "1"),
    ]);
    for _ in 0..2 {
        col.merge(&[patch()]).await.unwrap();
    }
    let requests = server.join().unwrap();
    let source = json!({"title":"Matrix","label":"Matrix"});
    assert_eq!(requests[0].line, "POST /movies/_mget HTTP/1.1\r\n");
    assert_eq!(requests[0].lines(), [json!({"ids":["1"]})]);
    assert_eq!(
        requests[1].lines(),
        [
            json!({"update":{"_id":"1"}}),
            json!({"doc":source,"doc_as_upsert":true})
        ]
    );
    assert_eq!(requests[3].lines(), [json!({"create":{"_id":"1"}}), source]);
    let (col, server) = fixture(vec![missing_index]);
    assert_eq!(
        col.require_alias().merge(&[patch()]).await.unwrap_err().kind(),
        Some("index_not_found_exception")
    );
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn snapshot_errors_and_missing_revision_abort_before_writing() {
    for (item, status, kind) in [
        (
            json!({"_id":"1","status":403,"error":{"type":"security_exception"}}),
            Some(403),
            Some("security_exception"),
        ),
        (
            json!({"_id":"1","found":true}),
            Some(400),
            Some("illegal_argument_exception"),
        ),
        (
            json!({"_id":"1","found":true,"_source":{},"_index":"movies","_seq_no":1}),
            None,
            None,
        ),
        (json!({"_id":"wrong","found":false}), None, None),
    ] {
        let (col, server) = fixture(vec![json!({"docs":[item]})]);
        let error = col.merge(&[patch()]).await.unwrap_err();
        assert_eq!(error.status(), status);
        assert_eq!(error.kind(), kind);
        if status == Some(400) {
            assert_eq!(error.reason(), Some("Cannot patch document '1' without _source."));
        }
        assert_eq!(server.join().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn split_patch_batches_keep_confirmed_results_on_bulk_and_read_failure() {
    for response in [
        vec![
            json!({"docs":[{"_id":"1","found":false}]}),
            json!({"items":[{"create":{"status":409,"_id":"1","error":{"type":"version_conflict_engine_exception"}}}]}),
        ],
        vec![json!({"docs":[{"_id":"1","status":403,"error":{"type":"security_exception"}}]})],
    ] {
        let replies = [vec![ok("update", "1")], response].concat();
        let (col, server) = fixture(replies);
        let first = Document::new(json!({"status":"draft"})).with_id("1");
        let err = col.merge(&[first, patch()]).await.unwrap_err();
        match err {
            Error::Bulk(items) => {
                assert_eq!(items.items.len(), 2);
                assert_eq!(items.items[0].index.as_deref(), Some("movies"));
                assert_eq!(items.items[1].id.as_deref(), Some("1"));
                assert_eq!(items.items[1].status, 409);
            }
            Error::BulkInterrupted { partial, cause } => {
                assert_eq!(partial.items.len(), 1);
                assert_eq!(partial.items[0].id.as_deref(), Some("1"));
                assert_eq!(cause.status(), Some(403));
            }
            _ => panic!("{err:?}"),
        }
        let requests = server.join().unwrap();
        assert!(requests[0].line.contains("/_bulk"));
        assert!(requests[1].line.contains("/_mget"));
    }
}

#[tokio::test]
async fn independent_combo_skips_snapshot_and_only_clears_an_explicit_source() {
    let (col, server) = fixture(vec![ok("update", "1"); 4]);
    let mut field = SemanticField::new("label", [sigmie::semantic::VectorField::accuracy(1, 2).unwrap()]);
    field.kind = FieldKind::Combo(vec!["title".into()]);
    let col = col
        .with_properties(Properties::new([Field::new("title", "text")]))
        .with_semantic_fields([field])
        .with_embedding_provider("default", std::sync::Arc::new(FixedProvider(Default::default())));
    let clears = [Value::Null, json!(""), json!([])];
    col.merge(&[Document::new(json!({"status":"draft"})).with_id("1")])
        .await
        .unwrap();
    for clear in &clears {
        col.merge(&[Document::new(json!({"title":clear})).with_id("1")])
            .await
            .unwrap();
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[0].lines()[1]["doc"], json!({"status":"draft"}));
    for (request, clear) in requests[1..].iter().zip(clears) {
        assert_eq!(
            request.lines()[1]["doc"],
            json!({"title":clear,"label":null,"_embeddings":{"label":null}})
        );
    }
}

#[tokio::test]
async fn combo_reads_both_dotted_representations_and_writes_only_in_mapped_containers() {
    let (col, server) = fixture(vec![ok("create", "1")]);
    let props = Properties::from_raw(
        &json!({"order.item":{"type":"object","properties":{"name":{"type":"keyword"}}},"info":{"type":"object","properties":{"name":{"type":"keyword"}}}}),
    );
    let fields = [
        ("order.item.label", "name"),
        ("info.label", "name"),
        ("summary", "info.name"),
    ]
    .map(|(path, input)| {
        let mut field = SemanticField::new(path, []);
        field.kind = FieldKind::Combo(vec![input.into()]);
        field
    });
    let doc = col
        .with_properties(props)
        .with_semantic_fields(fields)
        .add(Document::new(json!({
            "info.name":"Ada","info":{"name":"Grace"},"order.item":{"name":"book"},"order":{"item":{"name":"other"}}
        })))
        .await
        .unwrap();
    assert_eq!(doc.source["summary"], "Ada Grace");
    assert_eq!(doc.source["info.label"], "Ada");
    assert_eq!(doc.source["info"]["label"], "Grace");
    assert_eq!(doc.source["order.item"]["label"], "book");
    assert_eq!(doc.source["order"]["item"], json!({"name":"other"}));
    assert_eq!(server.join().unwrap()[0].lines()[1], doc.source);
}

#[tokio::test]
async fn combo_reads_a_whole_flattened_field_in_source_order() {
    let (col, server) = fixture(vec![ok("create", "1"), ok("create", "2")]);
    let props = Properties::new([Field::new("metadata", "flat_object"), Field::new("summary", "text")]);
    let mut summary = SemanticField::new("summary", []);
    summary.kind = FieldKind::Combo(vec!["metadata".into()]);
    let col = col.with_properties(props).with_semantic_fields([summary]);
    let authors = json!([{"name":"Ada"},{"name":"Grace"}]);
    let cases = [
        (json!({"label":"report","authors":authors}), "report Ada Grace"),
        (json!({"authors":authors,"label":"report"}), "Ada Grace report"),
    ];
    let mut stored = Vec::new();
    for (metadata, expected) in cases {
        let document = col.add(Document::new(json!({"metadata":metadata}))).await.unwrap();
        assert_eq!(document.source["summary"], expected);
        stored.push(document.source);
    }
    let written: Vec<_> = server
        .join()
        .unwrap()
        .iter()
        .map(|request| request.lines()[1].clone())
        .collect();
    assert_eq!(written, stored);
}

#[test]
fn public_validator_matches_php_errors_and_full_paths() {
    let golden: Value = serde_json::from_str(include_str!("../parity/collection/validation.json")).unwrap();
    let props = Properties::from_raw(&golden["properties"]);
    for case in golden["cases"].as_array().unwrap() {
        let error = props.validate_document(&case["source"]).err();
        assert_eq!(error.as_deref(), case["error"].as_str(), "{case}");
    }
    let error = props
        .validate_document(&json!({"cast.role":1,"cast":[{"role":2}]}))
        .unwrap_err();
    assert_eq!(
        error,
        "Document validation failed: The field cast.role mapped as keyword must be a string"
    );
}

#[tokio::test]
async fn collection_reports_php_validation_errors_without_sending_the_batch() {
    let golden: Value = serde_json::from_str(include_str!("../parity/collection/validation.json")).unwrap();
    let props = Properties::from_raw(&golden["properties"]);
    let cases = golden["cases"].as_array().unwrap();
    let valid = cases.iter().filter(|case| case["error"].is_null()).count();
    let (col, server) = fixture(vec![ok("create", "generated"); valid]);
    let col = col.with_properties(props).with_semantic_fields([]);
    for case in cases {
        let source = &case["source"];
        let result = col.add(Document::new(source.clone())).await;
        if let Some(expected) = case["error"].as_str() {
            let error = result.unwrap_err();
            assert!(matches!(error, Error::Validation(_)));
            assert_eq!(error.to_string(), expected);
        } else {
            assert_eq!(&result.unwrap().source, source);
        }
    }
    assert_eq!(server.join().unwrap().len(), valid);
}

#[tokio::test]
async fn patch_reads_the_routed_physical_write_index_and_writes_through_the_alias() {
    let (col, server) = fixture(vec![
        json!({"docs":[{"_id":"1","error":{"type":"illegal_argument_exception","reason":"alias [movies] has more than one index associated with it"}}]}),
        json!({"read":{"aliases":{"movies":{"is_write_index":false}}},"123456":{"aliases":{"movies":{"is_write_index":true,"routing":"default","index_routing":"east"}}}}),
        json!({"docs":[{"_id":"1","_index":"123456","found":true,"_source":{"title":"Matrix","label":"Matrix"},"_seq_no":18,"_primary_term":2}]}),
        ok("update", "1"),
    ]);
    col.require_alias().only(["nothing"]).merge(&[patch()]).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[2].line, "POST /123456/_mget?routing=east HTTP/1.1\r\n");
    assert_eq!(requests[2].lines(), [json!({"ids":["1"]})]);
    assert!(requests[3].line.contains("/movies/_bulk"));
    assert!(requests[3].line.contains("require_alias=true"));
    let body = requests[3].lines();
    assert_eq!(
        body[0],
        json!({"update":{"_id":"1","if_seq_no":18,"if_primary_term":2}})
    );
    assert_eq!(body[1]["script"]["params"], json!({"index":"123456","changes":[]}));
}

#[tokio::test]
async fn semantic_images_are_validated_even_when_generation_is_disabled() {
    let (col, server) = fixture(vec![ok("create", "generated")]);
    let mut image = SemanticField::new("cover", [sigmie::semantic::VectorField::accuracy(1, 8).unwrap()]);
    image.kind = FieldKind::Image;
    let col = col.with_semantic_fields([image]).populate_embeddings(false);
    assert!(matches!(
        col.add(Document::new(json!({"cover":["not an image"]})))
            .await
            .unwrap_err(),
        Error::Validation(_)
    ));
    let input = json!({"cover":"https://example.com/image.jpg"});
    assert_eq!(col.add(Document::new(input.clone())).await.unwrap().source, input);
    assert_eq!(server.join().unwrap().len(), 1);
}

struct FixedProvider(std::sync::Mutex<Vec<String>>);

impl sigmie::semantic::EmbeddingProvider for FixedProvider {
    fn max_batch_size(&self) -> usize {
        8
    }
    fn embed_batch<'a>(
        &'a self,
        inputs: &'a [sigmie::semantic::EmbedInput],
        _: sigmie::semantic::EmbeddingMode,
    ) -> sigmie::semantic::ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .extend(inputs.iter().map(|input| input.text().unwrap().to_owned()));
            Ok(inputs.iter().map(|_| vec![3.0, 4.0]).collect())
        })
    }
}

#[tokio::test]
async fn numeric_nested_fields_searchable_numbers_and_price_boosts_preserve_source_shape() {
    use sigmie::semantic::VectorField;
    let (col, server) = fixture(vec![ok("create", "generated")]);
    let props = Properties::new([
        Field::new("code", "searchable_number"),
        Field::new("priority", "price"),
        Field::container("cast", "nested", Properties::new([Field::new("0", "text")])),
    ]);
    let mut boosted = VectorField::accuracy(1, 2).unwrap();
    boosted.normalize = false;
    boosted.boosted_by = Some("priority".into());
    let fields = [
        SemanticField::new("code", [boosted]),
        SemanticField::new("cast.0", [VectorField::accuracy(1, 2).unwrap()]),
    ];
    let provider = std::sync::Arc::new(FixedProvider(Default::default()));
    let code = fields[0].named_vectors().next().unwrap().1;
    let actor = fields[1].named_vectors().next().unwrap().1;
    let col = col
        .with_properties(props)
        .with_semantic_fields(fields)
        .with_embedding_provider("default", provider.clone());
    let source = json!({"code":[123,"0042",1.5],"priority":2.5,"cast":[null,{"0":"Sigourney Weaver"}]});
    let doc = col.add(Document::new(source.clone())).await.unwrap();
    assert_eq!(doc.source["_embeddings"]["code"][code], json!([7.5, 10.]));
    assert_eq!(doc.source["_embeddings"]["cast"]["0"][actor], json!([0.6, 0.8]));
    assert_eq!(doc.source["cast"], source["cast"]);
    assert_eq!(doc.source["code"], source["code"]);
    assert_eq!(*provider.0.lock().unwrap(), ["123 0042 1.5", "Sigourney Weaver"]);
    assert_eq!(server.join().unwrap()[0].lines()[1], doc.source);
}

#[tokio::test]
async fn inherited_reranker_keeps_a_same_named_write_collection_embedding_provider() {
    use sigmie::{
        Provider, Sigmie,
        semantic::{NoopReranker, VectorField},
    };
    use std::sync::Arc;

    let (endpoint, server) = loopback::serve(vec![(200, "", ok("create", "generated").to_string().into_bytes())]);
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let embedding = Arc::new(FixedProvider(Default::default()));
    let collection = client
        .collection("movies")
        .with_embedding_provider("default", embedding.clone());
    let reranker = Arc::new(NoopReranker);
    let mut sigmie = Sigmie::new(client);
    sigmie.register_api("default", Provider::Rerank(reranker));
    let field = SemanticField::new("title", [VectorField::accuracy(1, 2).unwrap()]);
    let key = field.named_vectors().next().unwrap().1;
    let index = sigmie
        .index("movies", Properties::new([Field::new("title", "text")]))
        .unwrap()
        .with_write_collection(collection)
        .with_semantic_fields([field]);

    let document = index
        .collect()
        .add(Document::new(json!({"title":"Matrix"})))
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].ndjson()[1]["_embeddings"]["title"][&key], json!([0.6, 0.8]));
    assert_eq!(document.source["_embeddings"]["title"][&key], json!([0.6, 0.8]));
    assert_eq!(*embedding.0.lock().unwrap(), ["Matrix"]);
}

#[tokio::test]
async fn collection_hook_replacements_and_post_write_errors_keep_confirmed_ids() {
    use sigmie::engine::{CollectionHook, HookContext};
    use std::sync::Arc;
    struct Replace {
        fail_after: bool,
    }
    impl CollectionHook for Replace {
        fn process_batch(&self, documents: &mut Vec<Document>, _: &HookContext<'_>) -> Result<(), Error> {
            *documents = vec![Document::new(json!({"title":"Enriched"}))];
            Ok(())
        }
        fn after_batch(&self, documents: &[Document], _: &HookContext<'_>) -> Result<(), Error> {
            assert_eq!(documents[0].index.as_deref(), Some("movies"));
            if self.fail_after {
                return Err(Error::Validation("after hook failed".into()));
            }
            Ok(())
        }
    }
    for fail_after in [false, true] {
        let (collection, server) = fixture(vec![ok("create", "generated")]);
        let result = collection
            .with_hook(Arc::new(Replace { fail_after }))
            .add(patch())
            .await;
        assert_eq!(
            server.join().unwrap()[0].lines(),
            [json!({"create":{}}), json!({"title":"Enriched"})]
        );
        if fail_after {
            let Error::BulkInterrupted { partial, cause } = result.unwrap_err() else {
                panic!("missing confirmed write");
            };
            assert_eq!(partial.items[0].id.as_deref(), Some("generated"));
            assert!(matches!(*cause, Error::Validation(_)));
        } else {
            let doc = result.unwrap();
            assert_eq!(doc.id.as_deref(), Some("generated"));
            assert_eq!(doc.source, json!({"title":"Enriched"}));
        }
    }
}

#[tokio::test]
async fn rebuild_hooks_await_registered_providers_and_write_to_an_unhooked_sidecar() {
    use sigmie::{
        Provider, Sigmie,
        engine::{CollectionHook, HookContext, HookFuture},
        semantic::{EmbedInput, EmbeddingMode, EmbeddingProvider, NoopReranker, ProviderFuture},
    };
    use std::sync::Arc;

    struct AsyncEmbeddings([f64; 2]);

    impl EmbeddingProvider for AsyncEmbeddings {
        fn max_batch_size(&self) -> usize {
            1
        }

        fn embed_batch<'a>(
            &'a self,
            inputs: &'a [EmbedInput],
            mode: EmbeddingMode,
        ) -> ProviderFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async move {
                tokio::task::yield_now().await;
                assert_eq!(mode, EmbeddingMode::Document);
                assert_eq!(inputs, [EmbedInput::new("Matrix", Some(2))]);
                Ok(vec![self.0.to_vec()])
            })
        }
    }

    struct Tags;

    impl CollectionHook for Tags {
        fn before_batch_async<'a>(&'a self, context: &'a HookContext<'_>) -> HookFuture<'a> {
            Box::pin(async move {
                assert_eq!(context.index, "movies");
                assert!(context.client.index_exists("movie-tags").await?);
                Ok(())
            })
        }

        fn process_batch_async<'a>(
            &'a self,
            documents: &'a mut Vec<Document>,
            context: &'a HookContext<'_>,
        ) -> HookFuture<'a> {
            Box::pin(async move {
                let provider = context
                    .providers
                    .embedding("tags")
                    .expect("registered embedding provider");
                assert!(context.providers.reranker("tags").is_some());
                for doc in documents {
                    let input = EmbedInput::new(doc.source["title"].as_str().unwrap(), Some(2));
                    let tags = provider
                        .embed(&input, EmbeddingMode::Document)
                        .await
                        .map_err(|error| Error::Embedding(Box::new(error)))?;
                    doc.source["tags"] = json!(tags);
                }
                Ok(())
            })
        }

        fn after_batch_async<'a>(&'a self, documents: &'a [Document], context: &'a HookContext<'_>) -> HookFuture<'a> {
            Box::pin(async move {
                for doc in documents {
                    let id = doc.id.as_deref().expect("bulk assigned a document ID");
                    let entry = Document::new(json!({"tags":doc.source["tags"]})).with_id(id);
                    context.client.collection("movie-tags").replace(entry).await?;
                }
                Ok(())
            })
        }
    }

    let mut pending = json!({});
    let mut document_id = 0;
    let (endpoint, server) = loopback::serve_requests(14, move |request| {
        let line = request.line.as_str();
        let reply = if line == "GET /_alias/movies HTTP/1.1" {
            json!({"movies_old":{"aliases":{"movies":{}}}})
        } else if line.starts_with("GET /movies_*") {
            pending.clone()
        } else if let Some(name) = line
            .strip_prefix("PUT /")
            .and_then(|line| line.strip_suffix(" HTTP/1.1"))
        {
            pending = json!({name:request.json()});
            json!({"acknowledged":true})
        } else if line == "HEAD /movie-tags HTTP/1.1" {
            return (200, "", Vec::new());
        } else if line.starts_with("POST /.sigmie-rebuild-pending-") {
            document_id += 1;
            ok("create", &format!("generated-{document_id}"))
        } else {
            assert_eq!(line, "POST /movie-tags/_bulk?refresh=false HTTP/1.1");
            let lines = request.ndjson();
            ok("index", lines[0]["index"]["_id"].as_str().unwrap())
        };
        (200, "", reply.to_string().into_bytes())
    });
    let app = |vector| {
        let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
        let mut sigmie = Sigmie::new(client);
        sigmie.extend(|app| {
            app.add_collection_hook(Arc::new(Tags));
            app.register_api("tags", Provider::Embeddings(Arc::new(AsyncEmbeddings(vector))))
                .register_api("tags", Provider::Rerank(Arc::new(NoopReranker)));
        });
        assert!(sigmie.has_api("tags"));
        assert!(matches!(sigmie.api("tags").unwrap(), Provider::Rerank(_)));
        sigmie
    };
    let fields = Properties::new([Field::new("title", "keyword")]);
    let sigmie = app([1.0, 0.0]);
    let collection = sigmie
        .client()
        .collection("movies")
        .with_embedding_provider("tags", Arc::new(AsyncEmbeddings([0.0, -1.0])));
    let index = sigmie
        .index("movies", fields.clone())
        .unwrap()
        .with_write_collection(collection);
    let started = index.start_rebuild().await.unwrap();
    let doc = || Document::new(json!({"title":"Matrix"}));
    started.collection().merge(&[doc()]).await.unwrap();

    let mut sigmie = app([0.0, 1.0]);
    let resumed = sigmie.rebuilding("movies").await.unwrap().unwrap();
    assert_eq!(resumed.name(), started.name());
    assert_eq!(
        resumed.collection().add(doc()).await.unwrap().source["tags"],
        json!([0.0, 1.0])
    );

    sigmie.register_api("tags", Provider::Embeddings(Arc::new(AsyncEmbeddings([0.0, -1.0]))));
    assert!(matches!(sigmie.api("tags").unwrap(), Provider::Embeddings(_)));
    assert!(sigmie.reranker("tags").is_ok());
    let index = sigmie
        .index("movies", fields)
        .unwrap()
        .with_embedding_provider("tags", Arc::new(AsyncEmbeddings([-1.0, 0.0])));
    let resumed = index.rebuilding().await.unwrap().unwrap();
    assert_eq!(
        resumed.collection().replace(doc()).await.unwrap().source["tags"],
        json!([-1.0, 0.0])
    );

    let requests = server.join().unwrap();
    let created = requests[2].json();
    let marker = created["aliases"].as_object().unwrap().keys().next().unwrap();
    for (batch, (offset, vector)) in [(3, [1.0, 0.0]), (7, [0.0, 1.0]), (11, [-1.0, 0.0])]
        .into_iter()
        .enumerate()
    {
        assert_eq!(requests[offset].line, "HEAD /movie-tags HTTP/1.1");
        assert_eq!(
            requests[offset + 1].line,
            format!("POST /{marker}/_bulk?refresh=false&require_alias=true HTTP/1.1")
        );
        assert_eq!(
            requests[offset + 1].ndjson()[1],
            json!({"title":"Matrix","tags":vector})
        );
        assert_eq!(
            requests[offset + 2].ndjson(),
            [
                json!({"index":{"_id":format!("generated-{}", batch + 1)}}),
                json!({"tags":vector})
            ]
        );
    }
}

#[test]
fn raw_documents_preserve_absent_identity_source_shapes_and_hit_scores() {
    use sigmie::engine::Hit;
    let source = json!({"price":0,"active":false,"note":null,"metadata":{"list":[],"empty":{},"numeric":{"0":"zero"}}});
    for id in [None, Some("0")] {
        let mut document = Document::new(source.clone());
        document.id = id.map(str::to_owned);
        let raw = document.to_raw();
        assert!(raw.get("_index").is_none());
        let copy = Document::from_raw(&raw).unwrap();
        assert_eq!(copy, document);
        assert_eq!(copy.get("price"), Some(&json!(0)));
        assert_eq!(copy.get("metadata.numeric.0"), Some(&json!("zero")));
        assert!(copy.get("absent").is_none());
        assert_eq!(copy.get("metadata.list"), Some(&json!([])));
        assert_eq!(copy.get("metadata.empty"), Some(&json!({})));
    }
    for source in [json!({}), json!({"0":"zero"})] {
        let mut document = Document::new(source.clone()).with_id("0");
        document.index = Some("0".into());
        let raw = document.to_raw();
        assert_eq!(raw["_source"], source);
        assert!(serde_json::to_value(raw.clone()).unwrap()["_source"].is_object());
        assert_eq!(Document::from_raw(&raw).unwrap(), document);
    }
    for index in [Value::Null, json!("movies")] {
        let hit = Hit::from_raw(&json!({"_source":{"title":"A"},"_id":"doc-1","_index":index,"_score":1.0})).unwrap();
        assert_eq!(hit.document.id.as_deref(), Some("doc-1"));
        assert_eq!(hit.document.index.as_deref(), index.as_str());
        assert_eq!(hit.score, Some(1.0));
    }
}

#[tokio::test]
async fn collection_reads_propagate_item_errors_and_preserve_wire_shapes() {
    let source = json!({"metadata":{"empty":{},"numeric":{"0":"zero"},"list":[]}});
    let good = json!({"_id":"1","found":true,"_source":source});
    let denied = json!({"_id":"denied","status":403,"error":{"type":"security_exception","reason":"forbidden"}});
    let (col, server) = fixture(vec![
        json!({"docs":[good]}),
        json!({"docs":[denied]}),
        json!({"docs":[good,denied]}),
    ]);
    let col = col.only(["metadata"]).except(["secret"]);
    let doc = col.get("1").await.unwrap().unwrap();
    assert_eq!(doc.source, source);
    assert_eq!(doc.get("metadata.numeric.0"), Some(&json!("zero")));
    for error in [
        col.get("denied").await.unwrap_err(),
        col.get_many(&["1", "denied"]).await.unwrap_err(),
    ] {
        assert_eq!(error.status(), Some(403));
        assert_eq!(error.kind(), Some("security_exception"));
    }
    let requests = server.join().unwrap();
    let body = requests[2].lines();
    assert_eq!(
        body[0]["docs"][0]["_source"],
        json!({"includes":["metadata"],"excludes":["secret"]})
    );
    assert_eq!(body[0]["docs"][1]["_id"], "denied");

    let offline = Client::new("http://127.0.0.1:1", Engine::Elasticsearch)
        .unwrap()
        .collection("movies");
    assert!(offline.random(0).await.unwrap().is_empty());
    assert!(offline.take(0).await.unwrap().is_empty());
    assert!(offline.get_many(&[]).await.unwrap().is_empty());
    assert!(offline.remove_many(&[]).await.unwrap());
    for failed in [0, 1] {
        let (col, server) = fixture(vec![
            json!({"count":3,"_shards":{"total":2,"successful":1,"failed":failed}}),
        ]);
        assert!(col.count().await.is_err());
        assert_eq!(server.join().unwrap().len(), 1);
    }
    let (col, server) = fixture(vec![
        json!({"items":[{"delete":{"status":404,"result":"not_found"}},{"delete":{"status":500}}],"errors":true}),
        json!({"items":[{"delete":{"status":200,"result":"deleted"}}]}),
    ]);
    assert!(!col.remove_many(&["missing", "broken"]).await.unwrap());
    assert!(col.remove_many(&["matrix_1"]).await.unwrap());
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn collection_writes_report_per_item_identity_in_operation_order() {
    use sigmie::engine::Error;
    let conflict =
        json!({"status":409,"_id":"clash","error":{"type":"version_conflict_engine_exception","reason":"exists"}});
    let (col, server) = fixture(vec![
        ok("index", "0"),
        ok("create", "generated"),
        json!({"items":[{"create":conflict}]}),
        json!({"items":[{"create":conflict}]}),
        json!({"items":[
            {"create":{"status":400,"error":{"type":"mapper_parsing_exception"}}},
            {"create":{"status":201,"_id":"gen","_index":"movies"}},
            {"update":{"status":200,"_id":"previous","_index":"movies"}}]}),
    ]);
    let col = col.with_semantic_fields([]);
    let zero = col
        .replace(Document::new(json!({"0":"zero"})).with_id("0"))
        .await
        .unwrap();
    assert_eq!(zero.id.as_deref(), Some("0"));
    assert_eq!(zero.index.as_deref(), Some("movies"));
    let generated = col.replace(Document::new(json!({}))).await.unwrap();
    assert_eq!(generated.id.as_deref(), Some("generated"));
    assert_eq!(generated.index.as_deref(), Some("movies"));
    assert_eq!(
        col.add(Document::new(json!({})).with_id("clash"))
            .await
            .unwrap_err()
            .status(),
        Some(409)
    );
    assert_eq!(
        col.replace(Document::new(json!({}))).await.unwrap_err().status(),
        Some(409)
    );
    let docs = [
        Document::new(json!({})),
        Document::new(json!({})),
        Document::new(json!({})).with_id("previous"),
    ];
    let Error::Bulk(result) = col.merge(&docs).await.unwrap_err() else {
        panic!("expected failed items");
    };
    let identities = result
        .items
        .iter()
        .map(|item| (item.failed(), item.id.as_deref(), item.index.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        identities,
        [
            (true, None, None),
            (false, Some("gen"), Some("movies")),
            (false, Some("previous"), Some("movies"))
        ]
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[0].lines(), [json!({"index":{"_id":"0"}}), json!({"0":"zero"})]);
    assert_eq!(requests[1].lines(), [json!({"create":{}}), json!({})]);
}

#[test]
fn mapped_document_dates_preserve_fractional_seconds_across_the_epoch() {
    let instant = "1969-12-31T23:59:59.750Z".parse().unwrap();
    for ty in ["date", "date_range"] {
        let millis = Field::raw("archived", json!({"type":ty,"format":"epoch_millis"}));
        let seconds = Field::raw("released", json!({"type":ty,"format":"epoch_second"}));
        assert_eq!(millis.date_for_write(&instant).unwrap(), -250);
        assert_eq!(seconds.date_for_write(&instant).unwrap(), "-0.250000");
        let later = "1970-01-01T00:00:00.125Z".parse().unwrap();
        assert_eq!(seconds.date_for_write(&later).unwrap(), "0.125000");
    }
    let local = "2024-06-15T12:45:00Z".parse().unwrap();
    assert_eq!(
        Field::new("release", "date").date_for_write(&local).unwrap(),
        "2024-06-15"
    );
    assert_eq!(
        Field::new("release", "date_time").date_for_write(&local).unwrap(),
        "2024-06-15T12:45:00.000000+00:00"
    );
    let range = Field::raw("available", json!({"type":"date_range"}));
    assert_eq!(range.date_for_write(&local).unwrap(), "2024-06-15");
}

#[tokio::test]
async fn reverse_take_pages_one_snapshot_and_closes_its_latest_id() {
    let (col, server) = fixture(vec![
        json!({"id":"snapshot"}),
        json!({"pit_id":"second","hits":{"hits":[{"_id":"four","_index":"movies","sort":[4]}]}}),
        json!({"pit_id":"latest","hits":{"hits":[{"_id":"three","_index":"movies","sort":[3]}]}}),
        json!({"succeeded":true,"num_freed":1}),
    ]);
    let col = col.with_page_size(std::num::NonZeroUsize::new(1).unwrap());
    let last = col.take(-2).await.unwrap();
    assert_eq!(
        last.iter().map(|doc| doc.id.as_deref().unwrap()).collect::<Vec<_>>(),
        ["three", "four"]
    );
    let calls = server.join().unwrap();
    assert!(calls[0].line.starts_with("POST /movies/_pit"));
    assert_eq!(calls[1].lines()[0]["sort"], json!([{"_shard_doc":"desc"}]));
    assert_eq!(calls[1].lines()[0]["pit"]["id"], "snapshot");
    assert_eq!(calls[2].lines()[0]["search_after"], json!([4]));
    assert_eq!(calls[2].lines()[0]["pit"]["id"], "second");
    assert_eq!(calls[3].lines()[0]["id"], "latest");
}

#[tokio::test]
async fn write_shapes_preserve_numeric_keys_nested_objects_and_ordered_lists() {
    use sigmie::semantic::FieldKind;
    let (col, server) = fixture(vec![ok("create", "generated")]);
    let props = Properties::new([
        Field::new("metadata", "flat_object"),
        Field::new("tags", "keyword"),
        Field::container(
            "cast",
            "nested",
            Properties::new([Field::new("actor", "keyword"), Field::new("0", "text")]),
        ),
        Field::container("details", "object", Properties::new([Field::new("ratings", "integer")])),
    ]);
    let mut field = SemanticField::new("summary", []);
    field.kind = FieldKind::Combo(vec!["cast.actor".into()]);
    let col = col.with_properties(props).with_semantic_fields([field]);
    let mut source = json!({"metadata":{"0":"zero","color":"red"},"tags":["drama","noir"],
        "details":{"ratings":[5,2]},"cast":[{"actor":"Ada"},{"actor":"Grace"},{"0":"zero"}]});
    let stored = col.add(Document::new(source.clone())).await.unwrap();
    source["summary"] = json!("Ada Grace");
    assert_eq!(stored.source, source);
    assert_eq!(server.join().unwrap()[0].lines()[1], source);
}

#[tokio::test]
async fn collection_validates_calendar_date_and_datetime_shapes_before_dispatch() {
    let (col, server) = fixture(vec![ok("create", "first"), ok("create", "second")]);
    let col = col
        .with_properties(Properties::new([
            Field::new("birth_date", "date"),
            Field::new("created_at", "date_time"),
        ]))
        .with_semantic_fields([]);
    for invalid in [
        json!({"birth_date":"2023-04-07T12:38:29.000000Z"}),
        json!({"created_at":"2023-04-07"}),
    ] {
        assert!(matches!(
            col.add(Document::new(invalid)).await,
            Err(sigmie::engine::Error::Validation(_))
        ));
    }
    let source = json!({"birth_date":"2023-04-07","created_at":"2023-04-07T12:38:29.000000+00:00"});
    assert_eq!(
        col.clone().add(Document::new(source.clone())).await.unwrap().source,
        source
    );
    let col = col.with_properties(Properties::from_raw(&json!({
        "released":{"type":"date","format":"MM/dd/yyyy","meta":{"type":"date"}},
        "archived":{"type":"date","format":"epoch_millis","meta":{"type":"date_time"}}
    })));
    let custom = json!({"released":"06/15/2024","archived":1718459130123_i64});
    col.add(Document::new(custom.clone())).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[0].lines()[1], source);
    assert_eq!(requests[1].lines()[1], custom);
}

#[tokio::test]
async fn collection_reports_item_error_even_if_engine_returns_a_generated_id_and_201() {
    let (col, server) = fixture(vec![
        json!({"items":[{"create":{"status":201,"_id":"1","_index":"movies",
        "error":{"type":"write_failed","reason":"Write failed"}}}]}),
    ]);
    let input = Document::new(json!({"title":"Matrix"}));
    let err = col.add(input.clone()).await.unwrap_err();
    assert_eq!(err.kind(), Some("write_failed"));
    assert_eq!(err.reason(), Some("Write failed"));
    assert!(input.id.is_none() && input.index.is_none());
    assert_eq!(server.join().unwrap().len(), 1);
}

#[tokio::test]
async fn collection_batch_embeds_with_a_weight_read_from_a_nested_record() {
    use sigmie::semantic::VectorField;
    let (col, server) = fixture(vec![ok("create", "generated")]);
    let props = Properties::new([
        Field::new("title", "text"),
        Field::container("items", "nested", Properties::new([Field::new("weight", "integer")])),
    ]);
    let mut vector = VectorField::accuracy(1, 2).unwrap();
    vector.boosted_by = Some("items.weight".into());
    vector.normalize = false;
    let field = SemanticField::new("title", [vector]);
    let key = field.named_vectors().next().unwrap().1;
    let provider = std::sync::Arc::new(FixedProvider(Default::default()));
    let col = col
        .with_properties(props)
        .with_semantic_fields([field])
        .with_embedding_provider("default", provider);
    let docs = std::collections::BTreeMap::from([(
        "matrix",
        Document::new(json!({"title":"Matrix","items":[{"weight":2}]})),
    )]);
    col.merge(&docs.into_values().collect::<Vec<_>>()).await.unwrap();
    let source = &server.join().unwrap()[0].lines()[1];
    assert_eq!(source["_embeddings"]["title"][key], json!([6., 8.]));
}

#[tokio::test]
async fn invalid_semantic_boosts_fail_before_provider_calls() {
    use sigmie::semantic::VectorField;
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let adapter = std::sync::Arc::new(FixedProvider(Default::default()));
    for (field, source, reason) in [
        (None, json!({"title":"book"}), "does not exist in properties"),
        (
            Some("text"),
            json!({"title":"book","priority":"loud"}),
            "must be a Number type",
        ),
        (Some("float"), json!({"title":"book"}), "is not present in document"),
        (
            Some("float"),
            json!({"title":"book","priority":-2}),
            "must be a positive number",
        ),
    ] {
        let mut props = Properties::new([Field::new("title", "text")]);
        if let Some(kind) = field {
            props.insert(Field::new("priority", kind));
        }
        let mut vector = VectorField::accuracy(1, 2).unwrap();
        vector.boosted_by = Some("priority".into());
        let col = client
            .collection("movies")
            .with_properties(props)
            .with_semantic_fields([SemanticField::new("title", [vector])])
            .with_embedding_provider("default", adapter.clone());
        let error = col.add(Document::new(source)).await.unwrap_err();
        assert!(matches!(error, sigmie::engine::Error::Embedding(_)));
        assert!(error.to_string().contains(reason), "{error}");
    }
    assert!(adapter.0.lock().unwrap().is_empty());
}

#[test]
fn nested_date_and_range_fields_preserve_the_instant_of_typed_values() {
    use chrono::TimeZone;
    let props = Properties::new([Field::container(
        "jobs",
        "nested",
        Properties::new([
            Field::new("day", "date"),
            Field::new("start", "date_time"),
            Field::raw("span", json!({"type":"date_range"})),
        ]),
    )]);
    let at = "2024-06-15T13:45:30.123456+02:00".parse().unwrap();
    let value = |key: &str| props.resolve(key).unwrap().0.date_for_write(&at).unwrap();
    let day = value("jobs.day");
    let start = value("jobs.start");
    let bound = value("jobs.span");
    let job = json!({"day":day,"start":start,"span":{"gte":bound,"lte":bound}});
    let doc = json!({"jobs":[job.clone(),job]});
    props.validate_document(&doc).unwrap();
    for row in doc["jobs"].as_array().unwrap() {
        assert_eq!(row["day"], "2024-06-15");
        assert_eq!(row["start"], "2024-06-15T13:45:30.123456+02:00");
        assert_eq!(row["span"], json!({"gte":"2024-06-15","lte":"2024-06-15"}));
    }
    let paris = chrono_tz::Europe::Paris.with_ymd_and_hms(1900, 1, 1, 12, 0, 0).unwrap()
        + chrono::Duration::microseconds(123456);
    assert_eq!(
        props
            .resolve("jobs.start")
            .unwrap()
            .0
            .date_for_write(&paris.fixed_offset())
            .unwrap(),
        "1900-01-01T11:50:39.123456+00:00"
    );
    assert_eq!(paris.format("%H:%M:%S%.6f").to_string(), "12:00:00.123456");
}

#[tokio::test]
async fn combo_fields_preserve_each_nested_record_and_aggregate_lists_for_embeddings() {
    let (col, server) = fixture(vec![ok("create", "generated")]);
    let props = Properties::new([
        Field::container(
            "orders",
            "object",
            Properties::new([Field::container(
                "items",
                "nested",
                Properties::new([Field::new("sku", "text")]),
            )]),
        ),
        Field::container("meta", "object", Properties::new([Field::new("0", "text")])),
        Field::new("tags", "text"),
        Field::raw("ranges", json!({"type":"integer_range"})),
    ]);
    let combo = |path: &str, sources: &[&str]| {
        let mut field = SemanticField::new(path, []);
        field.kind = FieldKind::Combo(sources.iter().map(|name| (*name).into()).collect());
        field
    };
    let vector = sigmie::semantic::VectorField::accuracy(1, 2).unwrap();
    let fields = [
        combo("full", &["orders.items.sku"]),
        combo("orders.items.full", &["sku"]),
        combo("meta.full", &["meta.0"]),
        SemanticField::new("orders.items.sku", [vector.clone()]),
        SemanticField::new("tags", [vector.clone()]),
    ];
    let provider = std::sync::Arc::new(FixedProvider(Default::default()));
    let source = json!({"orders":[{"items":[{"sku":"A"},{"sku":"B"}]},{"items":[{"sku":"C"}]}],
        "meta":[{"0":"first"},{"0":"second"}],"tags":["A",null,["B","C"]],"ranges":[{"gt":10},{"lte":9}]});
    let result = col
        .with_properties(props)
        .with_semantic_fields(fields)
        .with_embedding_provider("default", provider.clone())
        .add(Document::new(source))
        .await
        .unwrap();
    let stored = result.source;
    assert_eq!(stored["full"], "A B C");
    assert_eq!(stored["orders"][0]["items"][0]["full"], "A");
    assert_eq!(stored["orders"][0]["items"][1]["full"], "B");
    assert_eq!(stored["orders"][1]["items"][0]["full"], "C");
    assert_eq!(stored["meta"][0]["full"], "first");
    assert_eq!(stored["meta"][1]["full"], "second");
    let key = vector.name(&FieldKind::Text);
    assert!(stored["_embeddings"]["orders"]["items"]["sku"][&key].is_array());
    assert_eq!(
        stored["_embeddings"]["orders"]["items"]["sku"][&key],
        stored["_embeddings"]["tags"][&key]
    );
    assert_eq!(*provider.0.lock().unwrap(), ["A B C", "A B C"]);
    assert_eq!(server.join().unwrap()[0].lines()[1], stored);
}

#[tokio::test]
async fn single_index_routed_alias_passes_index_routing_on_mget_snapshots() {
    // Path 1: ManagedIndex::collection() automatically carries alias index_routing on _mget.
    let alias_meta = r#"{"phys_1":{"aliases":{"movies":{"is_write_index":true,"index_routing":"east"}},"settings":{},"mappings":{}}}"#;
    let found = r#"{"docs":[{"_id":"1","_index":"phys_1","found":true,"_source":{"title":"Old","label":"Old"},"_seq_no":4,"_primary_term":1}]}"#;
    let bulk_ok = ok("update", "1").to_string();
    let (client, server) = loopback::fixture(
        Engine::Elasticsearch,
        &[(200, alias_meta), (200, found), (200, &bulk_ok)],
    );
    let managed = client.managed_index("movies").await.unwrap().unwrap();
    let mut field = SemanticField::new("label", []);
    field.kind = FieldKind::Combo(vec!["title".into()]);
    managed
        .collection()
        .with_properties(Properties::new([Field::new("title", "keyword")]))
        .with_semantic_fields([field])
        .merge(&[patch()])
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[1].line, "POST /movies/_mget?routing=east HTTP/1.1");

    // Path 2: Single-index alias returning a routing error falls back to GET /_alias and retries with index_routing.
    let (col, server) = fixture(vec![
        json!({"docs":[{"_id":"1","error":{"type":"illegal_argument_exception","reason":"alias [movies] has more than one routing value"}}]}),
        json!({"phys_1":{"aliases":{"movies":{"index_routing":"west","search_routing":"west,east"}}}}),
        json!({"docs":[{"_id":"1","_index":"phys_1","found":true,"_source":{"title":"Old","label":"Old"},"_seq_no":9,"_primary_term":1}]}),
        ok("update", "1"),
    ]);
    col.require_alias().merge(&[patch()]).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[2].line, "POST /phys_1/_mget?routing=west HTTP/1.1\r\n");
}

#[tokio::test]
async fn merge_rejects_hooks_that_break_snapshot_ownership_or_source_object_shape() {
    use sigmie::engine::{CollectionHook, HookContext};
    use std::sync::Arc;

    struct NonObjectHook;
    impl CollectionHook for NonObjectHook {
        fn process_batch(&self, documents: &mut Vec<Document>, _: &HookContext<'_>) -> Result<(), Error> {
            documents[0].source = json!("not-an-object");
            Ok(())
        }
    }

    struct RenameSnapshottedHook;
    impl CollectionHook for RenameSnapshottedHook {
        fn process_batch(&self, documents: &mut Vec<Document>, _: &HookContext<'_>) -> Result<(), Error> {
            documents[0].id = Some("2".into());
            Ok(())
        }
    }

    struct DuplicateSnapshottedIdHook;
    impl CollectionHook for DuplicateSnapshottedIdHook {
        fn process_batch(&self, documents: &mut Vec<Document>, _: &HookContext<'_>) -> Result<(), Error> {
            documents.push(Document::new(json!({"title":"Hijack"})).with_id("1"));
            Ok(())
        }
    }

    let found = json!({"docs":[{"_id":"1","_index":"movies","found":true,"_source":{"title":"Old","label":"Old"},"_seq_no":2,"_primary_term":1}]});

    for hook in [
        Arc::new(NonObjectHook) as Arc<dyn CollectionHook>,
        Arc::new(RenameSnapshottedHook),
        Arc::new(DuplicateSnapshottedIdHook),
    ] {
        let (col, server) = fixture(vec![found.clone()]);
        let err = col.with_hook(hook).merge(&[patch()]).await.unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)), "unexpected error: {err:?}");
        // Must abort before dispatching _bulk.
        assert_eq!(server.join().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn merge_on_missing_snapshot_creates_document_without_null_combo_placeholder() {
    let (col, server) = fixture(vec![json!({"docs":[{"_id":"1","found":false}]}), ok("create", "1")]);
    let empty_combo_doc = Document::new(json!({"title":""})).with_id("1");
    col.merge(&[empty_combo_doc]).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(
        requests[1].lines(),
        [json!({"create":{"_id":"1"}}), json!({"title":""})]
    );
}
