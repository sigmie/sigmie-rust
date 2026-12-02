use std::{
    net::TcpListener,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use sigmie::{
    engine::{AliasAction, Client, Document, Engine, Error, Refresh},
    search::{Field, Properties, Search},
    semantic::{
        EmbedInput, EmbeddingMode, EmbeddingProvider, FieldKind, ProviderFuture, SemanticField, SemanticInput,
        SemanticQuery, SemanticSearch, VectorField, embedding_mapping,
    },
};

type DuringEmbedding = Box<dyn FnOnce() -> ProviderFuture<'static, ()> + Send>;

#[derive(Default)]
struct Provider {
    batches: Mutex<Vec<Vec<String>>>,
    during: Mutex<Option<DuringEmbedding>>,
}

fn coordinates(text: &str, dimensions: usize) -> Vec<f64> {
    let mut vector = vec![0.0; dimensions];
    for (pos, byte) in text.bytes().enumerate() {
        vector[pos % dimensions] += f64::from(byte) / 128.;
    }
    vector
}

impl EmbeddingProvider for Provider {
    fn max_batch_size(&self) -> usize {
        100
    }
    fn embed_batch<'a>(&'a self, inputs: &'a [EmbedInput], mode: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            assert_eq!(mode, EmbeddingMode::Document);
            self.batches
                .lock()
                .unwrap()
                .push(inputs.iter().map(|i| i.text().unwrap().to_owned()).collect());
            let hook = self.during.lock().unwrap().take();
            if let Some(hook) = hook {
                hook().await?;
            }
            Ok(inputs
                .iter()
                .map(|i| coordinates(i.text().unwrap(), i.dimensions.unwrap()))
                .collect())
        })
    }
}

fn combo(path: &str, sources: &[&str], vectors: Vec<VectorField>) -> SemanticField {
    let mut field = SemanticField::new(path, vectors);
    field.kind = FieldKind::Combo(sources.iter().map(|name| (*name).into()).collect());
    field
}

fn doc(id: &str, source: Value) -> Document {
    Document::new(source).with_id(id)
}

#[tokio::test]
async fn validation_checks_all_documents_before_provider_reads_and_writes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        Engine::Elasticsearch,
    )
    .unwrap();
    let props = Properties::new([
        Field::new("0", "integer"),
        Field::container("items", "nested", Properties::new([Field::new("weight", "integer")])),
    ]);
    let provider = Arc::new(Provider::default());
    let collection = client
        .collection("validation")
        .with_properties(props)
        .with_semantic_fields([combo(
            "title",
            &["first", "last"],
            vec![VectorField::accuracy(1, 8).unwrap()],
        )])
        .with_embedding_provider("default", provider.clone());
    for bad in [
        json!({"0":"invalid"}),
        json!({"items.weight":"bad"}),
        json!({"items":[{"weight":3},{"weight":"bad"}]}),
        json!({"items":"bad"}),
        json!([]),
    ] {
        assert!(collection.add(doc("1", bad.clone())).await.is_err());
        assert!(collection.replace(doc("1", bad.clone())).await.is_err());
        assert!(
            collection
                .merge(&[doc("1", json!({"first":"Ada"})), doc("1", bad)])
                .await
                .is_err()
        );
    }
    assert!(collection.merge(&[]).await.unwrap().items.is_empty());
    assert!(provider.batches.lock().unwrap().is_empty());
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_collection_schema_embeddings_and_patches() {
    contract("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch).await;
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_collection_schema_embeddings_and_patches() {
    contract("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch).await;
}

async fn contract(endpoint: &str, engine: Engine) {
    let client = Client::new(&std::env::var(endpoint).unwrap(), engine).unwrap();
    let index = format!(
        "sigmie-rust-collection-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    );
    let props = Properties::from_raw(&json!({
        "first":{"type":"text"}, "last":{"type":"text"}, "weight":{"type":"float"}, "rating":{"type":"integer"},
        "comments":{"type":"nested","properties":{"text":{"type":"text"},"author":{"type":"text"}}},
        "details":{"type":"object","properties":{"window":{"type":"integer_range"},"location":{"type":"geo_point"}}},
        "suggest":{"type":"completion"}
    }));
    let vector = VectorField::accuracy(1, 384).unwrap();
    let mut boosted = VectorField::accuracy(1, 8).unwrap();
    boosted.boosted_by = Some("weight".into());
    boosted.normalize = false;
    let mut suggest = SemanticField::new("suggest", [vector.clone()]);
    suggest.kind = FieldKind::Completion;
    let fields = vec![
        combo("given", &["first"], vec![]),
        combo("summary", &["given", "last"], vec![boosted]),
        SemanticField::new("first", [vector.clone()]),
        SemanticField::new("comments.text", [VectorField::accuracy(2, 384).unwrap()]),
        SemanticField::new("comments.author", [vector.clone()]),
        combo("comments.label", &["text", "author"], vec![]),
        suggest,
    ];
    let mut mapping = props.to_raw();
    mapping["_embeddings"] = embedding_mapping(&fields, engine).unwrap();
    let mut settings = json!({"number_of_shards":1,"number_of_replicas":0});
    if engine == Engine::OpenSearch {
        settings["index.knn"] = json!(true);
    }
    client
        .create_index(&index, &settings, &json!({"properties":mapping}))
        .await
        .unwrap();
    let next = format!("{index}-next");
    let created = client
        .create_index(&next, &settings, &json!({"properties":mapping}))
        .await;
    if let Err(error) = created {
        client.delete_index(&index).await.unwrap();
        panic!("failed to create second disposable index: {error:?}");
    }
    let runner = client.clone();
    let check_index = index.clone();
    let checks = tokio::spawn(async move { exercise(&runner, &check_index, props, fields).await }).await;
    client.delete_index(&next).await.unwrap();
    client.delete_index(&index).await.unwrap();
    checks.unwrap().unwrap();
}

async fn exercise(client: &Client, index: &str, props: Properties, fields: Vec<SemanticField>) -> Result<(), Error> {
    let provider = Arc::new(Provider::default());
    let collection = client
        .collection(index)
        .with_properties(props.clone())
        .with_semantic_fields(fields.clone())
        .with_embedding_provider("default", provider.clone())
        .with_refresh(Refresh::Immediate);
    let writes = collection.merge(&[
        doc("1",json!({"first":"Ada","last":"Lovelace","weight":2,"comments":[{"text":"First","author":"A"},{"text":"Second","author":"B"}],
            "details":{"window":{"gte":1,"lte":10},"location":{"type":"Point","coordinates":[1,2]},"label":"keep"},
            "suggest":[{"input":["Star Trek","Star Wars"],"weight":10},{"input":"Stargate","weight":5}]})),
        Document::new(json!({"first":"Grace","last":["Hopper","Murray"],"weight":3})),
    ]).await?;
    assert_eq!(writes.items[0].action, "create");
    let other = writes.items[1].id.as_deref().unwrap();
    let added = collection.get("1").await?.unwrap().source;
    assert_eq!(added["summary"], "Ada Lovelace");
    assert_eq!(added["comments"][1]["label"], "Second B");
    assert_eq!(
        collection.get(other).await?.unwrap().source["summary"],
        "Grace Hopper Murray"
    );
    let summary_key = fields[1].named_vectors().next().unwrap().1;
    let first_key = fields[2].named_vectors().next().unwrap().1;
    let average_key = fields[3].named_vectors().next().unwrap().1;
    let summary_vec =
        |text: &str, weight: f64| coordinates(text, 8).into_iter().map(|x| x * weight).collect::<Vec<_>>();
    assert_eq!(
        added["_embeddings"]["summary"][&summary_key],
        json!(summary_vec("Ada Lovelace", 2.0))
    );
    for vector in [
        &added["_embeddings"]["first"][&first_key],
        &added["_embeddings"]["comments"]["text"][&average_key],
        &added["_embeddings"]["comments"]["author"][&first_key],
    ] {
        assert_eq!(vector.as_array().unwrap().len(), 384);
        let norm = vector
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap().powi(2))
            .sum::<f64>()
            .sqrt();
        assert!((norm - 1.0).abs() < 0.00001);
    }
    let batches = provider.batches.lock().unwrap().clone();
    assert!(
        batches
            .iter()
            .any(|b| b.contains(&"Ada".into()) && b.contains(&"Grace".into()))
    );
    assert!(batches.iter().flatten().any(|s| s == "Star Trek Star Wars Stargate"));
    assert!(batches.iter().flatten().any(|s| s == "A B"));
    let search = SemanticSearch {
        engine: client.engine(),
        ..Default::default()
    };
    let mut lexical = Search::new(&props);
    lexical.no_keyword_search = true;
    let mut query = SemanticQuery::new(SemanticInput::Vector(coordinates("Ada", 384)));
    query.fields = Some(vec!["first".into()]);
    let body = search
        .make_request(
            &lexical,
            &fields,
            &[query],
            &Default::default(),
            &mut Default::default(),
            false,
        )
        .await
        .unwrap();
    let hits = client.search(index, &body).await?.hits()?;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].document.id.as_deref(), Some("1"));

    let other_doc = collection.get(other).await?.unwrap();
    assert!(first_key.starts_with('m') && first_key.contains("_efc") && first_key.ends_with("_dims384_cosine_concat"));
    assert!(other_doc.source["_embeddings"]["first"].get(&first_key).is_some());
    for (field, text, dimensions, expected_hits) in [
        ("comments.text", "First", 384, 1),
        ("summary", "Grace Hopper Murray", 8, 2),
    ] {
        let mut query = SemanticQuery::new(SemanticInput::Vector(coordinates(text, dimensions)));
        query.fields = Some(vec![field.into()]);
        let body = search
            .make_request(
                &lexical,
                &fields,
                &[query],
                &Default::default(),
                &mut Default::default(),
                false,
            )
            .await
            .unwrap();
        let hits = client.search(index, &body).await?.hits()?;
        assert_eq!(hits.len(), expected_hits);
        if expected_hits == 1 {
            assert_eq!(hits[0].document.id.as_deref(), Some("1"));
        }
    }

    provider.batches.lock().unwrap().clear();
    collection
        .merge(&[doc(
            "1",
            json!({"details":{"window":{"gte":1,"lte":10}},"suggest":["Star Trek","Stargate"]}),
        )])
        .await?;
    assert_eq!(*provider.batches.lock().unwrap(), [vec!["Star Trek Stargate"]]);
    let with_filter = collection.clone().only(["first"]);
    let updates = with_filter
        .merge(&[
            doc("1", json!({"first":"Augusta"})),
            doc("1", json!({"weight":5})),
            doc("1", json!({"last":null})),
        ])
        .await?;
    assert_eq!(updates.items.len(), 3);
    let updated = collection.get("1").await?.unwrap().source;
    assert_eq!(updated["summary"], "Augusta");
    assert_eq!(
        updated["_embeddings"]["summary"][&summary_key],
        json!(summary_vec("Augusta", 5.))
    );
    assert_eq!(updated["_embeddings"]["comments"], added["_embeddings"]["comments"]);
    let calls = provider.batches.lock().unwrap().len();
    let response = collection
        .merge(&[doc(
            "1",
            json!({"details":{"window":{"gt":2},"location":{"lat":2,"lon":3}}}),
        )])
        .await?;
    assert_eq!(response.items[0].result.as_deref(), Some("updated"));
    let noop = collection
        .merge(&[doc("1", json!({"details":{"window":{"gt":2}}}))])
        .await?;
    assert_eq!(noop.items[0].result.as_deref(), Some("noop"));
    let current = collection.get("1").await?.unwrap().source;
    assert_eq!(
        current["details"],
        json!({"label":"keep","window":{"gt":2},"location":{"lat":2,"lon":3}})
    );
    assert_eq!(current["_embeddings"], updated["_embeddings"]);
    collection.merge(&[doc("1", json!({"rating":9}))]).await?;
    assert_eq!(provider.batches.lock().unwrap().len(), calls);
    let raw = collection.clone().populate_embeddings(false);
    raw.merge(&[doc("1", json!({"first":"New"}))]).await?;
    let current = collection.get("1").await?.unwrap().source;
    assert_eq!(current["summary"], "New");
    assert_eq!(current["_embeddings"], updated["_embeddings"]);
    let custom = vec![0.5; 8];
    collection
        .merge(&[doc(
            "1",
            json!({"weight":4,"_embeddings":{"summary":{&summary_key:custom}}}),
        )])
        .await?;
    assert_eq!(
        collection.get("1").await?.unwrap().source["_embeddings"]["summary"][&summary_key],
        json!(custom)
    );
    assert_eq!(provider.batches.lock().unwrap().len(), calls);
    collection
        .merge(&[doc("1", json!({"first":null,"comments":[]}))])
        .await?;
    let current = collection.get("1").await?.unwrap().source;
    assert!(current.get("summary").is_none());
    assert!(current["_embeddings"]["summary"].is_null());
    assert!(current["_embeddings"]["comments"]["author"].is_null());
    let again = raw.replace(doc("1", json!({"first":"Only"}))).await?;
    assert_eq!(again.source, json!({"first":"Only","given":"Only","summary":"Only"}));
    assert_eq!(again.index.as_deref(), Some(index));
    assert_eq!(again.source, raw.get("1").await?.unwrap().source);
    let raced = client.collection(index);
    for id in ["1", "missing"] {
        let writer = raced.clone();
        let data = doc(id, json!({"marker":"concurrent"}));
        *provider.during.lock().unwrap() = Some(Box::new(move || {
            Box::pin(async move {
                writer.merge(&[data]).await?;
                Ok(())
            })
        }));
        let failure = collection
            .merge(&[doc(id, json!({"first":"Stale","weight":5}))])
            .await
            .unwrap_err();
        let Error::Bulk(items) = failure else {
            panic!("{failure:?}");
        };
        let item = items.failures().next().unwrap();
        assert_eq!(item.id.as_deref(), Some(id));
        assert_eq!(item.status, 409);
        assert_eq!(item.action, if id == "1" { "update" } else { "create" });
        let latest = collection.get(id).await?.unwrap().source;
        assert_eq!(latest["marker"], "concurrent");
        assert_ne!(latest["first"], "Stale");
    }
    exercise_alias(client, index, &fields, provider.clone()).await?;
    Ok(())
}

async fn exercise_alias(
    client: &Client,
    index: &str,
    fields: &[SemanticField],
    provider: Arc<Provider>,
) -> Result<(), Error> {
    let alias = format!("{index}-alias");
    let next = format!("{index}-next");

    let add = |physical: &str, write| AliasAction::Add {
        index: physical.into(),
        alias: alias.clone(),
        options: json!({"is_write_index":write,"index_routing":"route"}),
    };
    client.update_aliases(&[add(index, true), add(&next, false)]).await?;
    let collection = client
        .collection(&alias)
        .require_alias()
        .with_properties(Properties::new([
            Field::new("first", "text"),
            Field::new("weight", "float"),
        ]))
        .with_semantic_fields(fields[..2].to_vec())
        .with_embedding_provider("default", provider.clone());
    collection
        .add(doc("alias-id", json!({"first":"Old","last":"Index","weight":1})))
        .await?;
    let old_write = collection.merge(&[doc("alias-id", json!({"last":"Target"}))]).await?;
    let old_sequence = old_write.items[0].raw["_seq_no"].as_u64().unwrap();
    // Deliberately match the old document's term and sequence on the new target.
    let old = client.get_document(index, "alias-id").await?.unwrap();
    let new_target = client.collection(&next);
    let mut aligned = new_target.merge(&[doc("alias-id", old.source)]).await?;
    for sequence in 1..=old_sequence {
        aligned = new_target
            .merge(&[doc("alias-id", json!({"sequence":sequence}))])
            .await?;
    }
    assert_eq!(aligned.items[0].raw["_seq_no"], old_write.items[0].raw["_seq_no"]);
    assert_eq!(
        aligned.items[0].raw["_primary_term"],
        old_write.items[0].raw["_primary_term"]
    );
    let previous = client.get_document(index, "alias-id").await?.unwrap();
    assert_eq!(previous.source["summary"], "Old Target");
    let actions = [add(index, false), add(&next, true)];
    let client = client.clone();
    *provider.during.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            client.update_aliases(&actions).await?;
            Ok(())
        })
    }));
    let error = collection
        .merge(&[doc("alias-id", json!({"first":"Wrong"}))])
        .await
        .unwrap_err();
    let Error::Bulk(failed) = error else {
        panic!("{error:?}")
    };
    assert!(
        failed.items[0]
            .error
            .to_string()
            .contains("Write index changed during patch"),
        "{failed:?}"
    );
    assert_eq!(
        new_target.get("alias-id").await?.unwrap().source["summary"],
        "Old Target"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn collection_hooks_transform_writes_and_receive_the_rebuild_alias() -> Result<(), Error> {
    use sigmie::engine::{CollectionHook, HookContext, IndexDefinition};
    struct Marker {
        expected_index: String,
        events: Mutex<Vec<(String, usize)>>,
    }
    impl CollectionHook for Marker {
        fn should_run(&self, properties: &Properties) -> bool {
            properties.resolve("package_marker").is_some()
        }
        fn before_batch(&self, ctx: &HookContext<'_>) -> Result<(), Error> {
            assert_eq!(ctx.index, self.expected_index);
            self.events.lock().unwrap().push(("before".into(), 0));
            Ok(())
        }
        fn process_batch(&self, docs: &mut Vec<Document>, _: &HookContext<'_>) -> Result<(), Error> {
            self.events.lock().unwrap().push(("process".into(), docs.len()));
            for doc in docs {
                doc.source["package_marker"] = json!("registered");
            }
            Ok(())
        }
        fn after_batch(&self, docs: &[Document], ctx: &HookContext<'_>) -> Result<(), Error> {
            assert_eq!(ctx.index, self.expected_index);
            assert!(
                docs.iter()
                    .all(|doc| doc.id.is_some() && doc.source["package_marker"] == "registered")
            );
            self.events.lock().unwrap().push(("after".into(), docs.len()));
            Ok(())
        }
    }

    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let alias = format!("sigmie-hook-{}-{nonce}", std::process::id());
    let marker = Arc::new(Marker {
        expected_index: alias.clone(),
        events: Mutex::default(),
    });
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap(),
        Engine::Elasticsearch,
    )?
    .with_collection_hook(marker.clone());
    let definition = IndexDefinition::new(
        &json!({"number_of_replicas":0}),
        &json!({"properties":{
        "title":{"type":"text"},"package_marker":{"type":"keyword"}}}),
    )?;
    let rebuild = client.start_rebuild(&alias, &definition).await?;
    let physical = rebuild.name().to_owned();
    let result = async {
        let collection = rebuild
            .collection()
            .with_refresh(Refresh::Immediate)
            .with_properties(Properties::new([Field::new("package_marker", "keyword")]));
        let doc = |id: &str| Document::new(json!({"title":id})).with_id(id);
        collection.merge(&[]).await?;
        collection
            .merge(&[doc("batch"), Document::new(json!({"title":"generated"}))])
            .await?;
        let single = collection.add(doc("single")).await?;
        assert_eq!(single.source["package_marker"], "registered");
        collection.replace(doc("single")).await?;
        collection.clone().without_hooks().add(doc("original")).await?;
        rebuild.collection().add(doc("inactive")).await?;
        rebuild.finish(5).await?;
        let stored = client.collection(&alias);
        for id in ["batch", "single"] {
            assert_eq!(stored.get(id).await?.unwrap().source["package_marker"], "registered");
        }
        for id in ["original", "inactive"] {
            assert!(stored.get(id).await?.unwrap().source.get("package_marker").is_none());
        }
        assert_eq!(
            client
                .count(&alias, Some(&json!({"term":{"package_marker":"registered"}})))
                .await?,
            3
        );
        assert_eq!(
            marker.events.lock().unwrap().as_slice(),
            [
                ("before".into(), 0),
                ("process".into(), 2),
                ("after".into(), 2),
                ("before".into(), 0),
                ("process".into(), 1),
                ("after".into(), 1),
                ("before".into(), 0),
                ("process".into(), 1),
                ("after".into(), 1)
            ]
        );
        Ok::<(), Error>(())
    }
    .await;
    client.delete_index(&physical).await?;
    result
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
async fn collection_access_and_identity_on_both_engines() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    for (variable, engine) in [
        ("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch),
        ("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch),
    ] {
        let client = Client::new(&std::env::var(variable)?, engine)?;
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let first = format!("sigmie-collection-access-{nonce}");
        let other = format!("{first}-other");
        let props = Properties::from_raw(&json!({
            "title":{"type":"keyword"}, "group":{"type":"keyword"}, "rank":{"type":"integer"},
            "born":{"type":"date","format":"yyyy-MM-dd"}, "available":{"type":"date_range","format":"epoch_millis"},
            "released":{"type":"date","format":"epoch_second"}, "cast":{"type":"nested","properties":{"actor":{"type":"keyword"}}},
            "items":{"type":"nested","properties":{"sku":{"type":"keyword"},"day":{"type":"date","format":"yyyy-MM-dd"}}},
            "span":{"type":"date_range","format":"yyyy-MM-dd"}
        }));
        let settings = json!({"number_of_replicas":0});
        let mapping = json!({"properties":props.to_raw()});
        client.create_index(&first, &settings, &mapping).await?;
        let result = async {
            client.create_index(&other, &settings, &mapping).await?;
            tokio::spawn(check_collection_access(
                client.clone(),
                first.clone(),
                other.clone(),
                props,
            ))
            .await?
        }
        .await;
        client.delete_index(&other).await?;
        client.delete_index(&first).await?;
        result?;
    }
    Ok(())
}

async fn check_collection_access(
    client: Client,
    first: String,
    other: String,
    props: Properties,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use sigmie::search::query::term;
    use std::ops::ControlFlow;
    let col = client
        .collection(&first)
        .with_properties(props.clone())
        .with_refresh(Refresh::Immediate);
    let copy = client.collection(&other).with_refresh(Refresh::Immediate);
    assert!(col.take(-2).await?.is_empty());
    let originals = [
        Document::new(json!({"title":"Ada","group":"even","rank":0,"secret":"omit"})).with_id("0"),
        Document::new(json!({"title":"Grace","group":"even","rank":2,"secret":"omit"})),
        Document::new(json!({"title":"Alan","group":"odd","rank":1,"secret":"omit"})),
    ];
    let result = col.merge(&originals).await?;
    let ids: Vec<_> = result.items.iter().map(|item| item.id.as_deref().unwrap()).collect();
    assert_eq!(ids[0], "0");
    assert_ne!(ids[1], ids[2]);
    assert!(ids.iter().all(|id| !id.is_empty()));
    assert!(result.items.iter().all(|item| item.index.as_deref() == Some(&first)));

    let original = col.get("0").await?.unwrap();
    assert_eq!(col.add(original.clone()).await.unwrap_err().status(), Some(409));
    let aliased = col.add(original.clone().with_id("42")).await?;
    assert_eq!(aliased.id.as_deref(), Some("42"));
    assert_eq!(original.id.as_deref(), Some("0"));
    assert_eq!(col.get("42").await?.unwrap().source, original.source);
    assert!(col.remove("42").await?);
    assert!(col.get("42").await?.is_none());
    let copied = copy.add(original.clone()).await?;
    assert_eq!(original.index.as_deref(), Some(first.as_str()));
    assert_eq!(copied.index.as_deref(), Some(other.as_str()));
    assert_eq!(original.source, copied.source);
    let combined = client.collection(format!("{first},{other}")).to_array().await?;
    assert_eq!(combined.len(), 4);
    assert_eq!(
        combined.keys().map(|key| key.as_index()).collect::<Vec<_>>(),
        [Some(0), Some(1), Some(2), Some(3)]
    );
    let same = combined
        .into_iter()
        .map(|(_, doc)| doc)
        .filter(|doc| doc.id.as_deref() == Some("0"))
        .map(|doc| doc.index.unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(same, [first.clone(), other].into_iter().collect());

    let projection = col.clone().only(["title", "secret"]).except(["secret"]);
    let projected = projection.get_many(&ids).await?;
    assert_eq!(
        projected.iter().map(|d| d.source.clone()).collect::<Vec<_>>(),
        [
            json!({"title":"Ada"}),
            json!({"title":"Grace"}),
            json!({"title":"Alan"})
        ]
    );
    assert_eq!(projection.take(-2).await?, projected[1..]);
    let limited = col
        .clone()
        .filter_query(term("group", "even"))?
        .filter_query(term("rank", 2))?
        .random(3)
        .await?;
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].source["title"], "Grace");
    assert_eq!(limited[0].index.as_deref(), Some(first.as_str()));
    let mut cursor = col.lazy(1).await?;
    let mut scanned = Vec::new();
    while let Some(hit) = cursor.next_hit().await? {
        scanned.push(hit.document);
    }
    let mut visited = Vec::new();
    col.each(1, |doc| {
        visited.push(doc);
        ControlFlow::Continue(())
    })
    .await?;
    assert_eq!(scanned, visited);
    assert_eq!(col.take(2).await?, scanned[..2]);

    assert!(col.add(Document::new(json!({"title":"generated"}))).await?.id.is_some());
    let replaced = col
        .replace(Document::new(json!({"title":"replaced"})).with_id("0"))
        .await?;
    assert_eq!(replaced.id.as_deref(), Some("0"));
    assert_eq!(col.get("0").await?.unwrap().source, json!({"title":"replaced"}));
    let new_doc = col
        .replace(Document::new(json!({"title":"new"})).with_id("new"))
        .await?;
    assert_eq!(new_doc.id.as_deref(), Some("new"));
    assert!(col.has("new").await?);
    assert!(col.remove("new").await?);
    assert!(!col.has("new").await?);
    assert!(col.remove_many(&ids[1..]).await?);
    assert_eq!(col.count().await?, 2);
    col.clone().with_refresh(Refresh::WaitFor).clear().await?;
    assert!(col.is_empty().await?);

    let manual = client
        .collection(&first)
        .with_properties(props.clone())
        .populate_embeddings(false);
    let doc = manual
        .add(Document::new(json!({"title":"Manual refresh"})).with_id("manual"))
        .await?;
    manual.refresh().await?;
    assert_eq!(
        manual.get("manual").await?.unwrap().source,
        json!({"title":"Manual refresh"})
    );
    manual
        .add(Document::new(json!({"title":"Second"})).with_id("42"))
        .await?;
    manual.refresh().await?;
    assert_eq!(manual.all().await?.len(), 2);
    assert!(col.remove(doc.id.as_deref().unwrap()).await?);
    assert!(col.remove("42").await?);
    assert_eq!(col.count().await?, 0);
    let instant = "1969-12-31T23:59:59.750Z".parse()?;
    let encoded = |field: &str| props.resolve(field).unwrap().0.date_for_write(&instant);
    let mut dates = json!({"born":encoded("born")?, "available":{"gte":encoded("available")?},
        "released":encoded("released")?, "cast":{"actor":"Sigourney Weaver"}});
    assert_eq!(dates["available"]["gte"], -250);
    assert_eq!(dates["released"], "-0.250000");
    if client.engine() == Engine::OpenSearch {
        // OpenSearch 3.2 rejects fractional epoch seconds before 1970, including PHP's decimal string.
        assert_eq!(
            col.merge(&[Document::new(dates.clone()).with_id("calendar")])
                .await
                .unwrap_err()
                .status(),
            Some(400)
        );
        dates["released"] = json!(-1);
    }
    col.merge(&[Document::new(dates.clone()).with_id("calendar")]).await?;
    assert_eq!(col.get("calendar").await?.unwrap().source, dates);
    let day = "2024-02-03T07:15:00Z".parse()?;
    let encoded = props.resolve("items.day").unwrap().0.date_for_write(&day)?;
    let records = [
        json!({"sku":"gone"}),
        json!({"sku":"kept","day":encoded}),
        json!({"sku":"gone"}),
    ]
    .into_iter()
    .filter(|row| row["sku"] == "kept")
    .collect::<Vec<_>>();
    let bound = props
        .resolve("span")
        .unwrap()
        .0
        .date_for_write(&"2024-06-15T12:45:00Z".parse()?)?;
    col.merge(&[Document::new(json!({"items":records,"span":{"gte":bound,"lt":"2024-07-01"}})).with_id("order")])
        .await?;
    let order = col.get("order").await?.unwrap();
    assert_eq!(order.source["items"], json!([{"sku":"kept","day":"2024-02-03"}]));
    assert_eq!(order.source["span"], json!({"gte":"2024-06-15","lt":"2024-07-01"}));
    let mut query = sigmie::search::query::Request::new();
    let found = query
        .parse(&props, r#"items:{sku:"kept"}"#)?
        .execute(&client, &first)
        .await?
        .hits()?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].document.id.as_deref(), Some("order"));
    let invalid = col.add(Document::new(json!({"born":"February 30"}))).await.unwrap_err();
    assert!(matches!(invalid, Error::Validation(_)));
    assert!(col.merge(&[]).await?.items.is_empty());
    Ok(())
}
