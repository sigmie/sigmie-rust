use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use sigmie::engine::{AliasAction, Client, Document, Engine, MultiSearchRequest, Refresh};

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
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let index = format!("sigmie-rust-parity-{}-{time}", std::process::id());
    let alias = format!("{index}-read");

    // IndexActionsTest::index_exists
    // IndexActionsTest::test_audit_index_lookup_with_no_wildcard_matches_returns_null
    assert!(!client.index_exists(&index).await.unwrap());
    assert_eq!(client.get_index(&format!("{index}*")).await.unwrap(), None);
    client
        .create_index(
            &index,
            &json!({ "number_of_shards": 1, "number_of_replicas": 0, "refresh_interval": "-1" }),
            &json!({ "properties": {
                "title": { "type": "keyword" },
                "rank": { "type": "integer" },
                "visible": { "type": "boolean" },
                "group": { "type": "keyword" },
            }}),
        )
        .await
        .unwrap();

    let check_client = client.clone();
    let check_name = index.clone();
    let result =
        tokio::spawn(async move { check_index(&check_client, &check_name, &alias).await }).await;
    // The test only deletes the exact index it created successfully above.
    let cleanup = client.delete_index(&index).await;
    result.unwrap().unwrap();
    cleanup.unwrap();
    assert!(!client.index_exists(&index).await.unwrap());
}

async fn check_index(
    client: &Client,
    index: &str,
    alias: &str,
) -> Result<(), sigmie::engine::Error> {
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
            Document::new(json!({ "title": "Star", "rank": 3, "group": "B", "visible": true }))
                .with_id("star"),
            Document::new(json!({ "title": "Alien", "rank": 1, "group": "A", "visible": false }))
                .with_id("."),
            Document::new(json!({ "title": "Moon", "rank": 2, "group": "A", "visible": true })),
        ])
        .await?;
    let generated = writes.items[2].id.as_deref().unwrap();
    assert_eq!(writes.items[2].index.as_deref(), Some(index));
    collection.refresh().await?;
    assert_eq!(collection.count().await?, 3);
    assert_eq!(client.collection(alias).count().await?, 2);

    assert_eq!(
        collection
            .only(["title"])
            .get("star")
            .await?
            .unwrap()
            .source,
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
            .update_document(
                index,
                id,
                &json!({ "doc": { "title": "After" } }),
                Refresh::None,
            )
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
        .scan(
            index,
            &json!({ "size": 1, "sort": [{ "rank": "asc" }] }),
            "1m",
            |hit| {
                ids.push(hit.document.id.unwrap());
                std::ops::ControlFlow::Continue(())
            },
        )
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
    collection
        .add(Document::new(json!({ "title": "Pending" })))
        .await?;
    collection.with_refresh(Refresh::Immediate).clear().await?;
    assert_eq!(client.collection(index).count().await?, 0);
    Ok(())
}
