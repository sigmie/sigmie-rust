use serde::{Deserialize, Serialize};
use sigmie::{
    Sigmie,
    engine::{Client, Document, Engine, Refresh},
    search::{Field, Properties},
};
use std::error::Error;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize)]
struct Product<'a> {
    title: &'a str,
    brand: &'a str,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH")?;
    let client = Client::new(&endpoint, Engine::Elasticsearch)?;
    let fields = Properties::new([Field::text("title"), Field::keyword("brand")]);
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let app = Sigmie::new(client);
    let mut catalog = app.index(format!("sigmie-example-{}-{nonce}", std::process::id()), fields)?;
    catalog.replicas = 0;
    catalog.create().await?;

    let result = async {
        catalog
            .merge(
                &[
                    Document::from_model(Product {
                        title: "Trail backpack",
                        brand: "Summit",
                    })?
                    .with_id("pack"),
                    Document::from_model(Product {
                        title: "Trail boots",
                        brand: "Ridge",
                    })?
                    .with_id("boots"),
                ],
                Refresh::Immediate,
            )
            .await?;
        let results = catalog
            .search("Trail")
            .filter("brand:Summit")
            .page(1, 10)?
            .get()
            .await?;
        let [hit] = results.hits() else {
            return Err("Expected only the Summit backpack".into());
        };
        if hit.document.id.as_deref() != Some("pack") || results.total().map(|total| total.value) != Some(1) {
            return Err("Expected only the Summit backpack".into());
        }
        let product: Product<'_> = hit.deserialize()?;
        println!("{}", product.title);
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let cleanup = catalog.delete().await;
    result?;
    cleanup?;
    Ok(())
}
