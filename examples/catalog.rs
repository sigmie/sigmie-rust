use serde_json::json;
use sigmie::{
    engine::{Client, Document, Engine, Refresh},
    search::{analysis::Analysis, Field, Properties, Search},
};
use std::error::Error;
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH")?;
    let client = Client::new(&endpoint, Engine::Elasticsearch)?;
    let fields = Properties::new([
        Field::new("title", "text"),
        Field::new("brand", "keyword"),
    ]);
    let definition = Analysis::default().index_body(&fields, 1, 0);
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let index = format!("sigmie-example-{}-{nonce}", std::process::id());
    client.create_index(&index, &definition["settings"], &definition["mappings"]).await?;

    let result = async {
        let collection = client.collection(&index).with_refresh(Refresh::Immediate);
        collection.merge(&[
            Document::new(json!({"title":"Trail backpack","brand":"Summit"})).with_id("pack"),
            Document::new(json!({"title":"Trail boots","brand":"Ridge"})).with_id("boots"),
        ]).await?;
        let mut search = Search::new(&fields);
        search.query("Trail").filters = "brand:Summit".into();
        let hits = client.search(&index, &search.make_search()?).await?.hits()?;
        for hit in &hits {
            println!("{}", hit.document.source["title"].as_str().unwrap_or_default());
        }
        if hits.len() != 1 || hits[0].document.id.as_deref() != Some("pack") {
            return Err("Expected only the Summit backpack".into());
        }
        Ok::<(), Box<dyn Error>>(())
    }.await;
    let cleanup = client.delete_index(&index).await;
    result?;
    cleanup?;
    Ok(())
}
