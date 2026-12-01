use serde_json::json;
use sigmie::{
    SigmieIndex, engine::{Client, Document, Engine, Refresh}, search::{Field, Properties},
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
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let mut catalog = SigmieIndex::new(client, format!("sigmie-example-{}-{nonce}", std::process::id()), fields)?;
    catalog.replicas = 0;
    catalog.create().await?;

    let result = async {
        catalog.merge(&[
            Document::new(json!({"title":"Trail backpack","brand":"Summit"})).with_id("pack"),
            Document::new(json!({"title":"Trail boots","brand":"Ridge"})).with_id("boots"),
        ], Refresh::Immediate).await?;
        let results = catalog.find(|search| {
            search.query("Trail").filters = "brand:Summit".into();
        }).await?;
        if results["total"] != 1 || results["hits"][0]["_id"] != "pack" {
            return Err("Expected only the Summit backpack".into());
        }
        println!("{}", results["hits"][0]["_source"]["title"].as_str().ok_or("Missing product title")?);
        Ok::<(), Box<dyn Error>>(())
    }.await;
    let cleanup = catalog.delete().await;
    result?;
    cleanup?;
    Ok(())
}
