use serde_json::{Value, json};
use sigmie::search::{
    Field, Properties,
    analysis::{Analysis, Component},
};

fn endpoint() -> String {
    std::env::var("SIGMIE_TEST_OPENSEARCH")
        .or_else(|_| std::env::var("SIGMIE_TEST_ELASTICSEARCH"))
        .expect("Set one disposable engine endpoint")
}

/// The template simulation endpoint checks settings and merges mappings without creating an index.
#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
async fn simulate_index_and_analyze() {
    let endpoint = endpoint();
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

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP TemplateTest::test_source_selection_preserves_literal_template_marker
// PHP TemplateTest::test_fixed_template_filter_keeps_literal_braces
// PHP TemplateTest::test_template_matches_the_boolean_field_named_by_the_query
// PHP TemplateTest::test_template_applies_the_mapped_prefix_normalization_at_runtime
// PHP TemplateTest::test_runtime_template_sort_accepts_a_single_field
// PHP TemplateTest::test_a_template_renders_empty_sort_and_filter_lists
// PHP TemplateTest::test_default_filter_preserves_literal_mustache_text
// PHP TemplateTest::test_empty_sort_overrides_template_default
async fn render_keyword_search_template() {
    use sigmie::search::{Search, SearchTemplate};
    let endpoint = endpoint();
    let props = Properties::new([
        Field::new("author", "text"),
        Field::new("status", "keyword"),
        Field::new("enabled", "boolean"),
        Field::new("path", "path"),
    ]);
    let mut search = Search::new(&props);
    search.filters = "status:'{{literal}}'".into();
    search.retrieve = Some(vec!["@size(7)@endsize".into(), "{{literal}}".into()]);
    let mut template = SearchTemplate::new(search);
    template
        .search
        .filter_clauses
        .push(json!({"term":{"raw":"{{untouched}}"}}));
    let source = template.source().unwrap();
    let client = reqwest::Client::new();
    for (input, params) in [
        ("", json!({})),
        (
            "enaBLED",
            json!({"query_string":"enaBLED","filters":[],"size":0,"sort":"author","facets":{}}),
        ),
        (
            "Mixed \"Quoted\" Path",
            json!({"query_string":"Mixed \"Quoted\" Path","sort":[]}),
        ),
    ] {
        let body = json!({"source":source,"params":SearchTemplate::params(params).unwrap()});
        let response = client
            .post(format!("{endpoint}/_render/template"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let reply: Value = response.json().await.unwrap();
        let result = &reply["template_output"];
        assert!(result.is_object(), "{reply}");
        assert_eq!(
            result["_source"],
            json!(["@size(7)@endsize", "{{literal}}"])
        );
        let must = &result["query"]["bool"]["must"];
        assert_eq!(must[2]["bool"]["filter"][0]["term"]["raw"], "{{untouched}}");
        if input.is_empty() {
            assert_eq!(
                must[1]["bool"]["should"],
                sigmie::search::query::match_all()
            );
            assert!(must[0].to_string().contains("{{literal}}"));
        } else if input == "enaBLED" {
            assert_eq!(result["size"], 0);
            assert_eq!(result["sort"], json!(["author"]));
            assert_eq!(result["aggs"], json!({}));
            assert_eq!(must[0]["bool"]["filter"], json!([]));
            assert!(
                must[1]
                    .to_string()
                    .contains(r#""enabled":{"boost":1,"value":true}"#)
            );
        } else {
            assert_eq!(result["sort"], json!([]));
            let clauses = must[1]["bool"]["should"].as_array().unwrap();
            assert!(
                clauses
                    .iter()
                    .any(|q| q["match"]["author"]["query"] == input)
            );
            assert!(
                clauses
                    .iter()
                    .any(|q| q["prefix"]["path"]["value"] == input.to_lowercase())
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
async fn restore_engine_analysis_settings() {
    let endpoint = endpoint();
    let client = reqwest::Client::new();
    let fixture: Vec<Value> =
        serde_json::from_str(include_str!("../parity/search/stored-analysis.json")).unwrap();
    let mut failures = Vec::new();
    for row in fixture {
        let section = row["section"].as_str().unwrap();
        let body = json!({"index_patterns":["sigmie-search-stored-*"],"template":{"settings":{"analysis":{section:{"example":row["input"]}}}}});
        let response = client
            .post(format!("{endpoint}/_index_template/_simulate"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let raw: Value = response.json().await.unwrap();
        let restored = Analysis::from_raw(raw["template"]["settings"]["index"]["analysis"].clone());
        let Some(settings) = restored.ok().map(|a| a.to_raw()) else {
            failures.push(format!("{} simulation {raw}", row["case"]));
            continue;
        };
        let got = &settings[section]["example"];
        for (k, v) in row["expected"].as_object().unwrap() {
            let normalized = |v: &Value| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            };
            if normalized(&got[k]) != normalized(v) {
                failures.push(format!(
                    "{} {} expected {}, got {}",
                    row["case"], k, v, got[k]
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Writes a fresh index into a dedicated scratch engine supplied by the caller.
#[tokio::test]
#[ignore = "requires a disposable instance for indexed fixtures"]
// PHP FilterParserTest::test_a_list_longer_than_the_terms_limit_still_filters
// PHP SearchTest::filter_query_constrains_facet_counts
// PHP MultiSearchTest::grouped_and_flattened_hits_keep_expected_elasticsearch_results
// PHP MultiSearchTest::add_methods_include_existing_searches_in_elasticsearch_multi_search
// PHP MultiSearchTest::test_empty_raw_query_matches_all_documents
async fn indexed_keyword_filters_facets_and_inner_hits() {
    use sigmie::engine::{Client, Document, Engine};
    use sigmie::search::{Search, query};
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() {
        Engine::OpenSearch
    } else {
        Engine::Elasticsearch
    };
    let client = Client::new(&endpoint(), engine).unwrap();
    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("sku", "keyword"),
        Field::new("brand", "keyword").disjunctive(),
        Field::new("stock", "integer"),
        Field::container(
            "variants",
            "nested",
            Properties::new([Field::new("color", "keyword")]),
        ),
    ]);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let index = format!("sigmie-search-fixture-{}-{stamp}", std::process::id());
    let definition = Analysis::default().index_body(&props, 1, 0);
    client
        .create_index(&index, &definition["settings"], &definition["mappings"])
        .await
        .unwrap();
    let docs = client.collection(&index);
    docs.merge(&[
        Document::new(json!({"title":"Desk lamp","sku":"id-65537","brand":"one","stock":12,"variants":[{"color":"blue"},{"color":"red"}]})).with_id("last"),
        Document::new(json!({"title":"Desk lamp","sku":"other","brand":"two","stock":7,"variants":[{"color":"red"}]})).with_id("other"),
        Document::new(json!({"title":"Desk lamp","sku":"sold","brand":"three","stock":0,"variants":[{"color":"red"}]})).with_id("sold"),
    ]).await.unwrap();
    docs.refresh().await.unwrap();
    let mut search = Search::new(&props);
    search.fields = Some(vec!["title".into()]);
    search.query("lamp");
    search
        .inner_hits
        .request(&props, &["variants.color"], 2)
        .unwrap();
    search.filters = "variants:{ color:red }".into();
    search
        .filter_clauses
        .push(query::range("stock", [(">", json!(0))]));
    search.facets = "brand".into();
    search.selection = "brand:one".into();
    search.sort = "stock:desc".into();
    let result = search.execute(&client, &index).await.unwrap();
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
    assert_eq!(result["hits"][0]["_id"], "last");
    assert_eq!(result["facets"]["brand"], json!({"one":1,"two":1}));
    assert_eq!(
        result["hits"][0]["_matches"]["variants"]["items"],
        json!([{"color":"red","_offset":1}])
    );
    let mut batch = sigmie::search::MultiSearch::new();
    batch
        .add(&index, "selected", search.clone())
        .raw(
            &index,
            "remaining",
            json!({"query":query::ids(vec![json!("other")])}),
        )
        .raw(&index, "all", json!({}));
    let batch = batch.execute(&client).await.unwrap();
    let groups = batch.grouped_hits();
    assert_eq!(groups["selected"][0]["_id"], "last");
    assert_eq!(groups["remaining"][0]["_id"], "other");
    assert_eq!(groups["all"].as_array().unwrap().len(), 3);
    assert_eq!(batch.hits()[1]["_id"], "other");
    let values = (1..=65537)
        .map(|id| format!("'id-{id}'"))
        .collect::<Vec<_>>()
        .join(",");
    let mut large = Search::new(&props);
    large.filters = format!("sku:[{values}]");
    let result = large.execute(&client, &index).await.unwrap();
    assert_eq!(result["total"], 1);
    assert_eq!(result["hits"][0]["_id"], "last");
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP TokenFilterTest::decimal_digit
// PHP TokenFilterTest::ascii_folding
// PHP TokenFilterTest::token_limit
// PHP TokenFilterTest::keywords
// PHP TokenFilterTest::length_filter
// PHP TokenFilterTest::unique_filter
// PHP TokenFilterTest::trim_filter
// PHP TokenFilterTest::uppercase_filter
async fn engine_registers_ordered_token_filters() {
    let filters = [
        ("decimal_digit_filter", json!({"type":"decimal_digit"})),
        ("ascii_folding_filer", json!({"type":"asciifolding"})),
        (
            "token_limit_name",
            json!({"type":"limit","max_token_count":5}),
        ),
        (
            "keywords_marker",
            json!({"type":"keyword_marker","keywords":["foo","bar"]}),
        ),
        ("20_char_truncate", json!({"type":"truncate","length":20})),
        (
            "unique_filter",
            json!({"type":"unique","only_on_same_position":true}),
        ),
        ("trim_filter_name", json!({"type":"trim"})),
        ("uppercase_filter_name", json!({"type":"uppercase"})),
    ];
    let mut analysis = Analysis::default();
    let mut pipeline = analysis.pipeline("default");
    for (name, def) in &filters {
        pipeline.token_filter(name, def.clone()).unwrap();
    }
    let index = analysis.index_body(&Properties::default(), 1, 0);
    let response = reqwest::Client::new()
        .post(format!("{}/_index_template/_simulate", endpoint()))
        .json(&json!({"index_patterns":["sigmie-search-filter-*"],"template":index}))
        .send()
        .await
        .unwrap();
    let raw: Value = response.json().await.unwrap();
    let stored = &raw["template"]["settings"]["index"]["analysis"];
    let names = filters.iter().map(|(name, _)| *name).collect::<Vec<_>>();
    assert_eq!(
        stored["analyzer"]["default"]["filter"],
        json!(names),
        "{raw}"
    );
    for (name, def) in filters {
        let got = &stored["filter"][name];
        for (k, v) in def.as_object().unwrap() {
            let normalized = |v: &Value| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            };
            assert_eq!(normalized(&got[k]), normalized(v), "{name}.{k}");
        }
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP MultiSearchTest::multi_lazy_sequences_two_new_search_queries
// PHP MultiSearchTest::multi_lazy_includes_raw_queries
// PHP MultiSearchTest::multi_lazy_includes_raw_queries_with_sort
// PHP MultiSearchTest::multi_each_counts_hits
async fn lazy_multi_search_visits_each_entry_in_order() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::engine::{Client, Document, Engine, Refresh};
    use sigmie::search::{MultiSearch, Search};
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() {
        Engine::OpenSearch
    } else { Engine::Elasticsearch };
    let client = Client::new(&endpoint(), engine)?;
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let prefix = format!("sigmie-lazy-{}-{nonce}", std::process::id());
    let first = format!("{prefix}-first");
    let second = format!("{prefix}-second");
    let mut created = Vec::new();
    let result = async {
        for (index, names) in [(&first, vec!["Charlie","Alice","Bob"]), (&second, vec!["Gamma"])] {
            client.create_index(index, &json!({"number_of_replicas":0}), &json!({"properties":{"name":{"type":"keyword"}}})).await?;
            created.push(index);
            let docs: Vec<_> = names.into_iter().map(|name| Document::new(json!({"name":name})).with_id(name)).collect();
            client.collection(index).with_refresh(Refresh::Immediate).merge(&docs).await?;
        }
        let props = Properties::new([Field::new("name","keyword")]);
        let mut keywords = Search::new(&props);
        keywords.sort = "name:desc".into();
        let mut batch = MultiSearch::new();
        batch.add(&second,"second",Search::new(&props)).add(&first,"first",keywords)
            .raw(&first,"sorted",json!({"sort":[{"name":"asc"}],"size":1}));
        let mut cursor = batch.lazy(&client);
        let mut ids = Vec::new();
        while let Some(hit) = cursor.next_hit().await? { ids.push(hit.raw["_id"].clone()); }
        let expected = json!(["Gamma","Charlie","Bob","Alice","Alice","Bob","Charlie"]);
        assert_eq!(json!(ids),expected);
        let mut seen = Vec::new();
        batch.each(&client, |hit| seen.push(hit.raw["_id"].clone())).await?;
        assert_eq!(json!(seen),expected);

        batch.raw(&format!("{prefix}-absent"),"missing",json!({}));
        let mut cursor = batch.lazy(&client);
        assert_eq!(cursor.next_hit().await?.unwrap().raw["_id"], "Gamma");
        cursor.close().await?;
        assert!(cursor.next_hit().await?.is_none());

        let mut failing = MultiSearch::new();
        failing.raw(&format!("{prefix}-absent"), "missing", json!({})).raw(&first, "later", json!({}));
        let mut cursor = failing.lazy(&client);
        assert!(cursor.next_hit().await.is_err());
        assert!(cursor.next_hit().await?.is_none());
        Ok::<(),Box<dyn std::error::Error>>(())
    }.await;
    for index in created { client.delete_index(index).await?; }
    result
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP MultiSearchTest::legacy_multisearch_formatter_formats_elasticsearch_responses
async fn formats_existing_multi_search_engine_response() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::{engine::{Client,Document,Engine,MultiSearchRequest,Refresh}, search::{MultiSearch,Search}};
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() { Engine::OpenSearch } else { Engine::Elasticsearch };
    let client = Client::new(&endpoint(), engine)?;
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let index = format!("sigmie-format-{}-{nonce}", std::process::id());
    client.create_index(&index,&json!({"number_of_replicas":0}),&json!({"properties":{"name":{"type":"text"}}})).await?;
    let result = async {
        let docs = ["Mickey","Donald"].map(|name| Document::new(json!({"name":name})).with_id(name));
        client.collection(&index).with_refresh(Refresh::Immediate).merge(&docs).await?;
        let props = Properties::new([Field::new("name","text")]);
        let mut search = Search::new(&props);
        search.query("Mickey");
        search.size = 1;
        let query = json!({"query":{"match_all":{}}});
        let bodies = [MultiSearchRequest::new(&index,search.build(false)?.value),
            MultiSearchRequest::new(&index,query.clone())];
        let responses: Vec<_> = client.multi_search(&bodies).await?.into_iter().map(|r| r.into_raw()).collect();
        let mut batch = MultiSearch::new();
        batch.add(&index,"keyword",search).raw(&index,"all",query);
        let formatted = batch.format_response(engine,&json!({"responses":responses}))?;
        let all = &formatted.results[1].1;
        assert_eq!(formatted.results[0].1["hits"][0]["_source"]["name"],"Mickey");
        assert_eq!(all["total"],2);
        assert_eq!(all["timed_out"],false);
        assert_eq!(all["hits"].as_array().unwrap().len(),2);
        assert!(formatted.results.get(2).is_none());
        Ok::<(),Box<dyn std::error::Error>>(())
    }.await;
    client.delete_index(&index).await?;
    result
}
