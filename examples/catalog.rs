use serde_json::json;
use sigmie::{
    SigmieIndex,
    engine::{Client, Document, Engine, Refresh},
    search::{Field, Properties},
};
use std::error::Error;
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH")?;
    let client = Client::new(&endpoint, Engine::Elasticsearch)?;
    let fields = Properties::new([Field::new("title", "text"), Field::new("brand", "keyword")]);
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let mut catalog = SigmieIndex::new(client, format!("sigmie-example-{}-{nonce}", std::process::id()), fields)?;
    catalog.replicas = 0;
    catalog.create().await?;

    let result = async {
        catalog
            .merge(
                &[
                    Document::new(json!({"title":"Trail backpack","brand":"Summit"})).with_id("pack"),
                    Document::new(json!({"title":"Trail boots","brand":"Ridge"})).with_id("boots"),
                ],
                Refresh::Immediate,
            )
            .await?;
        let results = catalog.search("Trail").filter("brand:Summit").get().await?;
        let [hit] = results.hits() else {
            return Err("Expected only the Summit backpack".into());
        };
        if hit.document.id.as_deref() != Some("pack") || results.total().map(|total| total.value) != Some(1) {
            return Err("Expected only the Summit backpack".into());
        }
        println!(
            "{}",
            hit.document
                .get("title")
                .and_then(|title| title.as_str())
                .ok_or("Missing product title")?
        );
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let cleanup = catalog.delete().await;
    result?;
    cleanup?;
    Ok(())
}
