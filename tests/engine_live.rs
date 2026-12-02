use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use sigmie::engine::{AliasAction, Client, Document, Engine, Error, MultiSearchRequest, Refresh};
use sigmie::{
    SigmieIndex,
    search::{Field, Properties},
};

#[path = "support/loopback.rs"]
#[allow(dead_code)]
mod loopback;

#[test]
fn named_index_shares_the_mapping_with_reads_writes_and_analytics() {
    let client = Client::new("localhost:9200", Engine::OpenSearch).unwrap();
    let props = Properties::new([Field::container(
        "orders",
        "nested",
        Properties::new([Field::new("amount", "integer")]),
    )]);
    let index = SigmieIndex::new(client, "catalog", props).unwrap();
    assert_eq!(index.name(), "catalog");
    assert_eq!(index.search_request().engine, Engine::OpenSearch);
    assert!(std::ptr::eq(index.properties(), index.search_request().properties));
    assert_eq!(index.analytics().scopes.nested, ["orders"]);
    assert_eq!(
        index.definition().unwrap().mappings()["properties"]["orders"]["type"],
        "nested"
    );
    assert!(SigmieIndex::new(index.client().clone(), "*", Properties::default()).is_err());
}

#[tokio::test]
#[ignore = "requires a disposable Elasticsearch endpoint in SIGMIE_TEST_ELASTICSEARCH"]
async fn named_index_uses_the_blueprint_through_its_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Arc;

    use sigmie::{
        Sigmie,
        engine::{CollectionHook, HookContext},
    };

    struct PackageMarker;
    impl CollectionHook for PackageMarker {
        fn should_run(&self, properties: &Properties) -> bool {
            properties.resolve("package_marker").is_some()
        }

        fn process_batch(&self, documents: &mut Vec<Document>, _: &HookContext<'_>) -> Result<(), Error> {
            for document in documents {
                document.source["package_marker"] = json!("registered");
            }
            Ok(())
        }
    }

    let client = Client::new(&std::env::var("SIGMIE_TEST_ELASTICSEARCH")?, Engine::Elasticsearch)?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let mut app = Sigmie::new(client.clone());
    app.extend(|app| app.add_collection_hook(Arc::new(PackageMarker)));
    let mut index = app.index(
        format!("sigmie-facade-{nonce}"),
        Properties::new([
            Field::new("title", "text"),
            Field::new("category", "keyword"),
            Field::new("package_marker", "keyword"),
        ]),
    )?;
    index.replicas = 0;
    assert!(!index.exists().await?);
    index.create().await?;
    let write_name = format!("{}-write", index.name());
    let work = async {
        let updated = index.update().await?;
        assert_eq!(updated.analyze("Alpha GUIDE", "default").await?, ["alpha", "guide"]);
        index
            .merge(
                &[
                    Document::new(json!({"title":"Alpha Guide","category":"Fresh Fruit"})).with_id("alpha"),
                    Document::new(json!({"title":"Beta Notes","category":"Notes"})).with_id("beta"),
                ],
                Refresh::Immediate,
            )
            .await?;
        let hits = index.search("alpha").get().await?;
        let fruit = index.filter(r#"category:"Fresh Fruit""#).await?.hits()?;
        client
            .create_index(&write_name, &json!({"number_of_replicas":0}), &json!({}))
            .await?;
        let rerouted = index.clone().with_write_collection(client.collection(&write_name));
        rerouted
            .merge(
                &[Document::new(json!({"author":"Ada"})).with_id("solaris")],
                Refresh::Immediate,
            )
            .await?;
        let written = (
            rerouted.collect().has("solaris").await?,
            index.collect().has("solaris").await?,
        );
        let authors = SigmieIndex::new(
            client.clone(),
            &write_name,
            Properties::new([Field::new("author", "text")]),
        )?;
        let mut batch = sigmie::search::MultiSearch::new();
        authors.add_search(&mut batch, "authors", |_| {});
        index.add_filter(&mut batch, "fruit", r#"category:"Fresh Fruit""#)?;
        let grouped = batch.execute(&client).await?.grouped_hits();
        let category = updated.metadata().raw["mappings"]["properties"]["category"]["type"].clone();
        Ok::<_, sigmie::engine::Error>((category, hits, fruit, written, grouped))
    }
    .await;
    index.delete().await?;
    if client.index_exists(&write_name).await? {
        client.delete_index(&write_name).await?;
    }
    assert!(!index.exists().await?);
    index.delete().await?;
    let (category, hits, fruit, has, grouped) = work?;
    assert_eq!(category, "keyword");
    assert_eq!(hits.hits()[0].document.source["title"], "Alpha Guide");
    assert_eq!(hits.hits()[0].document.source["package_marker"], "registered");
    assert_eq!(fruit.len(), 1);
    assert_eq!(fruit[0].document.id.as_deref(), Some("alpha"));
    assert_eq!(has, (true, false));
    assert_eq!(grouped["authors"][0]["_source"], json!({"author":"Ada"}));
    assert_eq!(grouped["fruit"][0]["_id"], "alpha");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable Elasticsearch endpoint in SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_collection_and_search_contract() {
    live_contract("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch).await;
}

#[tokio::test]
#[ignore = "requires a disposable OpenSearch endpoint in SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_collection_and_search_contract() {
    live_contract("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch).await;
}

async fn live_contract(variable: &str, engine: Engine) {
    let endpoint = std::env::var(variable).expect("set the disposable engine endpoint");
    let client = Client::new(&endpoint, engine).unwrap();
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let index = format!("sigmie-rust-parity-{}-{time}", std::process::id());
    let alias = format!("{index}-read");

    // IndexActionsTest::index_exists
    // IndexActionsTest::test_audit_index_lookup_with_no_wildcard_matches_returns_null
    assert!(!client.index_exists(&index).await.unwrap());
    assert_eq!(client.get_index(&format!("{index}*")).await.unwrap(), None);
    // Elasticsearch's unsigned_long mapper has no field-level coerce option.
    let mut serial = json!({"type":"unsigned_long"});
    if engine == Engine::OpenSearch {
        serial["coerce"] = json!(false);
    }
    client
        .create_index(
            &index,
            &json!({ "number_of_shards": 1, "number_of_replicas": 0, "refresh_interval": "-1" }),
            &json!({ "properties": {
                "title": { "type": "keyword" },
                "rank": { "type": "integer" },
                "serial": serial,
                "visible": { "type": "boolean" },
                "group": { "type": "keyword" },
            }}),
        )
        .await
        .unwrap();

    let check_client = client.clone();
    let check_name = index.clone();
    let result = tokio::spawn(async move { check_index(&check_client, &check_name, &alias).await }).await;
    // The test only deletes the exact index it created successfully above.
    let cleanup = client.delete_index(&index).await;
    result.unwrap().unwrap();
    cleanup.unwrap();
    assert!(!client.index_exists(&index).await.unwrap());
}

async fn check_index(client: &Client, index: &str, alias: &str) -> Result<(), sigmie::engine::Error> {
    assert!(client.index_exists(index).await?);
    let indices = client.list_indices(index).await?;
    assert_eq!(indices[0]["index"], index);

    // IndexActionsTest::test_audit_index_collection_uses_the_filtered_alias
    let collection = client.collection(index);
    client
        .update_aliases(&[AliasAction::Add {
            index: index.into(),
            alias: alias.into(),
            options: json!({ "filter": { "term": { "visible": true } } }),
        }])
        .await?;
    assert!(client.alias_exists(alias).await?);
    assert!(client.get_alias(alias).await?.unwrap()[index]["aliases"][alias].is_object());

    let writes = collection
        .merge(&[
            Document::new(json!({ "title": "Star", "rank": 3, "group": "B", "visible": true })).with_id("star"),
            Document::new(json!({ "title": "Alien", "rank": 1, "group": "A", "visible": false })).with_id("."),
            Document::new(json!({ "title": "Moon", "rank": 2, "group": "A", "visible": true })),
        ])
        .await?;
    let generated = writes.items[2].id.as_deref().unwrap();
    assert_eq!(writes.items[2].index.as_deref(), Some(index));
    collection.refresh().await?;
    assert_eq!(collection.count().await?, 3);
    assert_eq!(client.collection(alias).count().await?, 2);
    let by_id = collection.to_array().await?;
    assert_eq!(by_id.get("star").unwrap().source["title"], "Star");
    assert_eq!(by_id.get(".").unwrap().source["title"], "Alien");
    assert_eq!(by_id.get(generated).unwrap().source["title"], "Moon");

    assert_eq!(
        collection.only(["title"]).get("star").await?.unwrap().source,
        json!({ "title": "Star" })
    );
    let collection = client.collection(index);
    assert!(collection.has(".").await?);
    assert_eq!(collection.get(".").await?.unwrap().source["title"], "Alien");

    // AliveCollectionTest::test_document_update_accepts_dot_only_ids
    for id in [".", ".."] {
        if id == ".." {
            collection
                .add(Document::new(json!({ "title": "Before" })).with_id(id))
                .await?;
        }
        let updated = client
            .update_document(index, id, &json!({ "doc": { "title": "After" } }), Refresh::None)
            .await?;
        assert_eq!(updated["result"], "updated");
        assert_eq!(updated["_id"], id);
        assert_eq!(collection.get(id).await?.unwrap().source["title"], "After");
        if id == ".." {
            assert!(collection.remove(id).await?);
        }
    }

    // MultiSearchTest::test_empty_raw_query_matches_all_documents
    let results = client
        .multi_search(&[
            MultiSearchRequest::new(index, json!({})),
            MultiSearchRequest::new(alias, json!({ "query": { "term": { "title": "Star" } } })),
        ])
        .await?;
    assert_eq!(results[0].total().unwrap().value, 3);
    assert_eq!(results[1].hits()?[0].document.id.as_deref(), Some("star"));

    let mut ids = Vec::new();
    client
        .scan(index, &json!({ "size": 1, "sort": [{ "rank": "asc" }] }), "1m", |hit| {
            ids.push(hit.document.id.unwrap());
            std::ops::ControlFlow::Continue(())
        })
        .await?;
    assert_eq!(ids, [".", generated, "star"]);

    let mut groups = Vec::new();
    client
        .scan(
            index,
            &json!({
                "size": 1,
                "sort": [{ "group": "asc" }],
                "collapse": { "field": "group" }
            }),
            "1m",
            |hit| {
                groups.push(hit.fields["group"][0].as_str().unwrap().to_owned());
                std::ops::ControlFlow::Continue(())
            },
        )
        .await?;
    assert_eq!(groups, ["A", "B"]);

    assert_eq!(collection.take(1).await?.len(), 1);
    assert_eq!(collection.take(-2).await?.len(), 2);

    let patched = Document::new(json!({ "title": "Moonrise" })).with_id(generated);
    collection.merge(&[patched]).await?;
    let moon = collection.get(generated).await?.unwrap();
    assert_eq!(moon.source["title"], "Moonrise");
    assert_eq!(moon.source["rank"], 2);

    assert!(collection.remove(".").await?);
    assert!(!collection.remove_many(&["missing"]).await?);

    // AliveCollectionTest::test_clear_removes_writes_before_the_next_refresh
    collection.add(Document::new(json!({ "title": "Pending" }))).await?;
    collection.with_refresh(Refresh::Immediate).clear().await?;
    assert_eq!(client.collection(index).count().await?, 0);

    let props = Properties::new([
        Field::raw("serial", json!({"type":"unsigned_long","coerce":false})),
        Field::new("title", "keyword"),
    ]);
    let catalog = SigmieIndex::new(client.clone(), index, props)?;
    catalog
        .merge(
            &[Document::new(json!({"serial":u64::MAX})).with_id("serial")],
            Refresh::Immediate,
        )
        .await?;
    let mut doc = catalog.collect().get("serial").await?.unwrap();
    doc.source["title"] = json!("from get");
    catalog.merge(&[doc], Refresh::Immediate).await?;

    let result = catalog.search("").get().await?;
    let mut doc = result.hits()[0].document.clone();
    assert_eq!(doc.source, json!({"serial":u64::MAX,"title":"from get"}));
    assert_eq!(result.php()["hits"][0]["_source"]["serial"], u64::MAX.to_string());
    doc.source["title"] = json!("from search");
    catalog.merge(&[doc], Refresh::Immediate).await?;
    let stored = client.get_document(index, "serial").await?.unwrap();
    assert_eq!(stored.source, json!({"serial":u64::MAX,"title":"from search"}));
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable Elasticsearch endpoint in SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_index_lifecycle() {
    live_lifecycle("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch).await;
}

#[tokio::test]
#[ignore = "requires a disposable OpenSearch endpoint in SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_index_lifecycle() {
    live_lifecycle("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch).await;
}

#[derive(Clone, Copy, Debug)]
enum UpdateInterruption {
    AfterClaim,
    AfterWriteBlock,
    BeforeCutover,
    AfterCutover,
    AfterDelete,
    BeforeSubmit,
    AfterSubmit,
    LostReply,
    MissingResult,
    Poll,
}

#[tokio::test]
#[ignore = "requires a disposable Elasticsearch endpoint in SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_facade_recovers_interrupted_update() {
    for interruption in [
        UpdateInterruption::AfterClaim,
        UpdateInterruption::AfterWriteBlock,
        UpdateInterruption::BeforeCutover,
    ] {
        check_facade_update_recovery("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch, interruption).await;
    }
}

#[tokio::test]
#[ignore = "requires a disposable Elasticsearch endpoint in SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_facade_recovers_applied_cutover() {
    check_facade_update_recovery(
        "SIGMIE_TEST_ELASTICSEARCH",
        Engine::Elasticsearch,
        UpdateInterruption::AfterCutover,
    )
    .await;
    check_facade_update_recovery(
        "SIGMIE_TEST_ELASTICSEARCH",
        Engine::Elasticsearch,
        UpdateInterruption::AfterDelete,
    )
    .await;
    check_facade_update_recovery(
        "SIGMIE_TEST_ELASTICSEARCH",
        Engine::Elasticsearch,
        UpdateInterruption::Poll,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires a disposable OpenSearch endpoint in SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_facade_recovers_interrupted_update() {
    for interruption in [
        UpdateInterruption::AfterClaim,
        UpdateInterruption::AfterWriteBlock,
        UpdateInterruption::BeforeCutover,
        UpdateInterruption::AfterCutover,
        UpdateInterruption::AfterDelete,
        UpdateInterruption::Poll,
    ] {
        check_facade_update_recovery("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch, interruption).await;
    }
}

#[tokio::test]
#[ignore = "requires a disposable Elasticsearch endpoint in SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_index_lifecycle_recovers_settings_before_retirement() {
    use sigmie::engine::IndexDefinition;

    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap();
    let engine = Engine::Elasticsearch;
    let client = Client::new(&endpoint, engine).unwrap();
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let alias = format!("sigmie-rust-interrupted-settings-{nonce}");
    let initial = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
    let desired = initial.clone().with_setting("blocks.read_only", json!(true)).unwrap();
    let source = client.create_managed_index(&alias, &initial).await.unwrap();
    let interrupt = Client::new(&endpoint, engine)
        .unwrap()
        .with_request_customizer(|request| {
            let body = request.body().and_then(reqwest::Body::as_bytes);
            if request.url().path().ends_with("/_settings")
                && body.is_some_and(|body| body == br#"{"index":{"blocks.read_only":true}}"#)
            {
                return Err(Error::InvalidInput("interrupted metadata restoration"));
            }
            Ok(())
        });
    assert!(matches!(
        interrupt.upsert_index(&alias, &desired).await,
        Err(Error::InvalidInput(_))
    ));
    let promoted = client.managed_index(&alias).await.unwrap().unwrap();
    assert!(client.index_exists(&source.metadata().name).await.unwrap());
    assert!(!desired.matches(&promoted.metadata().raw));
    assert!(matches!(
        client.upsert_index(&alias, &initial).await,
        Err(Error::Lifecycle(_))
    ));
    let fresh = Client::new(&endpoint, engine).unwrap();
    let recovered = fresh.upsert_index(&alias, &desired).await.unwrap();
    assert_eq!(recovered.metadata().name, promoted.metadata().name);
    assert!(desired.matches(&recovered.metadata().raw));
    assert!(!client.index_exists(&source.metadata().name).await.unwrap());
    fresh
        .put_index_settings(&recovered.metadata().name, &json!({"index":{"blocks.read_only":false}}))
        .await
        .unwrap();
    recovered.delete().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn blocking_update_allows_admin_unblocking_after_completion() {
    use sigmie::engine::IndexDefinition;

    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        let client = Client::new(&std::env::var(variable).unwrap(), engine).unwrap();
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let alias = format!("sigmie-rust-admin-unblock-{nonce}");
        let initial = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
        let read_only = initial.clone().with_setting("blocks.read_only", json!(true)).unwrap();
        client.create_managed_index(&alias, &initial).await.unwrap();
        let blocked = client.upsert_index(&alias, &read_only).await.unwrap();
        client
            .put_index_settings(&alias, &json!({"index":{"blocks.read_only":false}}))
            .await
            .unwrap();
        let next = client.upsert_index(&alias, &initial).await;
        client
            .managed_index(&alias)
            .await
            .unwrap()
            .unwrap()
            .delete()
            .await
            .unwrap();
        assert_ne!(next.unwrap().metadata().name, blocked.metadata().name);
    }
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn blocking_update_discards_an_unclaimed_replacement_after_a_gateway_error() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use sigmie::engine::IndexDefinition;

    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        let endpoint = std::env::var(variable).unwrap();
        let client = Client::new(&endpoint, engine).unwrap();
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let alias = format!("sigmie-rust-replacement-gateway-{nonce}");
        let definition = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
        let source = client.create_managed_index(&alias, &definition).await.unwrap();
        let (gateway, server) = loopback::serve_requests(2, |request| {
            let status = if request.line.starts_with("POST /_reindex?") {
                200
            } else {
                502
            };
            (status, "", b"{}".to_vec())
        });
        let gateway_port = reqwest::Url::parse(&gateway).unwrap().port();
        let claims = AtomicUsize::new(0);
        let fault = Client::new(&endpoint, engine)
            .unwrap()
            .with_request_customizer(move |request| {
                match request.url().path() {
                    "/_reindex" => request.url_mut().set_port(gateway_port).unwrap(),
                    "/_aliases" if claims.fetch_add(1, Ordering::SeqCst) == 1 => {
                        request.url_mut().set_port(gateway_port).unwrap();
                    }
                    _ => {}
                }
                Ok(())
            });
        let error = fault.upsert_index(&alias, &definition).await.err().unwrap();
        assert_eq!(error.status(), Some(502));
        server.join().unwrap();
        let generations = client.list_indices(&format!("{alias}_*")).await.unwrap().len();
        assert!(source.collection().add(Document::new(json!({}))).await.is_err());
        client
            .upsert_index(&alias, &definition)
            .await
            .unwrap()
            .delete()
            .await
            .unwrap();
        assert_eq!(generations, 2, "a rejected replacement claim leaked a generation");
    }
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn blocking_update_rolls_back_a_structured_submission_error() {
    use sigmie::engine::IndexDefinition;

    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        let endpoint = std::env::var(variable).unwrap();
        let client = Client::new(&endpoint, engine).unwrap();
        let definition = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
        for (status, kind) in [
            (429, "es_rejected_execution_exception"),
            (500, "internal_server_error"),
            (503, "master_not_discovered_exception"),
        ] {
            let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let alias = format!("sigmie-rust-overloaded-{nonce}");
            let source = client.create_managed_index(&alias, &definition).await.unwrap();
            let (overloaded, server) = loopback::serve_requests(1, move |_| {
                (status, "", json!({"error":{"type":kind}}).to_string().into_bytes())
            });
            let port = reqwest::Url::parse(&overloaded).unwrap().port();
            let fault = Client::new(&endpoint, engine)
                .unwrap()
                .with_http_errors(status == 503)
                .with_request_customizer(move |request| {
                    if request.url().path() == "/_reindex" {
                        request.url_mut().set_port(port).unwrap();
                    }
                    Ok(())
                });
            let error = fault.upsert_index(&alias, &definition).await.err().unwrap();
            let write = source.collection().add(Document::new(json!({"ok":true}))).await;
            let generations = client.list_indices(&format!("{alias}_*")).await.unwrap();
            assert_eq!(error.status(), Some(status));
            server.join().unwrap();
            write.unwrap();
            assert_eq!(generations.len(), 1);
            source.delete().await.unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn blocking_update_cancels_the_matching_stale_task_after_fencing() {
    check_known_stale_task(false).await;
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn blocking_update_fences_and_cancels_after_checkpoint_failure() {
    check_known_stale_task(true).await;
}

async fn check_known_stale_task(checkpoint_failure: bool) {
    use std::sync::{Arc, Mutex};

    use sigmie::engine::IndexDefinition;

    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        let endpoint = std::env::var(variable).unwrap();
        let client = Client::new(&endpoint, engine).unwrap();
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let alias = format!("sigmie-rust-stale-task-{nonce}");
        let definition =
            IndexDefinition::new(&json!({"number_of_replicas":0,"max_result_window":1}), &json!({})).unwrap();
        let source = client.create_managed_index(&alias, &definition).await.unwrap();
        let documents = source.collection().with_refresh(Refresh::Immediate);
        for id in ["first", "second"] {
            documents
                .add(Document::new(json!({"title":id})).with_id(id))
                .await
                .unwrap();
        }
        let stale_task = Arc::new(Mutex::new(None::<String>));
        let stale_copy = Arc::new(Mutex::new(None::<String>));
        let (task, copy) = (stale_task.clone(), stale_copy.clone());
        let fault = Client::new(&endpoint, engine)
            .unwrap()
            .with_request_customizer(move |request| {
                let path = request.url().path();
                let mut task = task.lock().unwrap();
                if path == "/_reindex" && task.is_none() {
                    let body: serde_json::Value =
                        serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
                    *copy.lock().unwrap() = Some(body["dest"]["index"].as_str().unwrap().into());
                    request
                        .url_mut()
                        .query_pairs_mut()
                        .append_pair("requests_per_second", "0.2");
                } else if path.ends_with("/_mapping") && task.is_none() {
                    let body = request.body_mut().as_mut().unwrap();
                    let mut mapping: serde_json::Value = serde_json::from_slice(body.as_bytes().unwrap()).unwrap();
                    let record = mapping["_meta"]["_sigmie_update"].as_object_mut().unwrap();
                    let id = record.remove("task").unwrap();
                    if checkpoint_failure {
                        *task = Some(format!("/_tasks/{}", id.as_str().unwrap()));
                        return Err(Error::InvalidInput("checkpoint write failed"));
                    }
                    // Model a stale mapping snapshot while the submitting client still knows the task ID.
                    *body = reqwest::Body::from(mapping.to_string());
                } else if path.starts_with("/_tasks/") && task.is_none() {
                    *task = Some(path.to_owned());
                    return Err(Error::InvalidResponse("lost task result"));
                }
                Ok(())
            });
        let result = fault.upsert_index(&alias, &definition).await;
        let task_path = stale_task.lock().unwrap().take().unwrap();
        let task_url = format!("{endpoint}{task_path}");
        wait_for_reindex(&task_url).await;
        let task = reqwest::get(&task_url)
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        let copy = stale_copy.lock().unwrap().take().unwrap();
        assert_cancelled_copy(&task);
        assert!(client.resolve_index(&copy).await.unwrap().is_none());
        let updated = if checkpoint_failure {
            assert!(matches!(result, Err(Error::InvalidInput("checkpoint write failed"))));
            documents
                .add(Document::new(json!({"title":"writable"})).with_id("third"))
                .await
                .unwrap();
            assert_eq!(client.list_indices(&format!("{alias}_*")).await.unwrap().len(), 1);
            client.upsert_index(&alias, &definition).await.unwrap()
        } else {
            result.unwrap()
        };
        assert_eq!(
            updated.collection().count().await.unwrap(),
            if checkpoint_failure { 3 } else { 2 }
        );
        updated.delete().await.unwrap();
    }
}

fn assert_cancelled_copy(task: &serde_json::Value) {
    assert!(
        task["task"]["cancelled"] == true || !task["response"]["canceled"].is_null(),
        "the matching stale task was not cancelled: {task}"
    );
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn blocking_update_cancels_a_recorded_legacy_physical_task() {
    use std::sync::{Arc, Mutex};

    use sigmie::engine::IndexDefinition;

    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        let endpoint = std::env::var(variable).unwrap();
        let client = Client::new(&endpoint, engine).unwrap();
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let alias = format!("sigmie-rust-legacy-copy-{nonce}");
        let definition =
            IndexDefinition::new(&json!({"number_of_replicas":0,"max_result_window":1}), &json!({})).unwrap();
        let source = client.create_managed_index(&alias, &definition).await.unwrap();
        let documents = source.collection().with_refresh(Refresh::Immediate);
        for id in ["first", "second"] {
            documents
                .add(Document::new(json!({"title":id})).with_id(id))
                .await
                .unwrap();
        }
        let destination = Mutex::new(String::new());
        let checkpoint = Arc::new(Mutex::new(None));
        let recorded = Arc::clone(&checkpoint);
        let interrupted = Client::new(&endpoint, engine)
            .unwrap()
            .with_request_customizer(move |request| {
                let path = request.url().path();
                if path.starts_with("/_tasks/") {
                    return Err(Error::InvalidInput("stop before polling"));
                }
                if path == "/_reindex" {
                    let body = request.body_mut().as_mut().unwrap();
                    let mut copy: serde_json::Value = serde_json::from_slice(body.as_bytes().unwrap()).unwrap();
                    copy["dest"]["index"] = json!(*destination.lock().unwrap());
                    *body = reqwest::Body::from(copy.to_string());
                    request
                        .url_mut()
                        .set_query(Some("wait_for_completion=false&refresh=true&requests_per_second=0.2"));
                } else if request.method() == reqwest::Method::PUT
                    && let Some(bytes) = request.body().and_then(reqwest::Body::as_bytes)
                {
                    let body: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                    if path.ends_with("/_mapping") {
                        *recorded.lock().unwrap() = Some(body["_meta"].clone());
                    }
                    if let Some(name) = body["mappings"]["_meta"]["_sigmie_update"]["dest"].as_str() {
                        *destination.lock().unwrap() = name.into();
                    }
                }
                Ok(())
            });
        assert!(matches!(
            interrupted.upsert_index(&alias, &definition).await,
            Err(Error::InvalidInput("stop before polling"))
        ));
        let generations = client.get_index(&format!("{alias}_*")).await.unwrap().unwrap();
        let (generation, raw) = generations
            .as_object()
            .unwrap()
            .iter()
            .find(|(name, _)| *name != &source.metadata().name)
            .unwrap();
        // Construct the legacy record from the acknowledged checkpoint, including the actual engine task ID.
        let mut meta = checkpoint
            .lock()
            .unwrap()
            .take()
            .expect("reindex task was checkpointed");
        let task = meta["_sigmie_update"]["task"].as_str().unwrap().to_owned();
        meta["_sigmie_update"]["fenced"] = json!(false);
        client
            .put_index_mapping(generation, &json!({"_meta":meta}))
            .await
            .unwrap();
        let copy = raw["aliases"]
            .as_object()
            .unwrap()
            .keys()
            .find(|alias| alias.starts_with(".sigmie-update-copy-"))
            .unwrap();
        client.delete_alias(generation, copy).await.unwrap();
        let recovered = client.upsert_index(&alias, &definition).await.unwrap();
        assert_eq!(recovered.collection().count().await.unwrap(), 2);
        assert!(client.index_exists(generation).await.unwrap());
        let task_url = format!("{endpoint}/_tasks/{task}");
        wait_for_reindex(&task_url).await;
        let task = reqwest::get(&task_url)
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        client.delete_index(generation).await.unwrap();
        recovered.delete().await.unwrap();
        assert_cancelled_copy(&task);
    }
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn fresh_facade_recovers_an_unsubmitted_copy() {
    check_lost_task(UpdateInterruption::BeforeSubmit).await;
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn fresh_facade_recovers_a_running_copy_without_a_task_id() {
    check_lost_task(UpdateInterruption::AfterSubmit).await;
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn fresh_facade_recovers_a_missing_task_result() {
    check_lost_task(UpdateInterruption::MissingResult).await;
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn blocking_update_recovers_a_lost_submission_reply_in_the_same_call() {
    check_lost_task(UpdateInterruption::LostReply).await;
}

async fn check_lost_task(interruption: UpdateInterruption) {
    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        check_facade_update_recovery(variable, engine, interruption).await;
    }
}

async fn wait_for_reindex(task_url: &str) {
    let http = reqwest::Client::new();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let response = http.get(task_url).send().await.unwrap();
            let status = response.status();
            let task = response.json::<serde_json::Value>().await.unwrap();
            if task["completed"] == true {
                return;
            }
            assert!(status.is_success(), "task lookup failed: {task}");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("original reindex did not finish");
}

async fn check_facade_update_recovery(variable: &str, engine: Engine, interruption: UpdateInterruption) {
    use std::sync::atomic::{AtomicBool, Ordering};

    use UpdateInterruption::*;
    use sigmie::engine::IndexDefinition;

    let endpoint = std::env::var(variable).unwrap();
    let client = Client::new(&endpoint, engine).unwrap();
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let namespace = format!("sigmie-rust-interrupted-{nonce}");
    let alias = format!("{namespace}-{}", format!("{interruption:?}").to_lowercase());
    let properties = Properties::new([Field::new("title", "keyword")]);
    let index = || {
        let mut index = SigmieIndex::new(Client::new(&endpoint, engine).unwrap(), &alias, properties.clone()).unwrap();
        index.replicas = 0;
        index
    };
    let original = index().create().await.unwrap();
    let source = original.metadata().name.clone();
    original
        .collection()
        .with_refresh(Refresh::Immediate)
        .add(Document::new(json!({"title":"kept"})).with_id("original"))
        .await
        .unwrap();
    if matches!(
        interruption,
        Poll | BeforeSubmit | AfterSubmit | MissingResult | LostReply
    ) {
        client
            .put_index_settings(&source, &json!({"max_result_window":1}))
            .await
            .unwrap();
        original
            .collection()
            .with_refresh(Refresh::Immediate)
            .add(Document::new(json!({"title":"also kept"})).with_id("second"))
            .await
            .unwrap();
    }
    if !matches!(interruption, AfterClaim | AfterWriteBlock) {
        client.block_writes(&source).await.unwrap();
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let forwarded_endpoint = endpoint.clone();
    let proxy = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = stream.into_std().unwrap();
        stream.set_nonblocking(false).unwrap();
        let (stream, request) = tokio::task::spawn_blocking(move || {
            let request = loopback::read_request(&mut stream);
            (stream, request)
        })
        .await
        .unwrap();
        let response = if matches!(
            interruption,
            AfterClaim | AfterWriteBlock | AfterCutover | AfterDelete | AfterSubmit | LostReply
        ) {
            let mut line = request.line.split_whitespace();
            let method = line.next().unwrap().parse().unwrap();
            let path = line.next().unwrap();
            let http = reqwest::Client::new();
            let mut forward = http.request(method, format!("{forwarded_endpoint}{path}"));
            if !request.body.is_empty() {
                forward = forward.json(&request.json());
            }
            let response = forward.send().await.unwrap().error_for_status().unwrap();
            let result = response.json::<serde_json::Value>().await.unwrap();
            if matches!(interruption, AfterSubmit) {
                json!({"task":result["task"],"copy_alias":request.json()["dest"]["index"]})
            } else {
                result
            }
        } else if matches!(interruption, MissingResult) {
            json!(request.line.split_whitespace().nth(1).unwrap().to_owned())
        } else {
            serde_json::Value::Null
        };
        (stream, response)
    });
    let observed = AtomicBool::new(false);
    let fault_client = Client::new(&endpoint, engine)
        .unwrap()
        .with_request_customizer(move |request| {
            let path = request.url().path();
            let cutover = path == "/_aliases"
                && request
                    .body()
                    .and_then(reqwest::Body::as_bytes)
                    .is_some_and(|body| String::from_utf8_lossy(body).contains(".sigmie-retired-"));
            let interrupt = match interruption {
                AfterClaim => path == "/_aliases",
                AfterWriteBlock => path.ends_with("/_block/write"),
                BeforeCutover | AfterCutover => cutover,
                AfterDelete => request.method() == reqwest::Method::DELETE,
                BeforeSubmit | AfterSubmit | LostReply => path == "/_reindex",
                Poll | MissingResult => path.starts_with("/_tasks/"),
            };
            if matches!(
                interruption,
                Poll | BeforeSubmit | AfterSubmit | MissingResult | LostReply
            ) && path == "/_reindex"
            {
                request
                    .url_mut()
                    .query_pairs_mut()
                    .append_pair("requests_per_second", "1");
            }
            if interrupt && !observed.swap(true, Ordering::SeqCst) {
                request.url_mut().set_port(Some(proxy_port)).unwrap();
            }
            Ok(())
        });
    let mut failing = SigmieIndex::new(fault_client, &alias, properties.clone()).unwrap();
    failing.replicas = 0;
    let running = tokio::spawn(async move { failing.update().await });
    let (connection, response) = tokio::time::timeout(std::time::Duration::from_secs(30), proxy)
        .await
        .expect("update did not reach the interruption")
        .unwrap();
    if matches!(interruption, BeforeSubmit | AfterSubmit | MissingResult) {
        running.abort();
        assert!(matches!(running.await, Err(error) if error.is_cancelled()));
        drop(connection);
    } else {
        drop(connection);
        let result = running.await.unwrap();
        if matches!(interruption, LostReply) {
            let recovered = result.expect("update must reconcile a missing reply in the same call");
            assert_eq!(recovered.collection().count().await.unwrap(), 2);
            assert_eq!(
                recovered.collection().get("second").await.unwrap().unwrap().source["title"],
                "also kept"
            );
            assert_eq!(client.list_indices(&format!("{alias}_*")).await.unwrap().len(), 1);
            recovered.delete().await.unwrap();
            return;
        }
        assert!(result.is_err(), "update reported success after {interruption:?}");
    }
    let current = client.managed_index(&alias).await.unwrap().unwrap();
    if matches!(interruption, AfterClaim | AfterWriteBlock) {
        assert_eq!(current.metadata().name, source);
        assert_eq!(current.metadata().raw["aliases"].as_object().unwrap().len(), 1);
        original
            .collection()
            .add(Document::new(json!({"title":"writable"})))
            .await
            .unwrap();
        let targets = client.get_index(&format!("{alias}_*")).await.unwrap().unwrap();
        for name in targets.as_object().unwrap().keys() {
            client.delete_index(name).await.unwrap();
        }
        return;
    }
    let cutover_applied = matches!(interruption, AfterCutover | AfterDelete);
    assert_eq!(current.metadata().name != source, cutover_applied);
    if cutover_applied {
        assert_eq!(response["acknowledged"], true);
        current
            .collection()
            .with_refresh(Refresh::Immediate)
            .add(Document::new(json!({"title":"written after cutover"})).with_id("live-write"))
            .await
            .unwrap();
    }
    if !matches!(interruption, AfterDelete) {
        assert_eq!(
            client.resolve_index(&source).await.unwrap().unwrap().raw["settings"]["index"]["blocks"]["write"],
            "true"
        );
    }
    let before_retry = client.get_index(&format!("{alias}_*")).await.unwrap().unwrap();
    let before_retry = before_retry.as_object().unwrap();
    assert_eq!(
        before_retry.len(),
        if matches!(interruption, AfterDelete) { 1 } else { 2 }
    );
    let different = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
    assert!(matches!(
        client.upsert_index(&alias, &different).await,
        Err(Error::Lifecycle(_))
    ));
    assert_eq!(
        client.list_indices(&format!("{alias}_*")).await.unwrap().len(),
        before_retry.len()
    );

    if matches!(interruption, MissingResult) {
        let task_path = response.as_str().unwrap().split('?').next().unwrap();
        let http = reqwest::Client::new();
        let task_url = format!("{endpoint}{task_path}");
        wait_for_reindex(&task_url).await;
        let id = task_path.strip_prefix("/_tasks/").unwrap();
        http.delete(format!("{endpoint}/.tasks/_doc/{id}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(http.get(&task_url).send().await.unwrap().status(), 404);
    }
    if matches!(interruption, AfterDelete) {
        let aliases = current.metadata().raw["aliases"].as_object().unwrap();
        let marker = aliases
            .keys()
            .find_map(|name| name.strip_prefix(".sigmie-update-finish-"))
            .unwrap();
        client
            .put_index(
                &source,
                &json!({
                    "settings":{"number_of_replicas":0},
                    "aliases":{(format!(".sigmie-retired-{marker}")):{"is_hidden":true}},
                }),
            )
            .await
            .unwrap();
        client
            .collection(&source)
            .with_refresh(Refresh::Immediate)
            .add(Document::new(json!({"title":"replacement"})).with_id("replacement"))
            .await
            .unwrap();
        client.block_writes(&source).await.unwrap();
    }

    // Pause a competing recovery just before it claims the abandoned copy.
    let contender = if matches!(interruption, AfterSubmit) {
        let (ready, claimed) = tokio::sync::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let gate = std::sync::Mutex::new(Some((ready, resume)));
        let competing = Client::new(&endpoint, engine)
            .unwrap()
            .with_request_customizer(move |request| {
                if request.url().path() == "/_aliases"
                    && let Some((ready, resume)) = gate.lock().unwrap().take()
                {
                    ready.send(()).unwrap();
                    resume.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
                }
                Ok(())
            });
        let mut facade = SigmieIndex::new(competing, &alias, properties.clone()).unwrap();
        facade.replicas = 0;
        let thread = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(facade.update())
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), claimed)
            .await
            .unwrap()
            .unwrap();
        Some((release, thread))
    } else {
        None
    };
    let recovered = index()
        .update()
        .await
        .expect("fresh facade must finish the same update");
    if let Some((release, thread)) = contender {
        release.send(()).unwrap();
        assert!(thread.join().unwrap().is_err(), "a superseded claim reported success");
    }
    assert_ne!(recovered.metadata().name, source);
    if !matches!(interruption, BeforeSubmit | AfterSubmit | MissingResult) {
        assert!(before_retry.contains_key(&recovered.metadata().name));
    }
    assert_eq!(
        recovered.collection().get("original").await.unwrap().unwrap().source["title"],
        "kept"
    );
    if matches!(
        interruption,
        Poll | BeforeSubmit | AfterSubmit | MissingResult | LostReply
    ) {
        assert_eq!(recovered.collection().count().await.unwrap(), 2);
        assert_eq!(
            recovered.collection().get("second").await.unwrap().unwrap().source["title"],
            "also kept"
        );
    }
    if matches!(interruption, AfterSubmit) {
        let collection = recovered.collection().with_refresh(Refresh::Immediate);
        collection
            .replace(Document::new(json!({"title":"edited after recovery"})).with_id("second"))
            .await
            .unwrap();
        let original_task = response["task"].as_str().unwrap();
        wait_for_reindex(&format!("{endpoint}/_tasks/{original_task}")).await;
        let copy_alias = response["copy_alias"].as_str().unwrap();
        assert!(
            client.resolve_index(copy_alias).await.unwrap().is_none(),
            "the stale task recreated its hidden copy target as an index"
        );
        assert_eq!(
            collection.get("second").await.unwrap().unwrap().source["title"],
            "edited after recovery"
        );
    }
    if cutover_applied {
        assert_eq!(
            recovered.collection().get("live-write").await.unwrap().unwrap().source["title"],
            "written after cutover"
        );
    }
    if matches!(interruption, AfterDelete) {
        assert_eq!(
            client
                .collection(&source)
                .get("replacement")
                .await
                .unwrap()
                .unwrap()
                .source["title"],
            "replacement"
        );
        assert_eq!(
            client.resolve_index(&source).await.unwrap().unwrap().raw["settings"]["index"]["blocks"]["write"],
            "true"
        );
        client.delete_index(&source).await.unwrap();
    }
    assert!(!client.index_exists(&source).await.unwrap());
    assert_eq!(client.list_indices(&format!("{alias}_*")).await.unwrap().len(), 1);
    if matches!(interruption, BeforeCutover) {
        let manual = recovered.start_update(&index().definition().unwrap()).await.unwrap();
        assert!(matches!(index().update().await, Err(Error::Lifecycle(_))));
        assert_eq!(
            client.managed_index(&alias).await.unwrap().unwrap().metadata().name,
            recovered.metadata().name
        );
        let manual = manual.wait_and_finish(5).await.unwrap();
        assert_eq!(manual.collection().count().await.unwrap(), 1);
        manual.delete().await.unwrap();
        return;
    }
    recovered.delete().await.unwrap();
}

#[tokio::test]
#[ignore = "runs a reindex longer than the 30-second HTTP timeout on Elasticsearch"]
async fn elasticsearch_blocking_update_waits_for_a_slow_copy() {
    use sigmie::engine::IndexDefinition;

    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap();
    let engine = Engine::Elasticsearch;
    let client = Client::new(&endpoint, engine).unwrap();
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let alias = format!("sigmie-rust-slow-copy-{nonce}");
    let definition = IndexDefinition::new(&json!({"number_of_replicas":0,"max_result_window":1}), &json!({})).unwrap();
    let source = client.create_managed_index(&alias, &definition).await.unwrap();
    for id in ["one", "two"] {
        source
            .collection()
            .with_refresh(Refresh::Immediate)
            .add(Document::new(json!({"value":id})).with_id(id))
            .await
            .unwrap();
    }
    let slow = Client::new(&endpoint, engine)
        .unwrap()
        .with_request_customizer(|request| {
            if request.url().path() == "/_reindex" {
                request
                    .url_mut()
                    .query_pairs_mut()
                    .append_pair("requests_per_second", "0.03");
            }
            Ok(())
        });
    let started = std::time::Instant::now();
    let result = slow.upsert_index(&alias, &definition).await;
    assert!(started.elapsed().as_secs() >= 30);
    let updated = result.expect("blocking update timed out while the engine was still copying");
    assert_eq!(updated.collection().count().await.unwrap(), 2);
    assert!(!client.index_exists(&source.metadata().name).await.unwrap());
    updated.delete().await.unwrap();
}

async fn live_lifecycle(variable: &str, engine: Engine) {
    let endpoint = std::env::var(variable).expect("set the disposable engine endpoint");
    let client = Client::new(&endpoint, engine).unwrap();
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let namespace = format!("sigmie-rust-lifecycle-{}-{time}", std::process::id());
    let check_client = client.clone();
    let check_namespace = namespace.clone();
    let check = tokio::spawn(async move {
        check_external_update(&check_client, &check_namespace).await?;
        check_lifecycle(&check_client, &check_namespace).await?;
        check_rebuild_retries(&check_client, &check_namespace).await?;
        check_copy_conflicts(&check_client, &endpoint, &check_namespace).await
    })
    .await;
    // Uniquely named test resources. Delete only matching, individually resolved names.
    let pattern = format!("{namespace}*");
    let mut cleanup = Vec::new();
    if let Some(indices) = client.get_index(&pattern).await.unwrap() {
        for name in indices
            .as_object()
            .unwrap()
            .keys()
            .filter(|name| name.starts_with(&namespace))
        {
            let _ = client
                .put_index_settings(
                    name,
                    &json!({"index": {"blocks.read_only": false, "blocks.metadata": false}}),
                )
                .await;
            cleanup.push(client.delete_index(name).await);
        }
    }
    for suffix in ["pipeline", "final"] {
        let name = format!("{namespace}-{suffix}");
        if client.get_ingest_pipeline(&name).await.unwrap().is_some() {
            cleanup.push(client.delete_ingest_pipeline(&name).await);
        }
    }
    check.unwrap().unwrap();
    for result in cleanup {
        result.unwrap();
    }
}

async fn check_rebuild_retries(client: &Client, namespace: &str) -> Result<(), sigmie::engine::Error> {
    use sigmie::engine::IndexDefinition;

    // IndexUpdateTest::test_a_retried_finish_never_promotes_the_index_of_a_crashed_rebuild
    // IndexUpdateTest::rebuild_applies_properties_to_new_index
    let alias = format!("{namespace}-crashed");
    let definition = IndexDefinition::new(
        &json!({"number_of_replicas":0}),
        &json!({"properties":{"year":{"type":"integer"}}}),
    )?;
    let live = client
        .rebuild_index(&alias, &definition, 4, |docs| async move {
            docs.merge(
                &(1..=4)
                    .map(|id| Document::new(json!({"year":1950})).with_id(id.to_string()))
                    .collect::<Vec<_>>(),
            )
            .await
        })
        .await?;
    assert_eq!(live.metadata().raw["mappings"]["properties"]["year"]["type"], "integer");
    let first = client.start_rebuild(&alias, &definition).await?;
    client
        .rebuilding(&alias)
        .await?
        .unwrap()
        .collection()
        .merge(&[
            Document::new(json!({"year":1950})).with_id("1"),
            Document::new(json!({"year":1950})).with_id("2"),
        ])
        .await?;
    let second = client.start_rebuild(&alias, &definition).await?;
    assert_eq!(client.rebuilding(&alias).await?.unwrap().name(), second.name());
    assert!(!client.index_exists(first.name()).await?);
    assert!(client.rebuilding(&alias).await?.unwrap().finish(1).await.is_err());
    assert!(client.rebuilding(&alias).await?.is_none());
    assert_eq!(
        client.managed_index(&alias).await?.unwrap().metadata().name,
        live.metadata().name
    );
    assert_eq!(client.collection(&alias).count().await?, 4);
    // IndexAddressedTest::start_rebuild_restores_the_configured_replicas
    let alias = format!("{namespace}-replica-rebuild");
    let requested = definition.clone().with_setting("number_of_replicas", json!(1))?;
    let first = client.start_rebuild(&alias, &requested).await?;
    let second = client.start_rebuild(&alias, &requested).await?;
    assert_eq!(requested.settings()["number_of_replicas"], 1);
    assert!(!requested.settings().contains_key("refresh_interval"));
    assert!(!client.index_exists(first.name()).await?);
    let filling = client.resolve_index(second.name()).await?.unwrap();
    assert_eq!(filling.raw["settings"]["index"]["number_of_replicas"], "0");
    let promoted = second.finish(0).await?;
    assert_eq!(promoted.metadata().raw["settings"]["index"]["number_of_replicas"], "1");

    for suffix in ["MixedCase".to_owned(), "x".repeat(230)] {
        let case_prefix = namespace.rsplit('-').next().unwrap();
        let alias = format!("sr-{case_prefix}-{suffix}");
        let source = format!("{namespace}-named-source");
        client
            .create_index(&source, &json!({"number_of_replicas":0}), &json!({}))
            .await?;
        client.create_alias(&source, &alias).await?;
        let pending = client.start_rebuild(&alias, &definition).await?;
        let result: Result<(), sigmie::engine::Error> = async {
            let resumed = client.rebuilding(&alias).await?.unwrap();
            assert_eq!(resumed.name(), pending.name());
            assert_ne!(resumed.name(), alias);
            let promoted = resumed.finish(0).await?;
            assert_eq!(promoted.metadata().name, pending.name());
            assert!(!client.index_exists(&source).await?);
            Ok(())
        }
        .await;
        client.delete_indices(&[pending.name(), &source]).await?;
        result?;
    }
    Ok(())
}

async fn check_external_update(client: &Client, namespace: &str) -> Result<(), Error> {
    use sigmie::engine::{IndexDefinition, IndexUpdateTask};

    let alias = format!("{namespace}-external");
    let initial = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({}))?;
    let mut source = client.create_managed_index(&alias, &initial).await?;
    let collection = source.collection();
    collection
        .add(Document::new(json!({"title":"Moon"})).with_id("moon"))
        .await?;

    let bad = format!("{namespace}-external-bad");
    client
        .create_index(&bad, &json!({"number_of_replicas":0}), &json!({"dynamic":"strict"}))
        .await?;
    let source_name = source.metadata().name.clone();
    client.block_writes(&source_name).await?;
    client.refresh(&source_name).await?;
    let started = client
        .copy_documents(&source_name, &bad, false, Some("_none"), 100)
        .await?;
    let failed = json!({
        "source":source_name, "dest":bad, "old_alias":alias, "new_alias":alias,
        "requested_replicas":0, "task":started["task"],
    });
    let task = IndexUpdateTask::unpack(client.clone(), &failed)?;
    assert!(matches!(task.wait_and_finish(5).await, Err(Error::Engine(_))));
    assert_eq!(
        client.managed_index(&alias).await?.unwrap().metadata().name,
        source_name
    );
    collection
        .add(Document::new(json!({"title":"Sun"})).with_id("sun"))
        .await?;

    let owned = source.start_update(&initial).await?;
    assert!(matches!(task.is_completed().await, Err(Error::Engine(_))));
    let mut mistaken_owner = owned.pack();
    mistaken_owner["task"] = failed["task"].clone();
    let mistaken_owner = IndexUpdateTask::unpack(client.clone(), &mistaken_owner)?;
    assert!(matches!(mistaken_owner.is_completed().await, Err(Error::Engine(_))));
    let write = collection.add(Document::new(json!({"title":"blocked"}))).await;
    assert_eq!(write.unwrap_err().kind(), Some("cluster_block_exception"));
    source = owned.wait_and_finish(5).await?;

    let source_name = &source.metadata().name;
    client.block_writes(source_name).await?;
    client.refresh(source_name).await?;
    let partial = format!("{namespace}-external-partial");
    client
        .create_index(&partial, &json!({"number_of_replicas":0}), &json!({}))
        .await?;
    let started = client
        .reindex(
            &json!({"source":{"index":source_name},"dest":{"index":partial},"max_docs":1}),
            false,
        )
        .await?;
    let packed = json!({
        "source":source_name, "dest":partial, "old_alias":alias, "new_alias":alias,
        "requested_replicas":0, "task":started["task"],
    });
    let partial = IndexUpdateTask::unpack(client.clone(), &packed)?;
    assert!(matches!(partial.wait_and_finish(5).await, Err(Error::Lifecycle(_))));
    assert_eq!(
        client.managed_index(&alias).await?.unwrap().metadata().name,
        *source_name
    );

    let dest = format!("{namespace}-external-completed");
    client
        .create_index(&dest, &json!({"number_of_replicas":0}), &json!({}))
        .await?;
    let started = client
        .copy_documents(source_name, &dest, false, Some("_none"), 100)
        .await?;
    let packed = json!({
        "source":source_name, "dest":dest, "old_alias":alias, "new_alias":alias,
        "requested_replicas":0, "task":started["task"], "owns_update_lock":false,
    });
    let resumed = IndexUpdateTask::unpack(client.clone(), &packed)?;
    assert!(resumed.pack().get("owns_update_lock").is_none());
    assert_eq!(resumed.wait_and_finish(5).await?.metadata().name, dest);
    assert_eq!(resumed.finish().await?.metadata().name, dest);
    assert!(!client.index_exists(source_name).await?);
    assert_eq!(collection.get("moon").await?.unwrap().source["title"], "Moon");
    assert_eq!(collection.get("sun").await?.unwrap().source["title"], "Sun");
    Ok(())
}

async fn check_lifecycle(client: &Client, namespace: &str) -> Result<(), sigmie::engine::Error> {
    use sigmie::engine::{BulkOperation, IndexDefinition, IndexUpdateTask};

    let alias = format!("{namespace}-movies");
    let renamed = format!("{namespace}-renamed");
    let def = IndexDefinition::new(
        &json!({"index": {"number_of_shards": 1, "number_of_replicas": 0, "refresh_interval": "-1", "max_result_window": 2}}),
        &json!({"properties": {"title": {"type": "keyword"}, "visible": {"type": "boolean"}}}),
    )?;
    // IndexUpdateTest::index_upsert_creates_new_index_when_none_exists
    // IndexActionsTest::get_index
    // IndexActionsTest::create_index
    // IndexActionsTest::delete_index
    // IndexActionsTest::list_indices
    let created = client.upsert_index(&alias, &def).await?;
    let original = created.metadata().name.clone();
    assert!(def.matches(&created.metadata().raw));
    // IndexTest::raw
    assert!(
        created
            .metadata()
            .get("settings.index.uuid")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|uuid| !uuid.is_empty())
    );
    assert_eq!(original.strip_prefix(&format!("{alias}_")).unwrap().len(), 20);
    assert_eq!(
        client
            .create_managed_index_if_absent(&alias, &def)
            .await?
            .metadata()
            .name,
        original
    );
    assert_eq!(client.list_indices(&format!("{alias}_*")).await?.len(), 1);
    // IndexBuilderTest::creates_and_index_with_alias
    // IndexBuilderTest::cannot_create_index_with_existing_alias
    assert!(client.alias_exists(&alias).await?);
    assert!(client.create_managed_index(&alias, &def).await.is_err());
    assert_eq!(client.list_indices(&format!("{alias}_*")).await?.len(), 1);
    // IndexUpdateTest::test_lifecycle_update_refreshes_after_blocking
    // IndexUpdateTest::test_update_copies_an_index_with_a_small_result_window
    let collection = created.collection();
    collection
        .merge(&[
            Document::new(json!({"title":"one", "visible":true})).with_id("1"),
            Document::new(json!({"title":"two", "visible":false})).with_id("2"),
            Document::new(json!({"title":"three", "visible":true})).with_id("3"),
        ])
        .await?;
    // IndexUpdateTest::test_audit_index_update_keeps_the_filter_on_the_alias
    let filter = json!({"term": {"visible":true}});
    client
        .update_aliases(&[AliasAction::Add {
            index: original.clone(),
            alias: alias.clone(),
            options: json!({"filter":filter, "is_write_index":true}),
        }])
        .await?;
    let changed = IndexDefinition::new(
        &json!({"number_of_shards": 2, "index.number_of_replicas": 0, "refresh_interval": "2s"}),
        &json!({"properties": {"title": {"type": "keyword"}, "visible": {"type": "boolean"}, "year": {"type": "integer"}}}),
    )?;
    assert!(!changed.matches(&created.metadata().raw));
    // IndexUpdateTest::reindex_docs
    // IndexUpdateTest::delete_old_index
    // IndexUpdateTest::index_name
    // IndexUpdateTest::mappings
    // IndexUpdateTest::index_shards_and_replicas
    // IndexUpdateTest::index_upsert_updates_existing_index
    // IndexUpdateTest::test_lifecycle_update_swaps_the_alias_atomically
    let updated = client.upsert_index(&alias, &changed).await?;
    assert!(!client.index_exists(&original).await?);
    assert!(changed.matches(&updated.metadata().raw));
    assert_eq!(client.count(&updated.metadata().name, None).await?, 3);
    assert_eq!(collection.count().await?, 2);
    assert_eq!(updated.metadata().raw["aliases"][&alias]["filter"], filter);

    // IndexUpdateTest::test_an_unfinished_update_exclusively_owns_the_source_write_block
    // IndexUpdateTest::test_lifecycle_update_renames_the_alias_atomically
    // IndexUpdateTest::test_lifecycle_unpack_resumes_the_same_task
    // IndexUpdateTest::async_update
    // IndexUpdateTest::change_index_alias
    // IndexUpdateTest::update_index_wait_and_finish
    // IndexAddressedTest::test_collection_from_an_aliased_index_requires_the_alias_for_writes
    let task = updated.start_update_as(&renamed, &changed).await?;
    assert!(updated.start_update(&changed).await.is_err());
    let error = collection
        .add(Document::new(json!({"title":"blocked"})))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), Some("cluster_block_exception"));
    let task = IndexUpdateTask::unpack(client.clone(), &task.pack())?;
    let promoted = task.wait_and_finish(5).await?;
    assert_eq!(promoted.alias(), renamed);
    assert_eq!(promoted.metadata().name, task.destination());
    assert!(!client.index_exists(task.source()).await?);
    assert!(!client.alias_exists(&alias).await?);
    assert_eq!(promoted.collection().count().await?, 2);
    assert!(
        collection
            .add(Document::new(json!({"title":"no automatic index"})))
            .await
            .is_err()
    );
    assert!(!client.index_exists(&alias).await?);
    assert_eq!(task.finish().await?.metadata().name, task.destination());

    // IndexUpdateTest::test_lifecycle_rebuild_collection_requires_the_pending_alias_for_writes
    // IndexUpdateTest::rebuild_fills_from_separate_handles_and_finishes_once
    // IndexUpdateTest::rebuild_keeps_old_index_live_while_filling
    // IndexUpdateTest::rebuild_swaps_alias_and_deletes_old_index
    // IndexUpdateTest::test_audit_index_rebuild_returns_the_promoted_schema
    // IndexUpdateTest::test_lifecycle_resumed_rebuild_restores_configured_refresh_interval
    // IndexAddressedTest::a_declared_refresh_interval_survives_the_update
    let stale = client.start_rebuild(&renamed, &changed).await?;
    let current = client.start_rebuild(&renamed, &changed).await?;
    assert!(!client.index_exists(stale.name()).await?);
    // IndexUpdateTest::test_lifecycle_stale_rebuild_is_rejected_before_promotion
    assert!(stale.finish(0).await.is_err());
    assert!(stale.collection().add(Document::new(json!({}))).await.is_err());
    let resumed = client.rebuilding(&renamed).await?.unwrap();
    assert_eq!(current.name(), resumed.name());
    assert_eq!(promoted.collection().count().await?, 2);
    resumed
        .collection()
        .add(Document::new(json!({"title":"replacement", "visible":true})).with_id("new"))
        .await?;
    assert_eq!(current.count().await?, 1);
    let rebuilt = resumed.finish(1).await?;
    assert!(!client.index_exists(&promoted.metadata().name).await?);
    assert_eq!(rebuilt.collection().count().await?, 1);
    assert_eq!(rebuilt.metadata().raw["aliases"][&renamed]["filter"], filter);
    assert!(changed.matches(&rebuilt.metadata().raw));
    // IndexAddressedTest::finish_deletes_only_the_previous_index
    assert_eq!(
        client.resolve_index(&renamed).await?.unwrap().name,
        rebuilt.metadata().name
    );
    assert!(client.index_exists(rebuilt.metadata().name.as_str()).await?);
    // IndexUpdateTest::rebuilding_returns_null_without_a_pending_rebuild
    assert!(client.rebuilding(&renamed).await?.is_none());
    // IndexUpdateTest::test_lifecycle_repeated_finish_preserves_the_live_index
    assert_eq!(current.finish(1).await?.metadata().name, rebuilt.metadata().name);
    // IndexUpdateTest::test_lifecycle_abort_preserves_the_live_index
    current.abort().await?;
    assert!(client.index_exists(current.name()).await?);

    // IndexUpdateTest::rebuild_refuses_empty_index_and_keeps_old_one
    // IndexUpdateTest::rebuild_finish_refuses_fewer_than_min_documents
    let empty = client.start_rebuild(&renamed, &changed).await?;
    assert!(empty.finish(1).await.is_err());
    assert!(!client.index_exists(empty.name()).await?);
    assert_eq!(rebuilt.collection().count().await?, 1);

    // IndexUpdateTest::test_retiring_an_index_preserves_other_live_aliases
    let other = format!("{namespace}-other");
    client.create_alias(&rebuilt.metadata().name, &other).await?;
    let pending = client.start_rebuild(&renamed, &changed).await?;
    assert!(pending.finish(0).await.is_err());
    // IndexUpdateTest::rebuild_abort_drops_new_index_and_keeps_alias
    pending.abort().await?;
    assert!(!client.index_exists(pending.name()).await?);
    assert_eq!(client.count(&other, None).await?, 1);
    assert!(rebuilt.start_update(&changed).await.is_err());
    client.delete_alias(&rebuilt.metadata().name, &other).await?;

    // IndexUpdateTest::test_update_refuses_to_lose_fields_excluded_from_source
    let filtered_alias = format!("{namespace}-source-filter");
    let filtered_def = IndexDefinition::new(
        &json!({"number_of_replicas":0}),
        &json!({"_source":{"excludes":["secret"]}, "properties":{"secret":{"type":"keyword"}}}),
    )?;
    let mut filtered = client.create_managed_index(&filtered_alias, &filtered_def).await?;
    assert!(
        filtered
            .update(&changed)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("filtered _source")
    );
    assert_eq!(client.list_indices(&format!("{filtered_alias}_*")).await?.len(), 1);

    // IndexUpdateTest::test_lifecycle_update_rejects_disabled_source_before_allocating_a_destination
    let disabled_alias = format!("{namespace}-disabled-source");
    let disabled_def = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({"_source":{"enabled":false}}))?;
    let mut disabled = client.create_managed_index(&disabled_alias, &disabled_def).await?;
    assert!(
        disabled
            .update(&changed)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("disabled or filtered _source")
    );
    assert_eq!(client.list_indices(&format!("{disabled_alias}_*")).await?.len(), 1);

    // IndexUpdateTest::test_lifecycle_update_defers_the_final_ingest_pipeline_until_cutover
    // IndexUpdateTest::test_update_copies_documents_without_reapplying_the_default_pipeline
    let pipeline = format!("{namespace}-pipeline");
    let final_pipeline = format!("{namespace}-final");
    for (name, field) in [(&pipeline, "default_pipeline"), (&final_pipeline, "final_pipeline")] {
        client
            .put_ingest_pipeline(name, &json!({"processors":[{"set":{"field":field,"value":true}}]}))
            .await?;
    }
    let pipeline_alias = format!("{namespace}-pipeline-data");
    let mut source = client.create_managed_index(&pipeline_alias, &def).await?;
    source
        .collection()
        .add(Document::new(json!({"title":"before","visible":true})).with_id("old"))
        .await?;
    let with_pipeline = IndexDefinition::new(
        &json!({"number_of_replicas":0, "default_pipeline":pipeline, "final_pipeline":final_pipeline}),
        &json!({"properties":{"title":{"type":"keyword"}, "visible":{"type":"boolean"}}}),
    )?;
    let piped = source.update(&with_pipeline).await?;
    let old = piped.collection().get("old").await?.unwrap().source;
    assert_eq!(old, json!({"title":"before","visible":true}));
    piped
        .collection()
        .add(Document::new(json!({"title":"after","visible":true})).with_id("new"))
        .await?;
    let new = piped.collection().get("new").await?.unwrap().source;
    assert_eq!(new["default_pipeline"], true);
    assert_eq!(new["final_pipeline"], true);

    // IndexUpdateTest::test_lifecycle_sync_reindex_failure_restores_source_writes
    let incompatible = IndexDefinition::new(
        &json!({"number_of_replicas":0}),
        &json!({"properties":{"title":{"type":"long"}}}),
    )?;
    let mut failing = piped;
    assert!(failing.update(&incompatible).await.is_err());
    assert_eq!(
        client.list_indices(&format!("{pipeline_alias}_*")).await?.len(),
        1,
        "the failed blocking update left its destination behind"
    );
    failing
        .collection()
        .add(Document::new(json!({"title":"recovered"})).with_id("recovered"))
        .await?;
    assert_eq!(
        failing.collection().get("recovered").await?.unwrap().source["title"],
        "recovered"
    );

    // IndexUpdateTest::test_lifecycle_an_existing_write_block_is_acknowledged
    // IndexUpdateTest::test_write_block_applies_after_documents_are_copied
    let write_block = IndexDefinition::new(&json!({"number_of_replicas":0, "index.blocks.write":true}), &json!({}))?;
    let mut blocked = failing.update(&write_block).await?;
    assert_eq!(client.count(&blocked.metadata().name, None).await?, 3);
    let operations = [BulkOperation::upsert("blocked", json!({"title":"blocked"}))];
    assert!(
        client
            .bulk(blocked.alias(), &operations, Refresh::None, true)
            .await
            .is_err()
    );

    // IndexUpdateTest::test_lifecycle_update_does_not_release_a_preexisting_write_block
    assert!(blocked.update(&incompatible).await.is_err());
    assert!(blocked.collection().add(Document::new(json!({}))).await.is_err());
    assert!(
        blocked
            .start_update(&incompatible)
            .await?
            .wait_and_finish(5)
            .await
            .is_err()
    );
    assert!(blocked.collection().add(Document::new(json!({}))).await.is_err());
    let cleared = blocked.start_update(&changed).await?.wait_and_finish(5).await?;
    cleared
        .collection()
        .add(Document::new(json!({"title":"unblocked"})))
        .await?;

    check_rebuild_routing(client, namespace).await
}

async fn check_rebuild_routing(client: &Client, namespace: &str) -> Result<(), sigmie::engine::Error> {
    use sigmie::engine::IndexDefinition;

    let alias = format!("{namespace}-routed");
    let left = format!("{namespace}-left");
    let right = format!("{namespace}-right");
    let definition = IndexDefinition::new(
        &json!({"number_of_shards":3,"number_of_replicas":0}),
        &json!({"_routing":{"required":true},"properties":{"visible":{"type":"boolean"}}}),
    )?;
    let filter = json!({"bool":{"filter":[{"term":{"visible":true}}]}});
    // IndexUpdateTest::test_rebuild_accepts_equivalent_search_routing_on_multiple_sources
    // IndexAddressedTest::test_audit_alias_move_keeps_a_multi_index_alias_read_only
    for (name, routes) in [(&left, "tenant,other"), (&right, "other,tenant,tenant")] {
        client
            .put_index(
                name,
                &json!({
                    "settings": definition.settings(),
                    "mappings": definition.mappings(),
                    "aliases": {alias.clone(): {
                        "filter": filter,
                        "index_routing":"tenant",
                        "search_routing":routes
                    }},
                }),
            )
            .await?;
    }
    // IndexActionsTest::alias_create_exists_delete_and_multi_index_errors_hit_elasticsearch
    assert!(client.resolve_index(&alias).await.is_err());
    let temporary_alias = format!("{namespace}-temporary");
    assert!(!client.alias_exists(&temporary_alias).await?);
    client.create_alias(&left, &temporary_alias).await?;
    assert!(client.alias_exists(&temporary_alias).await?);
    client.delete_alias(&left, &temporary_alias).await?;
    assert!(!client.alias_exists(&temporary_alias).await?);
    // IndexUpdateTest::test_routed_rebuild_writes_documents_with_the_live_alias_routing
    let rebuild = client.start_rebuild(&alias, &definition).await?;
    let resumed = client.rebuilding(&alias).await?.unwrap();
    resumed
        .collection()
        .add(Document::new(json!({"visible":true})).with_id("tenant-data"))
        .await?;
    let result = rebuild.finish(1).await?;
    let options = &result.metadata().raw["aliases"][&alias];
    assert_eq!(options["filter"], filter);
    assert_eq!(options["index_routing"], "tenant");
    assert_eq!(options["is_write_index"], false);
    assert!(!client.index_exists(&left).await?);
    assert!(!client.index_exists(&right).await?);
    assert_eq!(
        result.collection().get("tenant-data").await?.unwrap().source["visible"],
        true
    );
    assert!(
        result
            .collection()
            .add(Document::new(json!({"visible":true})))
            .await
            .is_err()
    );

    // IndexUpdateTest::test_resumed_rebuild_rejects_changed_index_routing
    let changing = client.start_rebuild(&alias, &definition).await?;
    client
        .update_aliases(&[AliasAction::Add {
            index: result.metadata().name.clone(),
            alias: alias.clone(),
            options: json!({"index_routing":"other","is_write_index":false}),
        }])
        .await?;
    assert!(
        changing
            .finish(0)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("routing changed")
    );
    changing.abort().await?;

    // IndexUpdateTest::rebuild_creates_alias_on_first_build
    // IndexUpdateTest::test_rebuild_counts_documents_before_enabling_a_read_block
    // IndexUpdateTest::test_read_only_block_applies_after_the_alias_moves
    let blocked = format!("{namespace}-read-block");
    let blocks = IndexDefinition::new(
        &json!({"number_of_replicas":0,"index":{"blocks":{"read":true,"read_only":true}}}),
        &json!({}),
    )?;
    let promoted = client
        .rebuild_index(&blocked, &blocks, 1, |collection| async move {
            collection.add(Document::new(json!({"value":1}))).await
        })
        .await?;
    let settings = &promoted.metadata().raw["settings"]["index"]["blocks"];
    assert_eq!(settings["read"], "true");
    assert_eq!(settings["read_only"], "true");
    assert!(promoted.collection().count().await.is_err());
    assert!(promoted.collection().add(Document::new(json!({}))).await.is_err());
    client
        .put_index_settings(&promoted.metadata().name, &json!({"index":{"blocks.read_only":false}}))
        .await?;
    client
        .put_index_settings(&promoted.metadata().name, &json!({"index":{"blocks.read":false}}))
        .await?;
    assert_eq!(promoted.collection().count().await?, 1);

    // IndexUpdateTest::test_lifecycle_abort_cannot_delete_a_concurrently_promoted_rebuild
    // IndexUpdateTest::test_lifecycle_finish_cannot_promote_a_concurrently_aborted_rebuild
    let racing = format!("{namespace}-racing");
    let unblocked = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({}))?;
    let rebuild = client.start_rebuild(&racing, &unblocked).await?;
    // IndexUpdateTest::rebuild_allows_empty_index_when_asked
    let empty_alias = format!("{namespace}-empty");
    let empty = client
        .rebuild_index(&empty_alias, &unblocked, 0, |_| async {
            Ok::<(), sigmie::engine::Error>(())
        })
        .await?;
    assert_eq!(empty.collection().count().await?, 0);

    // IndexUpdateTest::rebuild_drops_new_index_when_fill_throws
    let error = client
        .rebuild_index(&empty_alias, &unblocked, 0, |_| async {
            Err::<(), _>(sigmie::engine::Error::InvalidInput("fill failed"))
        })
        .await
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "fill failed");
    assert_eq!(client.list_indices(&format!("{empty_alias}_*")).await?.len(), 1);
    assert_eq!(
        client.managed_index(&empty_alias).await?.unwrap().metadata().name,
        empty.metadata().name
    );

    // SigmieIndexTest::create_and_delete_index
    assert!(client.index_exists(&empty_alias).await?);
    empty.delete().await?;
    assert!(!client.index_exists(&empty_alias).await?);

    let (finish, abort) = tokio::join!(rebuild.finish(0), rebuild.abort());
    abort?;
    match finish {
        Ok(index) => assert_eq!(
            client.managed_index(&racing).await?.unwrap().metadata().name,
            index.metadata().name
        ),
        Err(_) => {
            assert!(client.managed_index(&racing).await?.is_none());
            assert!(!client.index_exists(rebuild.name()).await?);
        }
    }

    Ok(())
}

async fn check_copy_conflicts(client: &Client, endpoint: &str, namespace: &str) -> Result<(), sigmie::engine::Error> {
    use sigmie::engine::IndexDefinition;

    let http = reqwest::Client::new();
    let alias = format!("{namespace}-versions");
    let definition = IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({}))?;
    let mut index = client.create_managed_index(&alias, &definition).await?;
    // IndexUpdateTest::test_update_keeps_external_document_versions
    http.put(format!("{endpoint}/{alias}/_doc/versioned"))
        .query(&[("version", "17"), ("version_type", "external"), ("refresh", "true")])
        .json(&json!({"value":17}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let updated = index.update(&definition).await?;
    let version = http
        .get(format!("{endpoint}/{alias}/_doc/versioned"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(version["_version"], 17);

    // IndexUpdateTest::test_a_recreated_source_cannot_be_retired_by_its_predecessors_task
    let task = updated.start_update(&definition).await?;
    for _ in 0..50 {
        if task.is_completed().await? {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(task.is_completed().await?);
    client.delete_index(task.source()).await?;
    client
        .put_index(
            task.source(),
            &json!({
                "settings":{"number_of_replicas":0},
                "aliases":{alias.clone():{"is_write_index":true}},
            }),
        )
        .await?;
    assert!(task.finish().await.is_err());
    let mut replacement = client.managed_index(&alias).await?.unwrap();
    assert_eq!(replacement.metadata().name, task.source());
    replacement
        .collection()
        .add(Document::new(json!({"value":"replacement"})).with_id("new"))
        .await?;
    let updated = replacement.update(&definition).await?;
    assert_eq!(
        updated.collection().get("new").await?.unwrap().source["value"],
        "replacement"
    );

    // IndexUpdateTest::test_audit_index_update_does_not_promote_a_copy_with_routing_collisions
    let alias = format!("{namespace}-collision");
    let routed = IndexDefinition::new(
        &json!({"number_of_shards":2,"number_of_replicas":0}),
        &json!({"_routing":{"required":true}}),
    )?;
    let mut source = client.create_managed_index(&alias, &routed).await?;
    let mut routes = std::collections::BTreeMap::new();
    for route in ["a", "b", "c", "d", "e", "f"] {
        let response = http
            .get(format!("{endpoint}/{alias}/_search_shards"))
            .query(&[("routing", route)])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        routes.insert(response["shards"][0][0]["shard"].as_u64().unwrap(), route);
        if routes.len() == 2 {
            break;
        }
    }
    assert_eq!(routes.len(), 2);
    for route in routes.values() {
        http.put(format!("{endpoint}/{alias}/_doc/collision"))
            .query(&[("routing", *route), ("refresh", "true")])
            .json(&json!({"value":*route}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    assert!(source.update(&definition).await.is_err());
    assert_eq!(
        client.managed_index(&alias).await?.unwrap().metadata().name,
        source.metadata().name
    );
    assert_eq!(source.collection().count().await?, 2);
    http.put(format!("{endpoint}/{alias}/_doc/still-writable"))
        .query(&[("routing", "tenant")])
        .json(&json!({"value":"still writable"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    Ok(())
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_administration_preserves_index_metadata_and_permissions() {
    live_administration("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch).await;
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_administration_preserves_index_metadata_and_permissions() {
    live_administration("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch).await;
}

async fn live_administration(variable: &str, engine: Engine) {
    let endpoint = std::env::var(variable).expect("set the disposable engine endpoint");
    let client = Client::new(&endpoint, engine).unwrap();
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let prefix = format!("sigmie-rust-admin-{}-{time}", std::process::id());
    let index = format!("{prefix}-one");
    let other = format!("{prefix}-two");
    let alias = format!("{prefix}-read");
    let worker = client.clone();
    let names = [prefix.clone(), index.clone(), other.clone(), alias.clone()];
    let result =
        tokio::spawn(async move { check_administration(&worker, &names[0], &names[1], &names[2], &names[3]).await })
            .await;
    for name in [&index, &other] {
        if let Err(error) = client.delete_index(name).await
            && error.status() != Some(404)
        {
            panic!("test index cleanup failed for {name}: {error}");
        }
    }
    if let Err(error) = client.delete_legacy_index_template(&prefix).await
        && error.status() != Some(404)
    {
        panic!("test template cleanup failed for {prefix}: {error}");
    }
    result.unwrap().unwrap();
}

async fn check_administration(
    client: &Client,
    template: &str,
    index: &str,
    other: &str,
    alias: &str,
) -> Result<(), sigmie::engine::Error> {
    use sigmie::engine::IndexDefinition;

    // IndexBuilderTest::test_audit_index_create_returns_the_created_schema
    // IndexAddressedTest::test_audit_settings_read_flat_settings_from_elasticsearch
    let definition = IndexDefinition::new(
        &json!({"number_of_shards":2,"number_of_replicas":0,"refresh_interval":"-1"}),
        &json!({"properties":{"title":{"type":"keyword"}}}),
    )?;
    let pattern = format!("{template}-*");
    client
        .save_legacy_index_template(template, [&pattern], &definition)
        .await?;
    assert_eq!(
        client
            .get_legacy_index_template(template)
            .await?
            .unwrap()
            .patterns()
            .collect::<Vec<_>>(),
        [pattern.as_str()]
    );
    client.create_index(index, &json!({}), &json!({})).await?;
    client.create_index(other, &json!({}), &json!({})).await?;
    let metadata = client.resolve_index(index).await?.unwrap();
    assert!(definition.matches(&metadata.raw));
    assert_eq!(metadata.get("mappings.properties.title.type"), Some(&json!("keyword")));
    let flat = client.get_index_settings(index, true).await?;
    assert_eq!(flat[index]["settings"]["index.number_of_shards"], "2");

    // IndexBuilderTest::standard_analyzer_mapping_returns_elasticsearch_hits
    let standalone = format!("{index}-standard");
    client
        .create_index(
            &standalone,
            &json!({"number_of_replicas":0}),
            &json!({"properties":{"title":{"type":"text","analyzer":"standard"}}}),
        )
        .await?;
    let result: Result<(), sigmie::engine::Error> = async {
        let collection = client.collection(&standalone).with_refresh(Refresh::Immediate);
        collection
            .merge(&[
                Document::new(json!({"title":"Sigmie Search"})).with_id("matching"),
                Document::new(json!({"title":"Other Engine"})).with_id("other"),
            ])
            .await?;
        let hits = client
            .search(&standalone, &json!({"query":{"match":{"title":"sigmie"}}}))
            .await?
            .hits()?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].document.id.as_deref(), Some("matching"));
        let metadata = client.resolve_index(&standalone).await?.unwrap();
        assert_eq!(
            sigmie::search::Properties::from_raw(&metadata.raw["mappings"]["properties"]).field_names(false),
            ["title"]
        );
        Ok(())
    }
    .await;
    client.delete_index(&standalone).await?;
    result?;

    // IndexBuilderTest::test_audit_index_create_rejects_a_concrete_name_without_leaving_an_index
    assert!(client.create_managed_index(index, &definition).await.is_err());
    assert!(client.list_indices(&format!("{index}_*")).await?.is_empty());

    // IndexActionsTest::alias_create_exists_delete_and_multi_index_errors_hit_elasticsearch
    client.create_alias(index, alias).await?;
    client.create_alias(other, alias).await?;
    assert!(client.resolve_index(alias).await.is_err());
    client.delete_alias(other, alias).await?;
    assert_eq!(client.resolve_index(alias).await?.unwrap().name, index);

    // HttpTest::test_audit_index_mget_sends_a_boolean_query_parameter
    // HttpTest::test_audit_index_delete_surfaces_a_write_block
    let collection = client.collection(index);
    collection
        .add(Document::new(json!({"title":"Metropolis"})).with_id("1"))
        .await?;
    let ids = json!({"ids":["1"]});
    let live = client.multi_get(index, &ids, Some(true)).await?;
    assert_eq!(live[0].source["title"], "Metropolis");
    assert!(client.multi_get(index, &ids, Some(false)).await?.is_empty());
    assert!(!collection.remove("missing").await?);
    client.block_writes(index).await?;
    let result = collection.remove("1").await;
    client.unblock_writes(index).await?;
    assert_eq!(result.unwrap_err().status(), Some(403));
    assert!(collection.has("1").await?);

    // IndexActionsTest::list_indices
    collection
        .replace(Document::new(json!({"title":"Metropolis restored"})).with_id("1"))
        .await?;
    client.refresh(index).await?;
    let copy = client.copy_documents(index, other, true, None, 1).await?;
    assert_eq!(copy["created"], 1);
    let copied = client.search(other, &json!({"version":true})).await?.hits()?;
    assert_eq!(copied[0].document.source["title"], "Metropolis restored");
    assert_eq!(copied[0].raw["_version"], 2);
    let rows = client.listed_indices(&pattern).await?;
    assert_eq!(rows.len(), 2);
    let listed = rows.iter().find(|row| row.name == index).unwrap();
    assert_eq!(listed.aliases, [alias]);
    assert_eq!(listed.documents_count, 1);
    assert_eq!(listed.primary_shards, 2);
    assert!(client.cluster_health(index).await?["status"].is_string());
    let state = client.cluster_state("metadata", index, true).await?;
    assert!(state["metadata"]["indices"][index].is_object());
    // IndexUpdateTest::test_rebuild_refuses_a_name_taken_by_an_index_a_write_created
    // IndexUpdateTest::test_hidden_rebuild_can_be_resumed
    let occupied = format!("{template}-occupied");
    let hidden = definition.with_setting("index.hidden", json!(true))?;
    let rebuilt = client.start_rebuild(&occupied, &hidden).await?;
    let checked = async {
        let resumed = client
            .rebuilding(&occupied)
            .await?
            .ok_or(Error::InvalidResponse("expected a pending hidden rebuild"))?;
        if resumed.name() != rebuilt.name() {
            return Err(Error::InvalidResponse("resumed the wrong rebuild"));
        }
        client
            .create_index(&occupied, &json!({"number_of_replicas":0}), &json!({}))
            .await?;
        if rebuilt.finish(0).await.is_ok() || client.alias_exists(&occupied).await? {
            return Err(Error::InvalidResponse("the rebuild replaced an occupied name"));
        }
        Ok(())
    }
    .await;
    rebuilt.abort().await?;
    client.delete_indices(&[&occupied]).await?;
    checked?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn php_index_definitions_round_trip_on_elasticsearch() {
    use sigmie::engine::IndexDefinition;

    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").expect("set the disposable engine endpoint");
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let prefix = format!("sigmie-rust-definition-{}-{time}", std::process::id());
    let mut failures = Vec::new();
    let mut count = 0;
    for (position, line) in include_str!("../parity/engine/index-definitions.jsonl")
        .lines()
        .enumerate()
    {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        let name = format!("{prefix}-{position}");
        let definition = match IndexDefinition::new(&row["settings"], &row["mappings"]) {
            Ok(definition) => definition,
            Err(error) => {
                failures.push(format!("{} definition: {error}", row["case"]));
                continue;
            }
        };
        let settings = serde_json::Value::Object(definition.settings().clone());
        if let Err(error) = client.create_index(&name, &settings, definition.mappings()).await {
            failures.push(format!("{} create: {error}: {:?}", row["case"], error.reason()));
            if client.index_exists(&name).await.unwrap_or(false) {
                let _ = client.delete_index(&name).await;
            }
            continue;
        }
        count += 1;
        match client.resolve_index(&name).await {
            Ok(Some(actual)) if definition.matches(&actual.raw) => {
                if let Err(error) = check_captured_analysis(&client, &name, &row, &actual.raw).await {
                    failures.push(format!("{} analysis: {error}", row["case"]));
                }
            }
            Ok(Some(actual)) => {
                failures.push(format!(
                    "{} definition changed: {} | {} -> {} | {}",
                    row["case"],
                    definition.mappings(),
                    settings,
                    actual.raw["mappings"],
                    actual.raw["settings"]
                ));
            }
            outcome => failures.push(format!("{} lookup: {outcome:?}", row["case"])),
        };
        if let Err(error) = client.delete_index(&name).await {
            failures.push(format!("{} deletion: {error}", row["case"]));
        }
    }
    assert!(count >= 40, "expected actual PHP index definitions");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn php_analysis_update_definitions_replace_the_live_generation() {
    use serde_json::Value;
    use sigmie::engine::IndexDefinition;

    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").expect("set the disposable engine endpoint");
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let mut groups = std::collections::BTreeMap::<String, Vec<Value>>::new();
    for line in include_str!("../parity/engine/index-definitions.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let case = row["case"].as_str().unwrap();
        let Some(method) = case.strip_prefix("IndexUpdateTest::") else {
            continue;
        };
        if matches!(
            method,
            "test_empty_search_synonyms_clear_the_rules_on_a_synonym_field"
                | "test_update_combines_raw_normalizers_with_the_requested_default_analyzer"
                | "analyzer_remove_html_char_filters"
                | "update_char_filter"
                | "default_char_filter"
                | "default_tokenizer_configurable"
                | "default_tokenizer"
                | "update_index_one_way_synonyms"
                | "update_index_stemming"
                | "update_index_synonyms"
                | "update_index_stopwords"
        ) {
            groups.entry(method.into()).or_default().push(row);
        }
    }
    assert_eq!(groups.len(), 11);
    for (position, (method, rows)) in groups.into_iter().enumerate() {
        let [before, after]: [Value; 2] = rows.try_into().unwrap();
        let alias = format!("sigmie-rust-a-update-{}-{time}-{position}", std::process::id());
        let before_definition = IndexDefinition::new(&before["settings"], &before["mappings"]).unwrap();
        let after_definition = IndexDefinition::new(&after["settings"], &after["mappings"]).unwrap();
        let result: Result<(), Box<dyn std::error::Error>> = async {
            let mut original = client.create_managed_index(&alias, &before_definition).await?;
            let old_name = original.metadata().name.clone();
            check_captured_analysis(&client, &alias, &before, &original.metadata().raw).await?;
            let updated = original.update(&after_definition).await?;
            assert_ne!(old_name, updated.metadata().name);
            assert!(!client.index_exists(&old_name).await?);
            assert!(after_definition.matches(&updated.metadata().raw));
            check_captured_analysis(&client, &alias, &after, &updated.metadata().raw).await?;
            let settings = &updated.metadata().raw["settings"]["index"]["analysis"];
            if method == "analyzer_remove_html_char_filters" {
                assert!(
                    settings["analyzer"]["default"]["char_filter"]
                        .as_array()
                        .is_none_or(Vec::is_empty)
                );
                assert!(settings["char_filter"]["html_strip"].is_null());
                assert!(settings["char_filter"]["some_char_filter_name"].is_null());
            }
            if method == "test_empty_search_synonyms_clear_the_rules_on_a_synonym_field" {
                let response = client
                    .analyze(&alias, &json!({"analyzer":"default_with_synonyms","text":"car"}))
                    .await?;
                let tokens = response["tokens"].as_array().unwrap();
                assert_eq!(tokens.len(), 1);
                assert_eq!(tokens[0]["token"], "car");
            }
            if method == "test_update_combines_raw_normalizers_with_the_requested_default_analyzer" {
                let response = client.analyze(&alias, &json!({"text":"Movies"})).await?;
                let tokens = response["tokens"].as_array().unwrap();
                assert_eq!(tokens.len(), 1);
                assert_eq!(tokens[0]["token"], "MOVIES");
                assert_eq!(settings["normalizer"]["fold"]["filter"], json!(["lowercase"]));
            }
            Ok(())
        }
        .await;
        for physical in client.list_indices(&format!("{alias}_*")).await.unwrap() {
            client.delete_index(physical["index"].as_str().unwrap()).await.unwrap();
        }
        result.unwrap_or_else(|error| panic!("{method}: {error}"));
    }
}

async fn check_captured_analysis(
    client: &Client,
    index: &str,
    captured: &serde_json::Value,
    restored: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::search::analysis::{Analysis, Component};
    let case = captured["case"].as_str().unwrap();
    let expected = Analysis::from_settings(&captured["settings"])?;
    let actual = Analysis::from_settings(restored)?;
    let analysis = expected.to_raw();
    for (key, section) in [
        ("analyzer", Component::Analyzer),
        ("normalizer", Component::Normalizer),
        ("tokenizer", Component::Tokenizer),
        ("filter", Component::TokenFilter),
        ("char_filter", Component::CharFilter),
    ] {
        if let Some(components) = analysis[key].as_object() {
            for (name, expected) in components {
                let restored = actual
                    .component(section, name)
                    .ok_or_else(|| format!("{key} component {name} disappeared"))?;
                for (property, value) in expected.as_object().into_iter().flatten() {
                    let actual_value = &restored[property];
                    if !value.is_null()
                        && value != actual_value
                        && value.to_string() != actual_value.as_str().unwrap_or("")
                    {
                        return Err(format!("{key} component {name}.{property}: {actual_value} != {value}").into());
                    }
                }
            }
        }
    }
    if case == "IndexBuilderTest::index_synonyms_graph" {
        use sigmie::search::{Field, Properties, Search};
        let collection = client.collection(index).with_refresh(Refresh::Immediate);
        collection
            .add(Document::new(json!({"title_one":"i pod","title_two":"i pod"})))
            .await?;
        let response = client
            .analyze(index, &json!({"analyzer":"default_with_synonyms","text":"ipod"}))
            .await?;
        let tokens = response["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .map(|token| token["token"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(tokens, ["i-pod", "i pod"]);
        let properties = Properties::new([
            Field::new("title_one", "text").search_synonyms(true),
            Field::new("title_two", "text").search_synonyms(false),
        ]);
        let mut search = Search::new(&properties);
        let found = search
            .scoped_query("ipod", 1.0, Some(vec!["title_two".into(), "title_one".into()]))
            .execute(client, index)
            .await?;
        assert_eq!(found["hits"].as_array().unwrap().len(), 1);
        return Ok(());
    }
    if case == "IndexBuilderTest::name_field_ngram_filter_is_restored_from_elasticsearch_settings" {
        use sigmie::engine::Refresh;
        let docs = client.collection(index).with_refresh(Refresh::Immediate);
        docs.merge(&[
            Document::new(json!({"name":"Nico Orfanos"})).with_id("nico"),
            Document::new(json!({"name":"Other Person"})).with_id("other"),
        ])
        .await?;
        let hits = client
            .search(index, &json!({"query":{"match":{"name":"Nico"}}}))
            .await?
            .hits()?;
        assert_eq!(hits[0].document.id.as_deref(), Some("nico"));
        let filters = actual.to_raw();
        let ngram = filters["filter"]
            .as_object()
            .unwrap()
            .values()
            .find(|value| value["type"] == "ngram")
            .unwrap();
        assert_eq!(ngram["min_gram"], "4");
        assert_eq!(ngram["max_gram"], "5");
        assert_eq!(ngram["preserve_original"], "false");
        return Ok(());
    }
    let (text, expected): (&str, &[&str]) = match case {
        "IndexBuilderTest::english_lovins_stemmer_analyzes_with_elasticsearch" => ("running relational", &[]),
        "IndexBuilderTest::simple_pattern_tokenizer_analyzes_matching_tokens" => ("abc ABC DEF 123", &["ABC", "DEF"]),
        "IndexBuilderTest::simple_pattern_split_tokenizer_splits_text_with_elasticsearch" => {
            ("alpha_beta_gamma", &["alpha", "beta", "gamma"])
        }
        "IndexBuilderTest::ngram_tokenizer_analyzes_overlapping_tokens" => ("abcd", &["ab", "bc", "cd"]),
        _ => return Ok(()),
    };
    let response = client
        .analyze(index, &json!({"analyzer":"default","text":text}))
        .await?;
    let tokens = response["tokens"]
        .as_array()
        .ok_or("missing analyze tokens")?
        .iter()
        .map(|token| token["token"].as_str().unwrap())
        .collect::<Vec<_>>();
    if tokens != expected {
        return Err(format!("{text:?} produced {tokens:?}, expected {expected:?}").into());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires live search engines"]
async fn sigmie_application_registry_and_utility_endpoints_on_engine() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::engine::Document;
    use sigmie::search::{Field, Properties};
    use sigmie::semantic::NoopReranker;
    use sigmie::{Provider, Sigmie};
    use std::sync::Arc;

    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        let Ok(endpoint) = std::env::var(variable) else {
            continue;
        };
        let client = Client::new(&endpoint, engine)?;
        assert!(client.is_connected().await);
        let mut sigmie = Sigmie::new(client.clone());
        let provider: Arc<dyn sigmie::semantic::RerankProvider> = Arc::new(NoopReranker);
        sigmie
            .application("coverage-app")
            .register_api("coverage-api", Provider::Rerank(provider.clone()));
        assert_eq!(sigmie.application_name(), "coverage-app");
        assert!(sigmie.has_api("coverage-api"));
        let Provider::Rerank(registered) = sigmie.api("coverage-api")? else {
            panic!("expected registered reranker");
        };
        assert!(Arc::ptr_eq(&provider, registered));
        assert!(matches!(sigmie.api("voyage"), Err(error) if error.to_string() == "API 'voyage' is not registered."));

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let name = format!("sigmie-utility-{}-{nonce}", std::process::id());
        let mut index = sigmie.index(&name, Properties::new([Field::new("title", "text")]))?;
        index.replicas = 0;
        index.create().await?;
        let work = async {
            index
                .merge(
                    &[Document::new(json!({"title":"Utility coverage"})).with_id("matching")],
                    Refresh::Immediate,
                )
                .await?;
            let hits = index.search("Utility").get().await?;
            let mut query = sigmie::search::query::Request::new();
            query.set("size", json!(1));
            let mut ids = Vec::new();
            query
                .each(&client, &name, 1, |hit| ids.push(hit.document.id.unwrap()))
                .await?;
            let explain = client.explain(&name, "matching", &json!({"match_all":{}})).await?;
            let stats = client.stats(&name).await?;
            let update = json!({"doc":{"title":"Updated"}});
            let updated = client
                .update_document(&name, "matching", &update, Refresh::Immediate)
                .await?;
            let document = client.get_document(&name, "matching").await?;
            let error = client
                .update_document(&name, "missing", &update, Refresh::Immediate)
                .await
                .expect_err("an update requires an existing document");
            Ok::<_, Box<dyn std::error::Error>>((hits, ids, explain, stats, updated, document, error))
        }
        .await;
        index.delete().await?;
        let (hits, ids, explain, stats, updated, document, error) = work?;
        assert_eq!(hits.hits()[0].document.id.as_deref(), Some("matching"));
        assert_eq!(ids, ["matching"]);
        assert_eq!(explain["matched"], true);
        assert!(
            stats["indices"]
                .as_object()
                .unwrap()
                .keys()
                .all(|index| index.starts_with(&name))
        );
        assert_eq!(stats["_all"]["primaries"]["docs"]["count"], 1);
        assert_eq!(updated["result"], "updated");
        assert_eq!(document.unwrap().source["title"], "Updated");
        assert_eq!(error.status(), Some(404));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn named_index_document_sources_alias_existence_and_filtered_batches() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::search::{MultiSearch, query};
    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH")?;
    let hosts = format!("{endpoint},");
    let client = Client::from_hosts(hosts.split(','), Engine::Elasticsearch)?;
    assert!(client.is_connected().await);
    assert!(!client.is_serverless());
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let name = format!("sigmie-name-contract-{nonce}");
    let other = format!("{name}-other");
    let mut catalog = SigmieIndex::new(
        client.clone(),
        &name,
        Properties::new([Field::new("title", "text"), Field::new("category", "keyword")]),
    )?;
    catalog.replicas = 0;
    catalog.create().await?;
    let work = async {
        let docs = [
            json!({"title":"Alpha Guide","category":"docs"}),
            json!({"title":"Beta Search Notes","category":"notes"}),
        ]
        .map(Document::new);
        catalog.collect().with_refresh(Refresh::Immediate).merge(&docs).await?;
        catalog.refresh().await?;
        let hits = catalog.search("Alpha").get().await?;
        let notes = catalog.query(&json!({"query":query::term("category","notes")})).await?;
        let mut batch = MultiSearch::new();
        catalog.add_search(&mut batch, "notes", |s| {
            s.query("Search");
        });
        catalog.add_filter(&mut batch, "docs", "category:'docs'")?;
        let results = batch.execute(&client).await?;
        let listed = client.listed_indices(&format!("*{name}*")).await?;
        client
            .create_index(&other, &json!({"number_of_replicas":0}), &json!({}))
            .await?;
        client
            .update_aliases(&[AliasAction::Add {
                index: other.clone(),
                alias: name.clone(),
                options: json!({"is_write_index":false}),
            }])
            .await?;
        Ok::<_, sigmie::engine::Error>((hits, notes, results, listed, catalog.exists().await?))
    }
    .await;
    catalog.delete().await?;
    if client.index_exists(&other).await? {
        client.delete_index(&other).await?;
    }
    assert!(!catalog.exists().await?);
    catalog.delete().await?;
    let (hits, notes, results, listed, found) = work?;
    assert!(found);
    assert_eq!(hits.hits()[0].document.source["title"], "Alpha Guide");
    assert_eq!(notes.hits()?[0].document.source["title"], "Beta Search Notes");
    assert_eq!(results.entries()[0].value()["total"], 1);
    assert_eq!(results.entries()[1].value()["hits"]["total"]["value"], 1);
    assert_eq!(
        results.entries()[1].value()["hits"]["hits"][0]["_source"]["category"],
        "docs"
    );
    assert!(
        listed
            .iter()
            .any(|entry| entry.aliases.contains(&name) && entry.documents_count == 2)
    );
    Ok(())
}
