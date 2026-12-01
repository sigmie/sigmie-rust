use serde_json::{Value, json};
use sigmie::search::{
    Field, Properties,
    analysis::{Analysis, Component},
};

/// The template simulation endpoint checks settings and merges mappings without creating an index.
#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn simulate_index_and_analyze() {
    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap();
    let client = reqwest::Client::new();
    let props = Properties::new([
        Field::new("author", "name"),
        Field::new("description", "text"),
        Field::new("tag", "tags"),
        Field::new("sku", "keyword"),
    ]);
    let analysis = Analysis::default();
    let index = analysis.index_body(&props, 1, 0);
    let response = client
        .post(format!("{endpoint}/_index_template/_simulate"))
        .json(&json!({"index_patterns":["sigmie-search-parity-*"],"template":index}))
        .send()
        .await
        .unwrap();
    let result: Value = response.json().await.unwrap();
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(
        result["template"]["mappings"]["properties"]["author"]["type"],
        "text"
    );
    let mut analysis = Analysis::default();
    analysis.register(
        Component::CharFilter,
        "replace",
        sigmie::search::analysis::mapping_filter(&[("=>", " ")]),
    );
    let settings = analysis.to_raw();
    let response=client.post(format!("{endpoint}/_analyze")).json(&json!({"tokenizer":"standard","char_filter":[settings["char_filter"]["replace"]],"filter":["lowercase"],"text":"HELLO=>WORLD"})).send().await.unwrap();
    let result: Value = response.json().await.unwrap();
    let terms: Vec<_> = result["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["token"].as_str().unwrap())
        .collect();
    assert_eq!(terms, ["hello", "world"]);
}
